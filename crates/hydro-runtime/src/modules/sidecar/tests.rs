#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::container;

/// Serialises tests that touch the process-global exception state.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_guard() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A tagged integer that fits the immediate range.
fn int(number: i64) -> i64 {
    value::encode_int(number).expect("test integer must fit the tagged range")
}

fn pending_message() -> String {
    value::exception_data(exc::pending_value())
        .and_then(|data| data.args.first().cloned())
        .unwrap_or_else(|| value::repr(exc::pending_value()))
}

fn assert_no_exception() {
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
}

#[test]
fn codec_roundtrips_every_value_tag() {
    let _guard = test_guard();
    exc::init();

    let nested_list = value::list_new(vec![int(1), value::str_alloc("x".to_string())]);
    let dict = value::dict_new(vec![
        (value::str_alloc("k".to_string()), int(7)),
        (int(3), value::str_alloc("v".to_string())),
    ]);
    let values = vec![
        NONE,
        value::TRUE,
        value::FALSE,
        int(42),
        value::bigint_new(BigInt::from(i64::MAX)),
        value::float_new(1.5),
        value::str_alloc("héllo".to_string()),
        value::bytes_new(vec![0, 1, 255]),
        nested_list,
        value::tuple_new(vec![value::FALSE, value::str_alloc("t".to_string())]),
        dict,
    ];
    let roots = heap::root_values(&values);

    let frame = encode_request(9, "echo", &values).expect("request must encode");
    let payload = &frame[4..];
    assert_eq!(
        u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize,
        payload.len()
    );

    let (id, method, decoded) = decode_request(payload).expect("request must decode");
    assert_eq!(id, 9);
    assert_eq!(method, "echo");
    assert_eq!(decoded.len(), values.len());
    assert_eq!(value::as_str(decoded[6]), Some("héllo"));
    assert_eq!(value::as_bytes(decoded[7]), Some(&[0u8, 1, 255][..]));
    assert_eq!(value::as_integer(decoded[3]), Some(42));
    assert_eq!(value::as_float(decoded[5]), Some(1.5));

    let decoded_roots = heap::root_values(&decoded);
    let reencoded = encode_request(9, "echo", &decoded).expect("decoded values must encode");
    heap::release_roots(decoded_roots);
    assert_eq!(frame, reencoded, "codec must be canonical");

    heap::release_roots(roots);
}

#[test]
fn codec_rejects_oversized_nesting() {
    let _guard = test_guard();
    exc::init();

    let mut nested = int(1);
    for _ in 0..=MAX_DEPTH + 1 {
        heap::root_values(&[nested]);
        nested = value::list_new(vec![nested]);
    }
    let error = encode_request(1, "echo", &[nested]).expect_err("nesting must be rejected");
    assert_eq!(error.tag, VALUE_ERROR);
    assert!(
        error.message.contains("nesting exceeds"),
        "{}",
        error.message
    );
}

#[test]
fn codec_rejects_cyclic_containers() {
    let _guard = test_guard();
    exc::init();

    let list = value::list_new(vec![NONE]);
    heap::root_values(&[list]);
    let _ = container::list_append(list, list);

    let error = encode_request(1, "echo", &[list]).expect_err("cycle must be rejected");
    assert_eq!(error.tag, VALUE_ERROR);
    assert!(error.message.contains("cyclic"), "{}", error.message);
}

#[test]
fn codec_rejects_unsupported_values_and_wide_integers() {
    let _guard = test_guard();
    exc::init();

    let capsule = value::capsule_new(1, Some("fixture".to_string()));
    let error = encode_request(1, "echo", &[capsule]).expect_err("capsule must be rejected");
    assert_eq!(error.tag, TYPE_ERROR);
    assert!(error.message.contains("PyCapsule"), "{}", error.message);

    let wide = value::bigint_new(BigInt::from(1i64) << 80usize);
    let error = encode_request(1, "echo", &[wide]).expect_err("wide int must be rejected");
    assert_eq!(error.tag, OVERFLOW_ERROR);
    assert!(
        error.message.contains("does not fit in 64 bits"),
        "{}",
        error.message
    );

    let dict = value::dict_new(vec![(value::TRUE, int(1))]);
    let error = encode_request(1, "echo", &[dict]).expect_err("bool key must be rejected");
    assert_eq!(error.tag, TYPE_ERROR);
    assert!(error.message.contains("bool"), "{}", error.message);
}

#[test]
fn frame_length_limits_are_enforced() {
    assert!(validate_frame_length(0).is_err());
    assert!(validate_frame_length(5).is_err());
    assert!(validate_frame_length(6).is_ok());
    assert!(validate_frame_length(MAX_FRAME).is_ok());
    assert!(validate_frame_length(MAX_FRAME + 1).is_err());
    assert_eq!(
        validate_frame_length(0).expect_err("zero length"),
        "sidecar: protocol error: invalid frame length 0"
    );
}

#[test]
fn response_validation_rejects_bad_headers() {
    let _guard = test_guard();
    exc::init();

    let payload = encode_response_ok(7, int(5));
    match decode_response(&payload, 7) {
        Ok(Response::Value(item)) => assert_eq!(value::as_integer(item), Some(5)),
        _ => panic!("expected a value response"),
    }

    assert!(decode_response(&payload, 8)
        .expect_err("id mismatch")
        .contains("does not match request id"));

    let mut wrong_version = payload.clone();
    wrong_version[0] = 2;
    assert_eq!(
        decode_response(&wrong_version, 7).expect_err("version mismatch"),
        "sidecar: worker speaks protocol version 2, expected 1"
    );

    let mut wrong_kind = payload.clone();
    wrong_kind[5] = 9;
    assert!(decode_response(&wrong_kind, 7)
        .expect_err("kind mismatch")
        .contains("unexpected response kind 9"));

    let mut trailing = payload.clone();
    trailing.push(0);
    assert!(decode_response(&trailing, 7)
        .expect_err("trailing bytes")
        .contains("trailing bytes after value"));

    assert!(decode_response(&payload[..5], 7).is_err());

    let mut unknown = vec![PROTOCOL_VERSION];
    unknown.extend_from_slice(&1u32.to_le_bytes());
    unknown.push(KIND_OK);
    unknown.push(250);
    assert!(decode_response(&unknown, 1)
        .expect_err("unknown tag")
        .contains("unknown value tag 250"));
}

#[test]
fn handshake_frame_matches_the_wire_spec() {
    let _guard = test_guard();
    exc::init();

    let version = int(i64::from(PROTOCOL_VERSION));
    let frame = encode_request(0, "__hello__", &[version]).expect("handshake encodes");

    let mut expected = 32u32.to_le_bytes().to_vec();
    expected.extend_from_slice(&[1, 0, 0, 0, 0, 1]); // version, id 0, kind request
    expected.extend_from_slice(&9u32.to_le_bytes());
    expected.extend_from_slice(b"__hello__");
    expected.extend_from_slice(&1u32.to_le_bytes()); // argc
    expected.push(TAG_INT);
    expected.extend_from_slice(&1i64.to_le_bytes());
    assert_eq!(frame, expected);
}

#[test]
fn decode_rejects_oversized_nesting() {
    let _guard = test_guard();
    exc::init();

    let mut payload = vec![PROTOCOL_VERSION];
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.push(KIND_OK);
    for _ in 0..=MAX_DEPTH + 1 {
        payload.push(TAG_LIST);
        payload.extend_from_slice(&1u32.to_le_bytes());
    }
    payload.push(TAG_NONE);
    let message = decode_response(&payload, 1).expect_err("nesting must be rejected");
    assert!(message.contains("nesting exceeds"), "{message}");
}

#[test]
fn remote_errors_map_onto_runtime_tags() {
    let _guard = test_guard();
    exc::init();

    assert_eq!(raise_remote(0, "boom"), NONE);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(pending_message(), "boom");
    exc::clear();

    let payload = encode_response_error(4, 3, "remote failure");
    match decode_response(&payload, 4) {
        Ok(Response::Remote { tag, message }) => {
            assert_eq!(tag, RUNTIME_ERROR);
            assert_eq!(message, "remote failure");
        }
        _ => panic!("expected a remote error"),
    }

    assert_eq!(raise_remote(200, "wild"), NONE);
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    let message = pending_message();
    assert!(message.contains("unknown exception tag 200"), "{message}");
    assert!(message.contains("wild"), "{message}");
    exc::clear();
}

#[test]
fn remote_error_messages_are_capped() {
    let _guard = test_guard();
    exc::init();

    let mut payload = vec![PROTOCOL_VERSION];
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.push(KIND_ERROR);
    payload.push(3);
    payload.extend_from_slice(&((MAX_ERROR + 1) as u32).to_le_bytes());
    assert!(decode_response(&payload, 1)
        .expect_err("oversized message")
        .contains("error message exceeds"));
}

// -- Worker integration (skipped when python3 is unavailable) ----------

/// A minimal protocol-v1 worker: handshake, echo, typed error, and the
/// malformed replies the host must reject.
const PY_WORKER: &str = r#"
import sys, time, struct
IN = sys.stdin.buffer
OUT = sys.stdout.buffer

def read_header():
    data = b''
    while len(data) < 4:
        chunk = IN.read(4 - len(data))
        if not chunk:
            return None
        data += chunk
    return data

def read_exact(n):
    data = b''
    while len(data) < n:
        chunk = IN.read(n - len(data))
        if not chunk:
            sys.exit(0)
        data += chunk
    return data

class Cursor:
    def __init__(self, data):
        self.data = data
        self.pos = 0
    def take(self, n):
        if self.pos + n > len(self.data):
            sys.exit(2)
        out = self.data[self.pos:self.pos + n]
        self.pos += n
        return out
    def u8(self):
        return self.take(1)[0]
    def u32(self):
        return int.from_bytes(self.take(4), 'little')
    def value(self):
        tag = self.u8()
        if tag == 0:
            return None
        if tag == 1:
            return False
        if tag == 2:
            return True
        if tag == 3:
            return int.from_bytes(self.take(8), 'little', signed=True)
        if tag == 4:
            return struct.unpack('<d', self.take(8))[0]
        if tag == 5:
            return self.take(self.u32()).decode('utf-8')
        if tag == 6:
            return [self.value() for _ in range(self.u32())]
        if tag == 7:
            n = self.u32()
            return {self.value(): self.value() for _ in range(n)}
        if tag == 8:
            return bytes(self.take(self.u32()))
        if tag == 9:
            return tuple(self.value() for _ in range(self.u32()))
        sys.exit(3)

def encode(value):
    out = bytearray()
    def put(v):
        if v is None:
            out.append(0)
        elif v is False:
            out.append(1)
        elif v is True:
            out.append(2)
        elif isinstance(v, int):
            out.append(3)
            out.extend(int(v).to_bytes(8, 'little', signed=True))
        elif isinstance(v, float):
            out.append(4)
            out.extend(struct.pack('<d', v))
        elif isinstance(v, str):
            raw = v.encode('utf-8')
            out.append(5)
            out.extend(len(raw).to_bytes(4, 'little'))
            out.extend(raw)
        elif isinstance(v, list):
            out.append(6)
            out.extend(len(v).to_bytes(4, 'little'))
            for item in v:
                put(item)
        elif isinstance(v, dict):
            out.append(7)
            out.extend(len(v).to_bytes(4, 'little'))
            for key, item in v.items():
                put(key)
                put(item)
        elif isinstance(v, bytes):
            out.append(8)
            out.extend(len(v).to_bytes(4, 'little'))
            out.extend(v)
        elif isinstance(v, tuple):
            out.append(9)
            out.extend(len(v).to_bytes(4, 'little'))
            for item in v:
                put(item)
        else:
            sys.exit(4)
    put(value)
    return bytes(out)

def write_payload(request_id, kind, body, version=1):
    payload = bytes([version]) + request_id.to_bytes(4, 'little') + bytes([kind]) + body
    OUT.write(len(payload).to_bytes(4, 'little'))
    OUT.write(payload)
    OUT.flush()

def reply(request_id, value):
    write_payload(request_id, 2, encode(value))

def fail(request_id, tag, message):
    raw = message.encode('utf-8')
    write_payload(request_id, 3, bytes([tag]) + len(raw).to_bytes(4, 'little') + raw)

while True:
    header = read_header()
    if header is None:
        sys.exit(0)
    payload = read_exact(int.from_bytes(header, 'little'))
    cursor = Cursor(payload)
    cursor.u8()
    request_id = cursor.u32()
    cursor.u8()
    method = cursor.take(cursor.u32()).decode('utf-8')
    args = [cursor.value() for _ in range(cursor.u32())]
    if method == '__hello__':
        reply(request_id, 'py-worker')
    elif method == 'echo':
        reply(request_id, args[0] if args else None)
    elif method == 'fail':
        fail(request_id, 3, 'boom')
    elif method == 'badversion':
        write_payload(request_id, 2, encode('x'), version=2)
    elif method == 'badid':
        write_payload(request_id + 1, 2, encode('x'))
    elif method == 'trailing':
        write_payload(request_id, 2, encode('x') + b'\x00')
    elif method == 'oversized':
        OUT.write((16 * 1024 * 1024 + 1).to_bytes(4, 'little'))
        OUT.flush()
        time.sleep(5)
    elif method == 'exit':
        sys.exit(1)
    else:
        fail(request_id, 9, 'unknown method ' + method)
"#;

fn python_available() -> bool {
    Command::new("python3")
        .arg("-c")
        .arg("import sys")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn spawn_python(script: &str) -> i64 {
    let arguments = value::list_new(vec![
        value::str_alloc("-c".to_string()),
        value::str_alloc(script.to_string()),
    ]);
    let args = [value::str_alloc("python3".to_string()), arguments];
    spawn(&args)
}

fn echo(handle: i64, text: &str) -> i64 {
    call(
        "call",
        &[
            handle,
            value::str_alloc("echo".to_string()),
            value::str_alloc(text.to_string()),
        ],
    )
}

#[test]
fn worker_handshake_echo_restart_and_close() {
    let _guard = test_guard();
    exc::init();
    if !python_available() {
        eprintln!("skipping sidecar worker test: python3 is not available");
        return;
    }

    let handle = spawn_python(PY_WORKER);
    assert_no_exception();

    let result = echo(handle, "hello");
    assert_no_exception();
    assert_eq!(value::as_str(result), Some("hello"));

    assert_eq!(alive(&[handle]), value::TRUE);
    assert_no_exception();

    assert_eq!(restart(&[handle]), NONE);
    assert_no_exception();

    let result = echo(handle, "after restart");
    assert_no_exception();
    assert_eq!(value::as_str(result), Some("after restart"));

    // A remote error keeps the worker usable.
    let failed = call("call", &[handle, value::str_alloc("fail".to_string())]);
    assert_eq!(failed, NONE);
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    assert_eq!(pending_message(), "boom");
    exc::clear();
    let result = echo(handle, "still here");
    assert_no_exception();
    assert_eq!(value::as_str(result), Some("still here"));

    assert_eq!(close(&[handle]), NONE);
    assert_eq!(close(&[handle]), NONE);
    assert_eq!(alive(&[handle]), value::FALSE);
    let _ = echo(handle, "closed");
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    assert!(pending_message().contains("handle is closed"));
    exc::clear();
}

#[test]
fn worker_protocol_violations_reset_the_slot() {
    let _guard = test_guard();
    exc::init();
    if !python_available() {
        eprintln!("skipping sidecar worker test: python3 is not available");
        return;
    }

    let handle = spawn_python(PY_WORKER);
    assert_no_exception();

    let cases: [(&str, &str); 4] = [
        ("badversion", "protocol version 2, expected 1"),
        ("badid", "does not match request id"),
        ("trailing", "trailing bytes after value"),
        ("oversized", "invalid frame length"),
    ];
    for (method, expected) in cases {
        let _ = call("call", &[handle, value::str_alloc(method.to_string())]);
        assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR), "{method}");
        let message = pending_message();
        assert!(message.contains(expected), "{method}: {message}");
        exc::clear();

        // The slot was reset; the next call respawns and works.
        let result = echo(handle, "recovered");
        assert_no_exception();
        assert_eq!(value::as_str(result), Some("recovered"), "{method}");
    }

    assert_eq!(close(&[handle]), NONE);
}

#[test]
fn worker_crash_is_reported_and_recovered() {
    let _guard = test_guard();
    exc::init();
    if !python_available() {
        eprintln!("skipping sidecar worker test: python3 is not available");
        return;
    }

    let handle = spawn_python(PY_WORKER);
    assert_no_exception();

    let _ = call("call", &[handle, value::str_alloc("exit".to_string())]);
    assert!(exc::pending(), "a vanished worker must raise");
    exc::clear();

    let result = echo(handle, "respawned");
    assert_no_exception();
    assert_eq!(value::as_str(result), Some("respawned"));

    assert_eq!(close(&[handle]), NONE);
}

#[test]
fn spawn_and_handshake_failures_raise_without_leaking_a_handle() {
    let _guard = test_guard();
    exc::init();
    if !python_available() {
        eprintln!("skipping sidecar worker test: python3 is not available");
        return;
    }

    let missing = [value::str_alloc(
        "/nonexistent/hydro-sidecar-program".to_string(),
    )];
    assert_eq!(spawn(&missing), NONE);
    assert_eq!(
        exc::pending_tag(),
        i64::from(crate::exc::FILE_NOT_FOUND_ERROR)
    );
    assert!(pending_message().contains("spawn failed"));
    exc::clear();

    // A worker that exits before answering the handshake.
    let silent = spawn_python("import sys\nsys.exit(0)\n");
    assert_eq!(silent, NONE);
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    assert!(pending_message().contains("handshake failed"));
    exc::clear();
}

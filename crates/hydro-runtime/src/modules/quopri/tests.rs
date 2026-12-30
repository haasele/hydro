#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn result(value: i64) -> Vec<u8> {
    value::as_bytes(value).expect("bytes result").to_vec()
}

/// Builds the expected byte string for an assertion.
fn expect(data: &[u8]) -> Vec<u8> {
    data.to_vec()
}

#[test]
fn simple_round_trip() {
    exc::init();
    let encoded = call("encodestring", &[bytes(b"hello world")]);
    assert!(!exc::pending());
    assert_eq!(result(encoded), expect(b"hello world"));
    assert_eq!(
        result(call("decodestring", &[encoded])),
        expect(b"hello world")
    );
    assert!(!exc::pending());
}

#[test]
fn encodes_edge_characters() {
    exc::init();
    assert_eq!(result(call("encodestring", &[bytes(b"=")])), expect(b"=3D"));
    assert_eq!(
        result(call("encodestring", &[bytes(b"\xff\x00")])),
        expect(b"=FF=00")
    );
    // Trailing whitespace is always encoded, interior tabs are not.
    assert_eq!(
        result(call("encodestring", &[bytes(b"a\tb c \nnext")])),
        expect(b"a\tb c=20\nnext")
    );
    assert_eq!(
        result(call("encodestring", &[bytes(b" \n")])),
        expect(b"=20\n")
    );
    assert_eq!(
        result(call("encodestring", &[bytes(b"  \n")])),
        expect(b" =20\n")
    );
    assert!(!exc::pending());
}

#[test]
fn quotetabs_encodes_all_whitespace() {
    exc::init();
    let encoded = call("encodestring", &[bytes(b"hello world"), value::TRUE]);
    assert_eq!(result(encoded), expect(b"hello=20world"));
    assert_eq!(
        result(call("encodestring", &[bytes(b"a\tb"), value::TRUE])),
        expect(b"a=09b")
    );
    assert!(!exc::pending());
}

#[test]
fn header_mode_uses_underscores() {
    exc::init();
    let encode = |data: &[u8]| call("encodestring", &[bytes(data), value::FALSE, value::TRUE]);
    assert_eq!(result(encode(b"hello world")), expect(b"hello_world"));
    assert_eq!(result(encode(b"a_b")), expect(b"a=5Fb"));
    assert_eq!(result(encode(b"a b")), expect(b"a_b"));
    assert_eq!(
        result(call("decodestring", &[bytes(b"hello_world"), value::TRUE])),
        expect(b"hello world")
    );
    // Without header mode the underscore stays literal.
    assert_eq!(
        result(call("decodestring", &[bytes(b"a_b")])),
        expect(b"a_b")
    );
    assert!(!exc::pending());
}

#[test]
fn soft_breaks_at_seventy_six_columns() {
    exc::init();
    let data = vec![b'a'; 80];
    let encoded = result(call("encodestring", &[bytes(&data)]));
    assert_eq!(encoded.len(), 82);
    assert_eq!(encoded.get(75..77), Some(&b"=\n"[..]));
    assert_eq!(result(call("decodestring", &[bytes(&encoded)])), data);

    // A first line ending in CRLF makes every soft break CRLF too.
    let mut source = b"a\r\n".to_vec();
    source.extend_from_slice(&[b'b'; 80]);
    let encoded_crlf = result(call("encodestring", &[bytes(&source)]));
    assert!(encoded_crlf
        .windows(3)
        .any(|window| window == &b"=\r\n"[..]));
    assert_eq!(
        result(call("decodestring", &[bytes(&encoded_crlf)])),
        source
    );
    assert!(!exc::pending());
}

#[test]
fn decode_handles_soft_breaks_and_bad_escapes() {
    exc::init();
    assert_eq!(
        result(call("decodestring", &[bytes(b"a=\nb")])),
        expect(b"ab")
    );
    assert_eq!(
        result(call("decodestring", &[bytes(b"a=\r\nb")])),
        expect(b"ab")
    );
    assert_eq!(
        result(call("decodestring", &[bytes(b"a=3db")])),
        expect(b"a=b")
    );
    // A `=` without a valid two-digit escape is preserved.
    assert_eq!(
        result(call("decodestring", &[bytes(b"x=ZZ")])),
        expect(b"x=ZZ")
    );
    assert_eq!(result(call("decodestring", &[bytes(b"x=")])), expect(b"x"));
    assert_eq!(
        result(call("decodestring", &[bytes(b"a==b")])),
        expect(b"a=b")
    );
    assert!(!exc::pending());
}

#[test]
fn string_inputs_and_type_errors() {
    exc::init();
    let text = value::str_alloc("abc=20def".to_string());
    assert_eq!(result(call("decodestring", &[text])), expect(b"abc def"));
    assert!(!exc::pending());

    // Encoding requires bytes.
    assert_eq!(call("encodestring", &[text]), NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    // Non-ASCII strings cannot be decoded.
    let non_ascii = value::str_alloc("café".to_string());
    assert_eq!(call("decodestring", &[non_ascii]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    let integer = value::encode_int(3).expect("representable");
    assert_eq!(call("encodestring", &[integer]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(call("unknown", &[]), NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

#[test]
fn b2a_qp_exposes_the_binascii_flags() {
    exc::init();
    // text_mode keeps line endings literal.
    assert_eq!(result(call("b2a_qp", &[bytes(b"a\nb")])), expect(b"a\nb"));
    // A padded None in the istext slot selects the documented default.
    assert_eq!(
        result(call("b2a_qp", &[bytes(b"a\nb"), value::FALSE, NONE])),
        expect(b"a\nb")
    );
    // istext=False encodes CR and LF for binary payloads.
    assert_eq!(
        result(call(
            "b2a_qp",
            &[bytes(b"a\r\nb"), value::FALSE, value::FALSE]
        )),
        expect(b"a=0D=0Ab")
    );
    // quotetabs encodes embedded spaces and tabs.
    assert_eq!(
        result(call("b2a_qp", &[bytes(b"a b\tc"), value::TRUE])),
        expect(b"a=20b=09c")
    );
    // header encodes spaces as underscores and a real underscore too.
    let header = |data: &[u8]| {
        call(
            "b2a_qp",
            &[bytes(data), value::FALSE, value::TRUE, value::TRUE],
        )
    };
    assert_eq!(result(header(b"a b\tc")), expect(b"a_b\tc"));
    assert_eq!(result(header(b"a_b")), expect(b"a=5Fb"));
    // Long lines get a soft break exactly like binascii.
    let encoded = result(call("b2a_qp", &[bytes(&[b'x'; 80])]));
    assert_eq!(encoded.len(), 82);
    assert_eq!(encoded.get(75..77), Some(&b"=\n"[..]));
    assert!(!exc::pending());
}

#[test]
fn a2b_qp_is_the_byte_level_decoder() {
    exc::init();
    assert_eq!(result(call("a2b_qp", &[bytes(b"a=0Ab")])), expect(b"a\nb"));
    assert_eq!(
        result(call("a2b_qp", &[bytes(b"a=0D=0Ab")])),
        expect(b"a\r\nb")
    );
    assert_eq!(
        result(call("a2b_qp", &[bytes(b"hello_world"), value::TRUE])),
        expect(b"hello world")
    );
    // Like `decodestring`, an ASCII str is accepted.
    let text = value::str_alloc("a=20b".to_string());
    assert_eq!(result(call("a2b_qp", &[text])), expect(b"a b"));
    assert!(!exc::pending());

    // Encoding still requires a bytes-like object.
    assert_eq!(result(call("b2a_qp", &[bytes(b"x")])), expect(b"x"));
    assert_eq!(call("b2a_qp", &[text]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    assert_eq!(call("b2a_qp", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn file_pair_requires_a_readable_input() {
    exc::init();
    // A plain bytes object has no `read` method, so the dispatcher raises.
    assert_eq!(
        call("encode", &[bytes(b"x"), bytes(b""), value::FALSE]),
        NONE
    );
    assert!(exc::pending());
    exc::clear();
    assert_eq!(call("decode", &[bytes(b"x"), bytes(b"")]), NONE);
    assert!(exc::pending());
    exc::clear();
}

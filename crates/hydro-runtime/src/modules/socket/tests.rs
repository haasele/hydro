#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[test]
fn socket_type_carries_the_context_manager_protocol() {
    exc::init();
    let sock = construct(&[]);
    assert!(!exc::pending(), "socket() failed unexpectedly");
    let roots = heap::root_values(&[sock]);
    let class = value::type_class(sock);

    // `unittest._enter_context` reads the special methods off the type and
    // calls them with the receiver passed explicitly.
    let enter = crate::core::methods::getattr(class, b"__enter__".as_ptr(), 9);
    assert!(!exc::pending(), "socket type must expose __enter__");
    let entered = crate::core::builtins::call(enter, 1, &sock as *const i64);
    assert!(!exc::pending());
    assert_eq!(entered, sock, "__enter__ returns the socket itself");

    // The same protocol through the instance: a bound read takes no
    // explicit receiver.
    let bound = crate::core::methods::getattr(sock, b"__enter__".as_ptr(), 9);
    assert!(!exc::pending());
    let rebound = crate::core::builtins::call(bound, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(rebound, sock);

    let exit = crate::core::methods::getattr(class, b"__exit__".as_ptr(), 8);
    assert!(!exc::pending(), "socket type must expose __exit__");
    let exit_args = [sock, NONE, NONE, NONE];
    let outcome = crate::core::builtins::call(exit, 4, exit_args.as_ptr());
    assert!(!exc::pending());
    assert_eq!(outcome, NONE);
    assert!(
        value::as_socket(sock).is_some_and(|state| state.lock().closed),
        "__exit__ closes the socket"
    );
    heap::release_roots(roots);
}

#[test]
fn global_default_timeout_is_a_cached_object_sentinel() {
    exc::init();
    let first = constant("socket", "_GLOBAL_DEFAULT_TIMEOUT");
    let second = constant("_socket", "_GLOBAL_DEFAULT_TIMEOUT");
    assert!(!exc::pending());
    assert_eq!(first, second, "sentinel identity must be stable");
    assert!(value::as_instance(first).is_some());
    assert!(!exc::pending());
}

#[test]
fn global_default_timeout_is_not_a_duration() {
    exc::init();
    let sentinel = global_default_timeout();
    assert_eq!(timeout_argument(sentinel), Ok(None));
    assert!(!exc::pending());
    // `create_connection` accepts the sentinel where `timeout` belongs.
    assert_eq!(timeout_argument(NONE), Ok(None));
    assert!(!exc::pending());
}

#[test]
fn create_server_binds_listens_and_records_reuse_options() {
    exc::init();
    let address = value::tuple_new(vec![
        value::str_alloc("127.0.0.1".to_string()),
        encode_int(0),
    ]);
    let keywords = vec![
        ("backlog".to_string(), encode_int(8)),
        ("reuse_port".to_string(), value::TRUE),
    ];
    let server = call_kw("socket", "create_server", &[address], keywords);
    assert!(!exc::pending());
    assert!(value::as_socket(server).is_some());

    let name = method(server, "getsockname", &[]);
    assert!(!exc::pending());
    let parts = value::as_tuple(name).expect("getsockname tuple");
    let port = value::as_integer(parts[1]).expect("bound port");
    assert!(port > 0, "ephemeral port must be assigned");
    assert_eq!(value::as_str(parts[0]), Some("127.0.0.1"));

    // `SO_REUSEADDR` is always set before bind; `SO_REUSEPORT` because the
    // keyword requested it. getsockopt reports the recorded values.
    let reuseaddr = method(server, "getsockopt", &[encode_int(1), encode_int(2)]);
    assert_eq!(value::as_integer(reuseaddr), Some(1));
    let reuseport = method(server, "getsockopt", &[encode_int(1), encode_int(15)]);
    assert_eq!(value::as_integer(reuseport), Some(1));

    // The socket is really listening: a client connects and `accept`
    // returns the connected stream.
    let client = TcpStream::connect(("127.0.0.1", port as u16)).expect("client connect");
    let accepted = method(server, "accept", &[]);
    assert!(!exc::pending());
    let pair = value::as_tuple(accepted).expect("accept tuple");
    assert!(value::as_socket(pair[0]).is_some());
    drop(client);
}

#[test]
fn create_server_rejects_positional_options_and_bad_keywords() {
    exc::init();
    let address = value::tuple_new(vec![
        value::str_alloc("127.0.0.1".to_string()),
        encode_int(0),
    ]);
    let _ = call("socket", "create_server", &[address, encode_int(AF_INET)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("create_server() takes 1 positional argument but 2 were given"));
    exc::clear();

    exc::init();
    let dual_stack = vec![("dualstack_ipv6".to_string(), value::TRUE)];
    let _ = call_kw("socket", "create_server", &[address], dual_stack);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("dualstack_ipv6 requires AF_INET6 family"));
    exc::clear();

    exc::init();
    let unknown = vec![("bogus".to_string(), encode_int(1))];
    let _ = call_kw("socket", "create_server", &[address], unknown);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(
        value::to_string(exc::pending_value()).contains("unexpected keyword argument 'bogus'")
    );
    exc::clear();

    exc::init();
    let _ = call("socket", "create_server", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("missing 1 required positional argument: 'address'"));
    exc::clear();
}

fn fqdn_text(args: &[i64]) -> String {
    let result = call("socket", "getfqdn", args);
    assert!(!exc::pending(), "getfqdn failed unexpectedly");
    value::as_str(result)
        .expect("getfqdn returns str")
        .to_string()
}

#[test]
fn getfqdn_strips_the_name_and_defaults_to_the_local_host() {
    exc::init();
    let empty = fqdn_text(&[]);
    assert!(!empty.is_empty(), "getfqdn() must name the local host");
    assert!(!empty.chars().any(char::is_whitespace), "{empty}");

    // Surrounding whitespace is stripped, and `0.0.0.0` means "this
    // host" just like an empty argument.
    let blank = fqdn_text(&[value::str_alloc("   ".to_string())]);
    assert_eq!(blank, empty);
    let wildcard = fqdn_text(&[value::str_alloc(" 0.0.0.0 ".to_string())]);
    assert_eq!(wildcard, empty);
    // Passing the host name itself goes through the same reverse lookup.
    let hostname = fqdn_text(&[value::str_alloc(gethostname())]);
    assert_eq!(hostname, empty);
}

#[test]
fn getfqdn_reverses_loopback_and_localhost() {
    exc::init();
    let localhost = fqdn_text(&[value::str_alloc("localhost".to_string())]);
    assert!(localhost.contains("localhost"), "{localhost}");

    // The v4 and v6 loopback entries resolve to the machine's own
    // localhost name; a host without a PTR record keeps the literal.
    let v4 = fqdn_text(&[value::str_alloc("127.0.0.1".to_string())]);
    assert!(!v4.is_empty());
    assert!(v4.contains("localhost") || v4 == "127.0.0.1", "{v4}");
    let v6 = fqdn_text(&[value::str_alloc("::1".to_string())]);
    assert!(v6.contains("localhost") || v6 == "::1", "{v6}");

    // `name` is a positional-or-keyword parameter upstream, and the
    // keyword form binds to the same slot.
    let keywords = vec![(
        "name".to_string(),
        value::str_alloc("localhost".to_string()),
    )];
    let keyword_call = call_kw("socket", "getfqdn", &[], keywords);
    assert_eq!(value::as_str(keyword_call), Some(localhost.as_str()));

    // CPython's `getfqdn` starts with `name.strip()`, so a non-str
    // argument raises `AttributeError`, not `TypeError`.
    exc::init();
    let _ = call("socket", "getfqdn", &[encode_int(1)]);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("'int' object has no attribute 'strip'"));
    exc::clear();
}

#[test]
fn tcp_nodelay_constant_reaches_the_kernel() {
    exc::init();
    let nodelay = constant("socket", "TCP_NODELAY");
    assert!(!exc::pending());
    #[cfg(unix)]
    assert_eq!(
        value::as_integer(nodelay),
        Some(i64::from(libc::TCP_NODELAY))
    );
    // `_socket` is the same native module under its accelerator name.
    assert_eq!(
        value::as_integer(constant("_socket", "TCP_NODELAY")),
        value::as_integer(nodelay)
    );
    // Every `TCP_*` option is a tagged Python int, never a raw C number.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    for name in [
        "TCP_MAXSEG",
        "TCP_KEEPIDLE",
        "TCP_USER_TIMEOUT",
        "TCP_FASTOPEN",
        "TCP_INQ",
    ] {
        let option = constant("socket", name);
        assert!(
            value::as_integer(option).is_some(),
            "socket.{name} is not a tagged int"
        );
    }

    // A bound stream socket owns a descriptor, so the option reaches the
    // kernel: a wrong constant number fails with ENOPROTOOPT instead of
    // being recorded silently.
    let sock = call(
        "socket",
        "socket",
        &[encode_int(AF_INET), encode_int(SOCK_STREAM)],
    );
    assert!(!exc::pending());
    let address = value::tuple_new(vec![
        value::str_alloc("127.0.0.1".to_string()),
        encode_int(0),
    ]);
    let _ = method(sock, "bind", &[address]);
    assert!(
        !exc::pending(),
        "bind failed: {}",
        value::to_string(exc::pending_value())
    );
    let level = encode_int(IPPROTO_TCP);
    assert_eq!(
        method(sock, "setsockopt", &[level, nodelay, encode_int(1)]),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(method(sock, "getsockopt", &[level, nodelay])),
        Some(1)
    );
}

// --- ssl.SSLContext / stdlib context factories -----------------------

/// A certificate/key pair used by the file-backed `ssl` tests
/// (`CN=localhost`, self-signed, test data only).
const TEST_CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBkTCCATegAwIBAgIUPqDSi0O65gIvseWR4wdYILNxClIwCgYIKoZIzj0EAwIw
FjEUMBIGA1UEAwwLUHlYIFRlc3QgQ0EwHhcNMjYxMDI1MjEwODQzWhcNMzYxMDIy
MjEwODQzWjAWMRQwEgYDVQQDDAtQeVggVGVzdCBDQTBZMBMGByqGSM49AgEGCCqG
SM49AwEHA0IABKdTR5KrBiJF8cUlL/EtVQmFRdm+SfG8tGiCb6zLzpj86JZhYUOI
IH/3xL6jy0cMM9X98bDeQxezSGcLDIe0jZGjYzBhMB0GA1UdDgQWBBS8GSQ6Jzww
MhXkMB3Bf1H82R1IpzAfBgNVHSMEGDAWgBS8GSQ6JzwwMhXkMB3Bf1H82R1IpzAP
BgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQDAgNIADBF
AiAiNg1QVfYNPIMHV5DAhydW04m11vc/HQnlOi/UniwH/AIhAIFyOF0aRbQOiNRl
qu1DRtUYcaAjRxO7epvoE/5g3rZf
-----END CERTIFICATE-----
";

const TEST_CERT_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBvjCCAWWgAwIBAgIUP9Qi57ffGs1l9SGvBbAg2yBHrLgwCgYIKoZIzj0EAwIw
FjEUMBIGA1UEAwwLUHlYIFRlc3QgQ0EwHhcNMjYxMDI1MjEwODQzWhcNMzYxMDIy
MjEwODQzWjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjO
PQMBBwNCAAQd3u7zRhk7+BASAbxK7WwLExCm5Dp+71j8tiiLp+I9mY09AZQ9a0zN
J1s0W6b/JtOS+WMzlYxDm5x0bvGxQqbSo4GSMIGPMBoGA1UdEQQTMBGCCWxvY2Fs
aG9zdIcEfwAAATAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIHgDATBgNVHSUE
DDAKBggrBgEFBQcDATAdBgNVHQ4EFgQUt4vz30/o5JQFkxcdLBzsuuZNl1YwHwYD
VR0jBBgwFoAUvBkkOic8MDIV5DAdwX9R/NkdSKcwCgYIKoZIzj0EAwIDRwAwRAIg
MMtdgSH5E4RTe+6ZN1LnDk14EXGy1HG3NEA/Q34mg5QCIBg6iDOH9QWMzwHnujWB
3KtoWZ/dHdSIL9Nv+HV1m32P
-----END CERTIFICATE-----
";

const TEST_KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEIErV9AbQP8JYpvIVWvfAlYMHOI2fQi5HC+82OxiZ5QeEoAoGCCqGSM49
AwEHoUQDQgAEHd7u80YZO/gQEgG8Su1sCxMQpuQ6fu9Y/LYoi6fiPZmNPQGUPWtM
zSdbNFum/ybTkvljM5WMQ5ucdG7xsUKm0g==
-----END EC PRIVATE KEY-----
";

fn ssl_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("hydro-ssl-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temporary directory");
    dir
}

fn write_fixture(dir: &std::path::Path, name: &str, contents: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("fixture file");
    path.to_string_lossy().into_owned()
}

fn ssl_text(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

fn new_context(protocol: i64) -> i64 {
    let context = ssl_call("SSLContext", &[encode_int(protocol)]);
    assert!(
        !exc::pending(),
        "SSLContext({protocol}) raised: {}",
        value::to_string(exc::pending_value())
    );
    context
}

fn context_get(context: i64, name: &str) -> i64 {
    let result = crate::methods::getattr(context, name.as_ptr(), name.len());
    assert!(
        !exc::pending(),
        "reading {name} raised: {}",
        value::to_string(exc::pending_value())
    );
    result
}

fn context_set(context: i64, name: &str, new_value: i64) -> i64 {
    crate::methods::setattr(context, name.as_ptr(), name.len(), new_value)
}

fn context_method(context: i64, name: &str, args: &[i64]) -> i64 {
    crate::methods::call(
        context,
        name.as_ptr(),
        name.len(),
        args.len(),
        args.as_ptr(),
    )
}

fn context_error_message() -> String {
    value::to_string(exc::pending_value())
}

#[test]
fn ssl_context_defaults_follow_the_protocol() {
    exc::init();
    let client = new_context(PROTOCOL_TLS_CLIENT);
    assert_eq!(
        value::as_integer(context_get(client, "verify_mode")),
        Some(CERT_REQUIRED)
    );
    assert_eq!(context_get(client, "check_hostname"), value::TRUE);
    assert_eq!(
        value::as_integer(context_get(client, "protocol")),
        Some(PROTOCOL_TLS_CLIENT)
    );
    assert_eq!(context_get(client, "post_handshake_auth"), value::FALSE);
    assert_eq!(
        value::as_integer(context_get(client, "options")),
        Some(OP_ALL)
    );
    assert_eq!(
        value::instance_class_value(client).and_then(value::class_display_name),
        Some("SSLContext")
    );

    // `SSLContext()` without a protocol is CPython's generic
    // `PROTOCOL_TLS`, which verifies nothing.
    let generic = ssl_call("SSLContext", &[]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(generic, "protocol")),
        Some(PROTOCOL_TLS)
    );
    assert_eq!(
        value::as_integer(context_get(generic, "verify_mode")),
        Some(CERT_NONE)
    );
    assert_eq!(context_get(generic, "check_hostname"), value::FALSE);

    let server = new_context(PROTOCOL_TLS_SERVER);
    assert_eq!(
        value::as_integer(context_get(server, "verify_mode")),
        Some(CERT_NONE)
    );
    assert_eq!(context_get(server, "check_hostname"), value::FALSE);

    exc::init();
    let _ = ssl_call("SSLContext", &[encode_int(99)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message().contains("Unsupported protocol version"));
    exc::clear();
}

#[test]
fn check_hostname_and_verify_mode_stay_consistent() {
    exc::init();
    let context = new_context(PROTOCOL_TLS_CLIENT);

    // CERT_NONE is rejected while host-name checking is enabled.
    assert_eq!(
        context_set(context, "verify_mode", encode_int(CERT_NONE)),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message()
        .contains("Cannot set verify_mode to CERT_NONE when check_hostname is enabled."));
    exc::clear();

    // Out-of-range and non-integer modes are rejected.
    assert_eq!(context_set(context, "verify_mode", encode_int(7)), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message().contains("invalid verify_mode"));
    exc::clear();

    assert_eq!(
        context_set(context, "verify_mode", ssl_text("unverified")),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(context_error_message().contains("verify_mode must be an integer"));
    exc::clear();

    // Disabling host-name checking frees CERT_NONE, and re-enabling it
    // afterwards is then rejected.
    assert_eq!(context_set(context, "check_hostname", value::FALSE), NONE);
    assert!(!exc::pending());
    assert_eq!(
        context_set(context, "verify_mode", encode_int(CERT_NONE)),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(context, "verify_mode")),
        Some(CERT_NONE)
    );
    assert_eq!(context_set(context, "check_hostname", value::TRUE), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message()
        .contains("Cannot set check_hostname to True when verify_mode is CERT_NONE"));
    exc::clear();

    // CERT_OPTIONAL keeps host-name checking available.
    let optional = new_context(PROTOCOL_TLS_CLIENT);
    assert_eq!(
        context_set(optional, "verify_mode", encode_int(CERT_OPTIONAL)),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(context_get(optional, "check_hostname"), value::TRUE);
    assert_eq!(
        value::as_integer(context_get(optional, "verify_mode")),
        Some(CERT_OPTIONAL)
    );
}

#[test]
fn load_verify_locations_reads_real_ca_files() {
    exc::init();
    let dir = ssl_temp_dir("ca");
    let ca_file = write_fixture(&dir, "ca.pem", TEST_CA_PEM);
    let context = new_context(PROTOCOL_TLS_CLIENT);
    assert_eq!(
        ssl_call(
            "_ssl_context_load_verify_locations",
            &[context, ssl_text(&ca_file), NONE, NONE],
        ),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(context_roots(context).len(), 1);

    // `cadata` loads the same PEM text from memory.
    let keyword_context = new_context(PROTOCOL_TLS_CLIENT);
    let loaded = context_method(
        keyword_context,
        "load_verify_locations",
        &[NONE, NONE, ssl_text(TEST_CA_PEM)],
    );
    assert_eq!(loaded, NONE);
    assert!(!exc::pending());
    assert_eq!(context_roots(keyword_context).len(), 1);

    // All three sources omitted is CPython's TypeError.
    exc::init();
    let _ = ssl_call(
        "_ssl_context_load_verify_locations",
        &[context, NONE, NONE, NONE],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(context_error_message().contains("cannot be all omitted"));
    exc::clear();

    // A missing file keeps the OS errno text, and a file without a
    // certificate is an SSL-tagged OSError.
    let missing = dir.join("missing.pem");
    let _ = ssl_call(
        "_ssl_context_load_verify_locations",
        &[context, ssl_text(&missing.to_string_lossy()), NONE, NONE],
    );
    assert_eq!(
        exc::pending_tag(),
        crate::exc::FILE_NOT_FOUND_ERROR as i64
    );
    assert!(context_error_message().contains("No such file"));
    exc::clear();

    let garbage = write_fixture(&dir, "garbage.pem", "not a certificate\n");
    let _ = ssl_call(
        "_ssl_context_load_verify_locations",
        &[context, ssl_text(&garbage), NONE, NONE],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(context_error_message().contains("no certificates found"));
    exc::clear();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_cert_chain_reads_real_certificate_and_key_files() {
    exc::init();
    let dir = ssl_temp_dir("chain");
    let cert_file = write_fixture(&dir, "cert.pem", TEST_CERT_PEM);
    let key_file = write_fixture(&dir, "key.pem", TEST_KEY_PEM);
    let context = new_context(PROTOCOL_TLS_CLIENT);
    assert_eq!(
        ssl_call(
            "_ssl_context_load_cert_chain",
            &[context, ssl_text(&cert_file), ssl_text(&key_file), NONE],
        ),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(context_cert_chain(context).len(), 1);
    let key = context_attr(context, "_key").expect("private key stored");
    assert!(value::as_bytes(key).is_some_and(|bytes| !bytes.is_empty()));

    // The second argument is an unsupported encrypted-key password.
    let password_context = new_context(PROTOCOL_TLS_CLIENT);
    let _ = ssl_call(
        "_ssl_context_load_cert_chain",
        &[
            password_context,
            ssl_text(&cert_file),
            ssl_text(&key_file),
            ssl_text("secret"),
        ],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(context_error_message().contains("encrypted private keys"));
    exc::clear();

    // A missing certificate file and an unparsable key both fail.
    let missing = dir.join("missing.pem");
    let _ = ssl_call(
        "_ssl_context_load_cert_chain",
        &[context, ssl_text(&missing.to_string_lossy()), NONE, NONE],
    );
    assert_eq!(
        exc::pending_tag(),
        crate::exc::FILE_NOT_FOUND_ERROR as i64
    );
    exc::clear();

    let bad_key = write_fixture(&dir, "bad-key.pem", "not a private key\n");
    let _ = ssl_call(
        "_ssl_context_load_cert_chain",
        &[context, ssl_text(&cert_file), ssl_text(&bad_key), NONE],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(context_error_message().contains("could not load the private key"));
    exc::clear();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn set_alpn_protocols_validates_and_stores_names() {
    exc::init();
    let context = new_context(PROTOCOL_TLS_CLIENT);
    let protocols =
        value::list_new(vec![ssl_text("h2"), value::bytes_new(b"http/1.1".to_vec())]);
    assert_eq!(
        context_method(context, "set_alpn_protocols", &[protocols]),
        NONE
    );
    assert!(!exc::pending());
    let stored = context_alpn(context);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0], b"h2".to_vec());
    assert_eq!(stored[1], b"http/1.1".to_vec());

    // An empty and an over-long name are rejected with `SSLError`
    // (`OSError` in this runtime).
    for bad in [b"".to_vec(), vec![b'a'; 256]] {
        let names = value::list_new(vec![value::bytes_new(bad)]);
        assert_eq!(
            context_method(context, "set_alpn_protocols", &[names]),
            NONE
        );
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);
        assert!(context_error_message().contains("ALPN protocols must be 1 to 255"));
        exc::clear();
    }

    // A non-bytes item and a non-sequence argument are `TypeError`.
    let mixed = value::list_new(vec![encode_int(1)]);
    assert_eq!(
        context_method(context, "set_alpn_protocols", &[mixed]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(context_error_message().contains("protocol name must be str or bytes"));
    exc::clear();

    assert_eq!(
        context_method(context, "set_alpn_protocols", &[encode_int(1)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(context_error_message().contains("must be a sequence"));
    exc::clear();

    // An empty sequence clears the list again.
    let empty = value::list_new(Vec::new());
    assert_eq!(
        context_method(context, "set_alpn_protocols", &[empty]),
        NONE
    );
    assert!(!exc::pending());
    assert!(context_alpn(context).is_empty());
}

#[test]
fn post_handshake_auth_and_options_are_writable_flags() {
    exc::init();
    let context = new_context(PROTOCOL_TLS_CLIENT);
    assert_eq!(context_get(context, "post_handshake_auth"), value::FALSE);
    assert_eq!(
        context_set(context, "post_handshake_auth", value::TRUE),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(context_get(context, "post_handshake_auth"), value::TRUE);
    // Truthiness, not identity, decides the stored flag.
    assert_eq!(
        context_set(context, "post_handshake_auth", encode_int(0)),
        NONE
    );
    assert_eq!(context_get(context, "post_handshake_auth"), value::FALSE);
    // rustls has no post-handshake authentication for clients; the flag
    // is stored (CPython reads it in `http.client`) but never used.

    assert_eq!(context_set(context, "options", encode_int(3)), NONE);
    assert!(!exc::pending());
    assert_eq!(value::as_integer(context_get(context, "options")), Some(3));
    assert_eq!(context_set(context, "options", ssl_text("opts")), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn stdlib_context_matches_cpython_defaults() {
    exc::init();
    // `ssl._create_stdlib_context()` is the unverified context the stdlib
    // mail/FTP clients ask for by default.
    let unverified = ssl_call_kw("_create_stdlib_context", &[], Vec::new());
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(unverified, "protocol")),
        Some(PROTOCOL_TLS_CLIENT)
    );
    assert_eq!(
        value::as_integer(context_get(unverified, "verify_mode")),
        Some(CERT_NONE)
    );
    assert_eq!(context_get(unverified, "check_hostname"), value::FALSE);
    // No certificate store is touched without verification.
    assert!(!context_bool(unverified, "_default_roots", false));

    // `_create_unverified_context` is the same factory under its real
    // CPython name.
    let alias = ssl_call("_create_unverified_context", &[]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(alias, "verify_mode")),
        Some(CERT_NONE)
    );

    // Explicit verification loads the Mozilla roots.
    let verified = ssl_call_kw(
        "_create_stdlib_context",
        &[],
        vec![
            ("cert_reqs".to_string(), encode_int(CERT_REQUIRED)),
            ("check_hostname".to_string(), value::TRUE),
        ],
    );
    assert!(
        !exc::pending(),
        "verified context raised: {}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        value::as_integer(context_get(verified, "verify_mode")),
        Some(CERT_REQUIRED)
    );
    assert_eq!(context_get(verified, "check_hostname"), value::TRUE);
    assert!(context_bool(verified, "_default_roots", false));

    // The CLIENT_AUTH purpose selects the server protocol. A server context
    // can serve, but only after `load_cert_chain()` supplied a certificate
    // and key; wrapping without one reports the missing chain.
    let purposes = ssl_constant("Purpose");
    let client_auth =
        crate::methods::getattr(purposes, b"CLIENT_AUTH".as_ptr(), "CLIENT_AUTH".len());
    assert!(!exc::pending());
    let server_context = ssl_call_kw(
        "_create_stdlib_context",
        &[],
        vec![("purpose".to_string(), client_auth)],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(server_context, "protocol")),
        Some(PROTOCOL_TLS_SERVER)
    );
    let socket = call(
        "socket",
        "socket",
        &[encode_int(AF_INET), encode_int(SOCK_STREAM)],
    );
    assert!(!exc::pending());
    let wrapped = ssl_call("_ssl_context_wrap_socket", &[server_context, socket, NONE]);
    assert_eq!(wrapped, NONE);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(context_error_message().contains("no certificate chain"));
    exc::clear();
    let _ = method(socket, "close", &[]);

    // A bogus purpose is `TypeError`, and `keyfile` requires `certfile`.
    exc::init();
    let _ = ssl_call_kw(
        "_create_stdlib_context",
        &[],
        vec![("purpose".to_string(), ssl_text("bogus"))],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    exc::init();
    let _ = ssl_call_kw(
        "_create_stdlib_context",
        &[],
        vec![("keyfile".to_string(), ssl_text("key.pem"))],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message().contains("certfile must be specified"));
    exc::clear();

    // Explicit CA files really load.
    let dir = ssl_temp_dir("stdlib");
    let ca_file = write_fixture(&dir, "ca.pem", TEST_CA_PEM);
    let context = ssl_call_kw(
        "_create_stdlib_context",
        &[],
        vec![("cafile".to_string(), ssl_text(&ca_file))],
    );
    assert!(!exc::pending());
    assert_eq!(context_roots(context).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn default_https_context_is_create_default_context() {
    exc::init();
    let context = ssl_call("_create_default_https_context", &[]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(context, "protocol")),
        Some(PROTOCOL_TLS_CLIENT)
    );
    assert_eq!(
        value::as_integer(context_get(context, "verify_mode")),
        Some(CERT_REQUIRED)
    );
    assert_eq!(context_get(context, "check_hostname"), value::TRUE);
    assert!(context_bool(context, "_default_roots", false));

    let keyword = ssl_call_kw("_create_default_https_context", &[], Vec::new());
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(keyword, "verify_mode")),
        Some(CERT_REQUIRED)
    );

    // `create_default_context` validates its purpose selector too.
    let purposes = ssl_constant("Purpose");
    let client_auth =
        crate::methods::getattr(purposes, b"CLIENT_AUTH".as_ptr(), "CLIENT_AUTH".len());
    let server = ssl_call("create_default_context", &[client_auth]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(context_get(server, "protocol")),
        Some(PROTOCOL_TLS_SERVER)
    );
    assert_eq!(
        value::as_integer(context_get(server, "verify_mode")),
        Some(CERT_NONE)
    );
}

#[test]
fn ssl_exports_ssl_socket_and_purpose_values() {
    exc::init();
    let ssl_socket = ssl_constant("SSLSocket");
    assert!(!exc::pending());
    assert!(value::as_class(ssl_socket).is_some());
    assert!(value::is_subclass_of(ssl_socket, value::socket_class()));

    let purposes = ssl_constant("Purpose");
    assert!(!exc::pending());
    assert!(value::as_class(purposes).is_some());
    for name in ["SERVER_AUTH", "CLIENT_AUTH"] {
        let member = crate::methods::getattr(purposes, name.as_ptr(), name.len());
        assert!(!exc::pending(), "Purpose.{name} must resolve");
        assert_eq!(
            value::instance_class_value(member).and_then(value::class_display_name),
            Some("Purpose")
        );
        let oid = crate::methods::getattr(member, b"oid".as_ptr(), 3);
        assert!(!exc::pending());
        assert!(value::as_str(oid).is_some_and(|oid| oid.starts_with("1.3.6.1.5.5.7.3.")));
    }
    let server_auth =
        crate::methods::getattr(purposes, b"SERVER_AUTH".as_ptr(), "SERVER_AUTH".len());
    let client_auth =
        crate::methods::getattr(purposes, b"CLIENT_AUTH".as_ptr(), "CLIENT_AUTH".len());
    assert_ne!(server_auth, client_auth);
}

#[test]
fn wrap_socket_reports_unsupported_and_missing_hostname() {
    exc::init();
    let context = new_context(PROTOCOL_TLS_CLIENT);
    let socket = call(
        "socket",
        "socket",
        &[encode_int(AF_INET), encode_int(SOCK_STREAM)],
    );
    assert!(!exc::pending());

    // `check_hostname` is on for a client context, so a wrap without a
    // server name is CPython's `ValueError`.
    let _ = ssl_call("_ssl_context_wrap_socket", &[context, socket, NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message().contains("check_hostname requires server_hostname"));
    exc::clear();

    // A non-socket argument is rejected before any TLS work.
    let _ = ssl_call(
        "_ssl_context_wrap_socket",
        &[context, encode_int(1), ssl_text("localhost")],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(context_error_message().contains("must be a socket"));
    exc::clear();

    let _ = method(socket, "close", &[]);
}

#[test]
fn socket_exception_classes_follow_cpython_314() {
    exc::init();
    let os_error = exc::exception_class(OS_ERROR);
    let timeout_class = exc::exception_class(TIMEOUT_ERROR);

    // `socket.error` is the `OSError` class itself and `socket.timeout` is
    // `TimeoutError` (CPython 3.10+); neither is a distinct subclass.
    for module in ["socket", "_socket"] {
        assert_eq!(class_value(module, "error"), Some(os_error), "{module}.error");
        assert_eq!(
            class_value(module, "timeout"),
            Some(timeout_class),
            "{module}.timeout"
        );
    }

    // `gaierror`/`herror` are distinct direct `OSError` subclasses, cached so
    // both module spellings return one class object.
    let gaierror = class_value("socket", "gaierror").expect("socket.gaierror");
    let herror = class_value("socket", "herror").expect("socket.herror");
    assert_ne!(gaierror, os_error);
    assert_ne!(herror, os_error);
    assert_ne!(gaierror, herror);
    for (name, class) in [("gaierror", gaierror), ("herror", herror)] {
        assert_eq!(value::class_display_name(class), Some(name));
        // `__base__` is the next entry after the class itself in its MRO.
        assert_eq!(value::class_mro(class).get(1), Some(&os_error), "{name}");
        assert_eq!(
            value::exception_tag_of_derived_class(class),
            Some(OS_ERROR),
            "{name}"
        );
        let base = crate::methods::getattr(class, b"__base__".as_ptr(), "__base__".len());
        assert_eq!(base, os_error, "{name}.__base__");
        assert!(value::is_subclass_of(class, os_error), "{name}");
        assert_eq!(class_value("_socket", name), Some(class), "_socket.{name}");
    }

    // The inherited `OSError` constructor parses `(errno, strerror)`, so
    // resolver errors keep CPython's errno members and `str()`.
    let message = value::str_alloc("Name or service not known".to_string());
    let args = [encode_int(2), message];
    let roots = heap::root_values(&args);
    let instance = crate::builtins::call(gaierror, 2, args.as_ptr());
    assert!(!exc::pending());
    assert!(value::as_exc_instance(instance).is_some());
    assert_eq!(value::type_class(instance), gaierror);
    let errno = crate::methods::getattr(instance, b"errno".as_ptr(), "errno".len());
    let strerror = crate::methods::getattr(instance, b"strerror".as_ptr(), "strerror".len());
    assert_eq!(value::as_integer(errno), Some(2));
    assert_eq!(value::as_str(strerror), Some("Name or service not known"));
    assert_eq!(
        value::to_string(instance),
        "[Errno 2] Name or service not known"
    );

    // `raise gaierror(...)` is caught by `except gaierror`, the inherited
    // `except OSError`/`except Exception` handlers, but not the sibling
    // `herror` class.
    let _ = exc::raise_value(instance);
    let pending = exc::pending_value();
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert_eq!(exc::matches_handler_value(pending, gaierror), 1);
    assert_eq!(exc::matches_handler_value(pending, herror), 0);
    assert_eq!(exc::matches_handler_value(pending, os_error), 1);
    let exception = exc::exception_class(crate::exc::EXCEPTION);
    assert_eq!(exc::matches_handler_value(pending, exception), 1);
    exc::clear();
    heap::release_roots(roots);

    // `raise socket.herror` (the class itself) allocates the no-argument
    // instance and keeps its class, so the OSError handlers still match.
    let _ = exc::raise_value(herror);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    let pending = exc::pending_value();
    assert_eq!(value::type_class(pending), herror);
    assert_eq!(exc::matches_handler_value(pending, herror), 1);
    assert_eq!(exc::matches_handler_value(pending, os_error), 1);
    exc::clear();

    // A `TimeoutError` instance keeps the alias class and is catchable both
    // by its own name and by the inherited `OSError`.
    let message = value::str_alloc("timed out".to_string());
    let roots = heap::root_values(&[message]);
    let instance = crate::builtins::call(timeout_class, 1, &message as *const i64);
    assert!(!exc::pending());
    assert_eq!(value::type_class(instance), timeout_class);
    let _ = exc::raise_value(instance);
    assert_eq!(exc::pending_tag(), TIMEOUT_ERROR as i64);
    let pending = exc::pending_value();
    assert_eq!(exc::matches_handler_value(pending, timeout_class), 1);
    assert_eq!(exc::matches_handler_value(pending, os_error), 1);
    exc::clear();
    heap::release_roots(roots);

    // A real socket timeout raises the same class the module exposes, so
    // `except socket.timeout:` and `except OSError:` both catch it.
    assert_eq!(timeout_error(), NONE);
    assert_eq!(exc::pending_tag(), TIMEOUT_ERROR as i64);
    let pending = exc::pending_value();
    assert_eq!(value::to_string(pending), "timed out");
    assert_eq!(exc::matches_handler_value(pending, timeout_class), 1);
    assert_eq!(exc::matches_handler_value(pending, os_error), 1);
    exc::clear();
}

#[cfg(unix)]
#[test]
fn cmsg_sizes_match_the_platform_macros() {
    exc::init();
    for length in [0_i64, 1, 4, 16, 4096] {
        let space = call("socket", "CMSG_SPACE", &[encode_int(length)]);
        assert!(!exc::pending(), "CMSG_SPACE({length}) failed");
        // SAFETY: the macro is pure arithmetic on an in-range value.
        let expected_space = unsafe { libc::CMSG_SPACE(length as libc::c_uint) };
        assert_eq!(
            value::as_integer(space),
            Some(i64::from(expected_space)),
            "CMSG_SPACE({length})"
        );

        let len = call("socket", "CMSG_LEN", &[encode_int(length)]);
        assert!(!exc::pending(), "CMSG_LEN({length}) failed");
        // SAFETY: as above.
        let expected_len = unsafe { libc::CMSG_LEN(length as libc::c_uint) };
        assert_eq!(
            value::as_integer(len),
            Some(i64::from(expected_len)),
            "CMSG_LEN({length})"
        );
    }
    // The header itself is the zero-length control message; the padded
    // buffer adds the trailing alignment.
    let header = call("socket", "CMSG_LEN", &[encode_int(0)]);
    let space = call("socket", "CMSG_SPACE", &[encode_int(0)]);
    assert!(!exc::pending());
    assert!(
        value::as_integer(space).unwrap() >= value::as_integer(header).unwrap(),
        "CMSG_SPACE(0) must include the trailing padding"
    );
}

#[cfg(unix)]
#[test]
fn cmsg_rejects_out_of_range_lengths() {
    exc::init();
    for name in ["CMSG_SPACE", "CMSG_LEN"] {
        for length in [-1_i64, i64::from(i32::MAX)] {
            let _ = call("socket", name, &[encode_int(length)]);
            assert_eq!(
                exc::pending_tag(),
                crate::exc::OVERFLOW_ERROR as i64,
                "{name}({length})"
            );
            assert!(context_error_message().contains("argument out of range"));
            exc::clear();
        }
        // CPython parses the length with `n`, so a non-int is a TypeError.
        let _ = call("socket", name, &[value::str_alloc("8".to_string())]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64, "{name}");
        exc::clear();
    }
}

#[cfg(unix)]
#[test]
fn fromfd_duplicates_the_descriptor_instead_of_adopting_it() {
    exc::init();
    let pair = socketpair(&[]);
    assert!(!exc::pending(), "socketpair() failed");
    let socks = value::as_tuple(pair).expect("socketpair tuple");
    let (left, right) = (socks[0], socks[1]);
    let roots = heap::root_values(&[pair, left, right]);

    let fd = value::as_integer(method(left, "fileno", &[])).expect("fileno");
    let wrapped = call(
        "socket",
        "fromfd",
        &[encode_int(fd), encode_int(AF_UNIX), encode_int(SOCK_STREAM)],
    );
    assert!(!exc::pending(), "fromfd() failed");
    let wrapped_roots = heap::root_values(&[wrapped]);
    assert!(value::as_socket(wrapped).is_some());
    let wrapped_fd = value::as_integer(method(wrapped, "fileno", &[])).expect("wrapped fileno");
    assert_ne!(wrapped_fd, fd, "fromfd() must duplicate the descriptor");

    // Data written through the duplicate reaches the peer, and the original
    // descriptor still works afterwards: it was neither adopted nor closed.
    let payload = value::bytes_new(b"ping".to_vec());
    let sent = method(wrapped, "send", &[payload]);
    assert!(!exc::pending());
    assert_eq!(value::as_integer(sent), Some(4));

    let received = method(right, "recv", &[encode_int(4)]);
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(received), Some(b"ping".as_slice()));

    let sent_again = method(left, "send", &[payload]);
    assert!(!exc::pending(), "the caller's descriptor must stay open");
    assert_eq!(value::as_integer(sent_again), Some(4));
    assert_eq!(
        value::as_bytes(method(right, "recv", &[encode_int(4)])),
        Some(b"ping".as_slice())
    );

    method(wrapped, "close", &[]);
    method(left, "close", &[]);
    method(right, "close", &[]);
    heap::release_roots(wrapped_roots);
    heap::release_roots(roots);
}

#[cfg(unix)]
#[test]
fn fromfd_accepts_keywords_and_rejects_non_sockets() {
    exc::init();
    let pair = socketpair(&[]);
    assert!(!exc::pending());
    let socks = value::as_tuple(pair).expect("socketpair tuple");
    let left = socks[0];
    let roots = heap::root_values(&[pair, left]);
    let fd = value::as_integer(method(left, "fileno", &[])).expect("fileno");

    let wrapped = call_kw(
        "socket",
        "fromfd",
        &[encode_int(fd)],
        vec![
            ("family".to_string(), encode_int(AF_UNIX)),
            ("type".to_string(), encode_int(SOCK_STREAM)),
            ("proto".to_string(), encode_int(0)),
        ],
    );
    assert!(!exc::pending(), "fromfd(family=..., type=...) failed");
    let wrapped_roots = heap::root_values(&[wrapped]);
    assert!(value::as_socket(wrapped).is_some());
    method(wrapped, "close", &[]);
    method(left, "close", &[]);
    heap::release_roots(wrapped_roots);
    heap::release_roots(roots);

    // A regular file is not a socket: `getsockopt(SO_TYPE)` fails with
    // ENOTSOCK and `fromfd` must report OSError, like CPython's constructor.
    let file = std::fs::File::open("/dev/null").expect("/dev/null");
    let file_fd = {
        use std::os::unix::io::AsRawFd;
        file.as_raw_fd()
    };
    let _ = call(
        "socket",
        "fromfd",
        &[encode_int(i64::from(file_fd)), encode_int(AF_UNIX), encode_int(SOCK_STREAM)],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();
    assert!(
        file.metadata().is_ok(),
        "fromfd() must not consume the caller's descriptor"
    );

    // A negative descriptor is rejected before any syscall, as CPython does
    // in `socket(fileno=-1)`.
    let _ = call(
        "socket",
        "fromfd",
        &[encode_int(-1), encode_int(AF_UNIX), encode_int(SOCK_STREAM)],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert!(context_error_message().contains("negative file descriptor"));
    exc::clear();
}

// --- AF_UNIX stream sockets ------------------------------------------

#[cfg(unix)]
fn unix_temp_socket_path(tag: &str) -> (String, std::path::PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "hydro-unix-{tag}-{}-{nanos}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    (path.to_string_lossy().into_owned(), path)
}

#[cfg(unix)]
fn unix_stream_socket() -> i64 {
    let sock = call(
        "socket",
        "socket",
        &[encode_int(AF_UNIX), encode_int(SOCK_STREAM)],
    );
    assert!(
        !exc::pending(),
        "socket(AF_UNIX, SOCK_STREAM) failed: {}",
        value::to_string(exc::pending_value())
    );
    sock
}

#[cfg(unix)]
#[test]
fn af_unix_stream_socket_binds_connects_and_exchanges_data() {
    exc::init();
    let (path_text, path) = unix_temp_socket_path("roundtrip");
    let path_value = value::str_alloc(path_text.clone());
    let path_roots = heap::root_values(&[path_value]);
    let server = unix_stream_socket();
    let server_roots = heap::root_values(&[server]);

    assert_eq!(
        attribute(server, "family").and_then(value::as_integer),
        Some(AF_UNIX)
    );
    assert_eq!(
        attribute(server, "type").and_then(value::as_integer),
        Some(SOCK_STREAM)
    );
    assert_eq!(
        attribute(server, "proto").and_then(value::as_integer),
        Some(0)
    );
    let server_fd = value::as_integer(method(server, "fileno", &[])).expect("fileno");
    assert!(server_fd >= 0, "AF_UNIX socket must own a descriptor");

    let _ = method(server, "bind", &[path_value]);
    assert!(
        !exc::pending(),
        "bind failed: {}",
        value::to_string(exc::pending_value())
    );
    let local = method(server, "getsockname", &[]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(local), Some(path_text.as_str()));
    let _ = method(server, "listen", &[encode_int(16)]);
    assert!(!exc::pending());

    let client = unix_stream_socket();
    let client_roots = heap::root_values(&[client]);
    let connected = method(client, "connect", &[path_value]);
    assert!(
        !exc::pending(),
        "connect failed: {}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(connected, NONE);
    let peer = method(client, "getpeername", &[]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(peer), Some(path_text.as_str()));
    let client_local = method(client, "getsockname", &[]);
    assert_eq!(value::as_str(client_local), Some(""));
    let connect_error = method(
        client,
        "getsockopt",
        &[encode_int(SOL_SOCKET), encode_int(4)],
    );
    assert_eq!(value::as_integer(connect_error), Some(0));

    let accepted = method(server, "accept", &[]);
    assert!(
        !exc::pending(),
        "accept failed: {}",
        value::to_string(exc::pending_value())
    );
    let accepted_pair = value::as_tuple(accepted).expect("accept tuple");
    let accepted_sock = accepted_pair[0];
    let accepted_addr = accepted_pair[1];
    let accepted_roots = heap::root_values(&[accepted, accepted_sock, accepted_addr]);
    assert!(value::as_socket(accepted_sock).is_some());
    assert_eq!(value::as_str(accepted_addr), Some(""));
    let accepted_local = method(accepted_sock, "getsockname", &[]);
    assert_eq!(value::as_str(accepted_local), Some(path_text.as_str()));
    let accepted_peer = method(accepted_sock, "getpeername", &[]);
    assert_eq!(value::as_str(accepted_peer), Some(""));

    let payload = value::bytes_new(b"unix-ping".to_vec());
    let payload_roots = heap::root_values(&[payload]);
    let sent = method(client, "sendall", &[payload]);
    assert!(!exc::pending());
    assert_eq!(sent, NONE);
    let received = method(accepted_sock, "recv", &[encode_int(9)]);
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(received), Some(b"unix-ping".as_slice()));

    let reply = value::bytes_new(b"pong".to_vec());
    let reply_roots = heap::root_values(&[reply]);
    let sent_reply = method(accepted_sock, "send", &[reply]);
    assert!(!exc::pending());
    assert_eq!(value::as_integer(sent_reply), Some(4));
    let reply_received = method(client, "recv", &[encode_int(4)]);
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(reply_received), Some(b"pong".as_slice()));

    let _ = method(client, "shutdown", &[encode_int(SHUT_WR)]);
    assert!(!exc::pending());
    let eof = method(accepted_sock, "recv", &[encode_int(4)]);
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(eof), Some(&b""[..]));

    for sock in [client, accepted_sock, server] {
        let _ = method(sock, "close", &[]);
        assert!(!exc::pending());
    }
    let _ = std::fs::remove_file(&path);
    heap::release_roots(reply_roots);
    heap::release_roots(payload_roots);
    heap::release_roots(accepted_roots);
    heap::release_roots(client_roots);
    heap::release_roots(server_roots);
    heap::release_roots(path_roots);
}

#[cfg(unix)]
#[test]
fn af_unix_validation_and_nonblocking_accept_and_connect() {
    exc::init();
    let _ = call(
        "socket",
        "socket",
        &[encode_int(AF_UNIX), encode_int(SOCK_DGRAM)],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("[Errno 95]"));
    exc::clear();

    let _ = call(
        "socket",
        "socket",
        &[encode_int(AF_UNIX), encode_int(SOCK_STREAM), encode_int(IPPROTO_TCP)],
    );
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("[Errno 93]"));
    exc::clear();

    let (path_text, path) = unix_temp_socket_path("nonblocking");
    let path_value = value::str_alloc(path_text.clone());
    let path_roots = heap::root_values(&[path_value]);
    let server = unix_stream_socket();
    let server_roots = heap::root_values(&[server]);
    let _ = method(server, "bind", &[path_value]);
    assert!(!exc::pending());
    let _ = method(server, "listen", &[encode_int(8)]);
    assert!(!exc::pending());
    let _ = method(server, "setblocking", &[value::FALSE]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_float(method(server, "gettimeout", &[])),
        Some(0.0)
    );
    assert!(!value::truthy(method(server, "getblocking", &[])));

    // No pending client: non-blocking accept must report BlockingIOError
    // semantics rather than blocking.
    let _ = method(server, "accept", &[]);
    assert!(
        exc::pending(),
        "non-blocking accept without a client must raise"
    );
    assert_eq!(exc::pending_tag(), crate::exc::BLOCKING_IO_ERROR as i64);
    exc::clear();

    let client = unix_stream_socket();
    let client_roots = heap::root_values(&[client]);
    let _ = method(client, "setblocking", &[value::FALSE]);
    assert!(!exc::pending());
    let _ = method(client, "connect", &[path_value]);
    assert!(
        !exc::pending(),
        "non-blocking connect failed: {}",
        value::to_string(exc::pending_value())
    );
    let so_error = method(
        client,
        "getsockopt",
        &[encode_int(SOL_SOCKET), encode_int(4)],
    );
    assert_eq!(value::as_integer(so_error), Some(0));
    let peer = method(client, "getpeername", &[]);
    assert_eq!(value::as_str(peer), Some(path_text.as_str()));

    let accepted = method(server, "accept", &[]);
    assert!(
        !exc::pending(),
        "accept after non-blocking connect failed: {}",
        value::to_string(exc::pending_value())
    );
    let pair = value::as_tuple(accepted).expect("accept tuple");
    let accepted_sock = pair[0];
    let accepted_roots = heap::root_values(&[accepted, accepted_sock]);
    let accepted_fd =
        value::as_integer(method(accepted_sock, "fileno", &[])).expect("accepted fileno");
    assert!(accepted_fd >= 0);
    assert_eq!(
        value::as_integer(method(accepted_sock, "getsockopt", &[
            encode_int(SOL_SOCKET),
            encode_int(4)
        ])),
        Some(0)
    );

    for sock in [client, accepted_sock, server] {
        let _ = method(sock, "close", &[]);
        assert!(!exc::pending());
    }
    let _ = std::fs::remove_file(&path);
    heap::release_roots(accepted_roots);
    heap::release_roots(client_roots);
    heap::release_roots(server_roots);
    heap::release_roots(path_roots);
}

#[cfg(unix)]
#[test]
fn af_unix_supports_abstract_namespace_and_bytes_paths() {
    exc::init();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let abstract_text = format!("\0hydro-unix-abstract-{}-{nanos}", std::process::id());
    let abstract_bytes = abstract_text.clone().into_bytes();
    let abstract_value = value::bytes_new(abstract_bytes.clone());
    let abstract_roots = heap::root_values(&[abstract_value]);
    let server = unix_stream_socket();
    let server_roots = heap::root_values(&[server]);
    let _ = method(server, "bind", &[abstract_value]);
    assert!(
        !exc::pending(),
        "abstract bind failed: {}",
        value::to_string(exc::pending_value())
    );
    let name = method(server, "getsockname", &[]);
    assert_eq!(value::as_bytes(name), Some(abstract_bytes.as_slice()));
    let _ = method(server, "listen", &[encode_int(4)]);
    assert!(!exc::pending());

    let client = unix_stream_socket();
    let client_roots = heap::root_values(&[client]);
    let _ = method(client, "connect", &[abstract_value]);
    assert!(
        !exc::pending(),
        "abstract connect failed: {}",
        value::to_string(exc::pending_value())
    );
    let peer = method(client, "getpeername", &[]);
    assert_eq!(value::as_bytes(peer), Some(abstract_bytes.as_slice()));
    let accepted = method(server, "accept", &[]);
    assert!(!exc::pending());
    let pair = value::as_tuple(accepted).expect("accept tuple");
    let accepted_sock = pair[0];
    let accepted_roots = heap::root_values(&[accepted, accepted_sock]);
    let payload = value::bytes_new(b"abstract".to_vec());
    let payload_roots = heap::root_values(&[payload]);
    let _ = method(client, "sendall", &[payload]);
    assert!(!exc::pending());
    let received = method(accepted_sock, "recv", &[encode_int(8)]);
    assert_eq!(value::as_bytes(received), Some(b"abstract".as_slice()));

    for sock in [client, accepted_sock, server] {
        let _ = method(sock, "close", &[]);
        assert!(!exc::pending());
    }

    // A bytes filesystem path binds the same way as a str path.
    let (bytes_path_text, bytes_path) = unix_temp_socket_path("bytes");
    let bytes_value = value::bytes_new(bytes_path_text.clone().into_bytes());
    let bytes_roots = heap::root_values(&[bytes_value]);
    let bytes_server = unix_stream_socket();
    let bytes_server_roots = heap::root_values(&[bytes_server]);
    let _ = method(bytes_server, "bind", &[bytes_value]);
    assert!(
        !exc::pending(),
        "bytes filesystem bind failed: {}",
        value::to_string(exc::pending_value())
    );
    let bytes_local = method(bytes_server, "getsockname", &[]);
    assert_eq!(value::as_str(bytes_local), Some(bytes_path_text.as_str()));
    let _ = method(bytes_server, "close", &[]);
    assert!(!exc::pending());
    let _ = std::fs::remove_file(&bytes_path);

    heap::release_roots(bytes_server_roots);
    heap::release_roots(bytes_roots);
    heap::release_roots(payload_roots);
    heap::release_roots(accepted_roots);
    heap::release_roots(client_roots);
    heap::release_roots(server_roots);
    heap::release_roots(abstract_roots);
}

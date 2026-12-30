#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn parses_request_line_headers_and_query() {
    let head = parse_head(
        b"GET /api/devices?x=1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close",
    )
    .expect("valid request");
    assert_eq!(head.method, b"GET");
    assert_eq!(head.path, b"/api/devices");
    assert_eq!(head.body_len, 0);
    assert!(!head.keep_alive);
}

#[test]
fn rejects_malformed_and_chunked_requests() {
    assert!(parse_head(b"GET / HTTP/1.1 extra").is_err());
    assert!(parse_head(b"GET / HTTP/1.1\r\nTransfer-Encoding: chunked").is_err());
    assert!(parse_head(b"GET / HTTP/1.1\r\nContent-Length: nope").is_err());
}

#[test]
fn header_end_and_token_matching() {
    assert_eq!(find_header_end(b"GET / HTTP/1.1\r\n\r\n"), Some(14));
    assert_eq!(find_header_end(b"GET / HTTP/1.1\r\n"), None);
    assert!(contains_token(b"keep-alive, Close", b"close"));
    assert!(!contains_token(b"keep-alive", b"close"));
}

#[test]
fn extracts_buffered_requests_and_waits_for_partial_body() {
    let mut buffer = b"POST /x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhel".to_vec();
    let pending_len = buffer.len();
    assert!(take_request(&mut buffer)
        .expect("a partial body is not an error")
        .is_none());
    // Nothing is consumed until the body is complete.
    assert_eq!(buffer.len(), pending_len);

    buffer.extend_from_slice(b"loGET /y HTTP/1.1\r\n\r\n");
    let first = take_request(&mut buffer)
        .expect("valid request")
        .expect("complete request");
    assert_eq!(first.method, b"POST");
    assert_eq!(first.path, b"/x");
    assert_eq!(first.body, b"hello");
    assert!(first.keep_alive);

    let second = take_request(&mut buffer)
        .expect("valid request")
        .expect("pipelined request");
    assert_eq!(second.method, b"GET");
    assert_eq!(second.path, b"/y");
    assert!(second.body.is_empty());
    assert!(buffer.is_empty());
    assert!(take_request(&mut buffer).expect("empty buffer").is_none());
}

#[test]
fn leaves_partial_head_buffered_and_rejects_overlong_heads() {
    let mut partial = b"GET / HTTP/1.1\r\nHost: x".to_vec();
    let partial_len = partial.len();
    assert!(take_request(&mut partial).expect("partial head").is_none());
    assert_eq!(partial.len(), partial_len);

    let mut oversized = vec![b'a'; MAX_HEADER_BYTES + 1];
    assert!(take_request(&mut oversized).is_err());

    // A complete head with a body still missing stays buffered too.
    let mut body = b"PUT /z HTTP/1.1\r\nContent-Length: 3\r\n\r\n".to_vec();
    let body_len = body.len();
    assert!(take_request(&mut body).expect("partial body").is_none());
    assert_eq!(body.len(), body_len);
}

#[test]
fn client_headers_unfold_and_skip_malformed_lines() {
    let lines: Vec<Vec<u8>> = vec![
        b"First: val\r\n".to_vec(),
        b": nval\r\n".to_vec(),
        b"obs-fold: text\r\n".to_vec(),
        b" folded with space\r\n".to_vec(),
        b"\tfolded with tab\r\n".to_vec(),
        b"Content-Length: 0\r\n".to_vec(),
        b"\r\n".to_vec(),
    ];
    let pairs = parse_header_lines(&lines);
    assert_eq!(
        pairs,
        vec![
            ("First".to_string(), "val".to_string()),
            (
                "obs-fold".to_string(),
                "text\n folded with space\n\tfolded with tab".to_string()
            ),
            ("Content-Length".to_string(), "0".to_string()),
        ]
    );
}

#[test]
fn client_header_name_and_value_rules_match_cpython() {
    assert!(legal_header_name(b"ValidName"));
    assert!(legal_header_name(b"Key Space"));
    assert!(legal_header_name(b"KeySpace "));
    assert!(!legal_header_name(b"Invalid:Name"));
    assert!(!legal_header_name(b":InvalidName"));
    assert!(!legal_header_name(b" InvalidName"));
    assert!(!legal_header_name(b"Invalid\r\nName"));
    assert!(!legal_header_name(b""));

    assert!(legal_header_value(b"is\r\n allowed"));
    assert!(legal_header_value(b"is\r\n\tallowed"));
    assert!(!legal_header_value(b"Invalid\r\nValue"));
    assert!(!legal_header_value(b"InvalidValue\r\n"));
    assert!(!legal_header_value(b"next\nline"));
}

#[test]
fn client_host_port_parsing_matches_cpython() {
    exc::init();
    let cases: &[(&str, Option<&str>, i64)] = &[
        ("www.python.org", Some("www.python.org"), 80),
        ("www.python.org:80", Some("www.python.org"), 80),
        ("www.python.org:", Some("www.python.org"), 80),
        ("[fe80::207:e9ff:fe9b]", Some("fe80::207:e9ff:fe9b"), 80),
        ("[fe80::207:e9ff:fe9b]:", Some("fe80::207:e9ff:fe9b"), 80),
        (
            "[fe80::207:e9ff:fe9b]:8000",
            Some("fe80::207:e9ff:fe9b"),
            8000,
        ),
    ];
    for (input, expected_host, expected_port) in cases {
        let host = client_text(input);
        let parsed = connection_host_port(host, NONE, 80);
        assert!(!exc::pending(), "{input}");
        let (name, port) = parsed.expect("parsed");
        assert_eq!(name.as_str(), expected_host.unwrap());
        assert_eq!(port, *expected_port);
    }
    for bad in ["www.python.org:abc", "user:password@www.python.org"] {
        let host = client_text(bad);
        assert!(connection_host_port(host, NONE, 80).is_none(), "{bad}");
        assert!(exc::pending(), "{bad}");
        exc::clear();
    }
}

#[test]
fn client_message_lookup_is_case_insensitive() {
    exc::init();
    let pairs = vec![
        ("Content-Length".to_string(), "0".to_string()),
        ("Set-Cookie".to_string(), "a=1".to_string()),
        ("Set-Cookie".to_string(), "b=2".to_string()),
    ];
    let message = message_from_pairs(&pairs);
    assert!(!exc::pending());
    assert_eq!(
        message_get_text(message, "content-length").as_deref(),
        Some("0")
    );
    assert_eq!(
        message_get_text(message, "CONTENT-LENGTH").as_deref(),
        Some("0")
    );
    let cookies = message_get_all_values(message, "set-cookie").expect("cookies");
    assert_eq!(cookies.len(), 2);
    assert_eq!(message_len(message), 3);
    assert!(message_get_text(message, "missing").is_none());
}

#[test]
fn client_classes_are_cached_and_wired() {
    exc::init();
    assert_eq!(constant("HTTPMessage"), message_class());
    assert_eq!(constant("HTTPResponse"), response_class());
    assert_eq!(constant("HTTPConnection"), connection_class());
    assert_eq!(constant("HTTPSConnection"), https_connection_class());
    assert_eq!(
        value::class_display_name(constant("HTTPConnection")),
        Some("HTTPConnection")
    );
    assert_eq!(
        value::class_display_name(constant("HTTPSConnection")),
        Some("HTTPSConnection")
    );
    assert_eq!(constant("HTTP_PORT"), client_integer(80));
    assert_eq!(constant("responses"), responses_dict());
    assert_eq!(constant("error"), http_exception_class());
    assert!(!exc::pending());
}

#[test]
fn http_status_members_str_repr_and_int_semantics() {
    exc::init();
    let class = get("http", "HTTPStatus");
    assert!(value::as_class(class).is_some());
    let ok = match value::class_lookup(class, "OK") {
        Some(value::ClassEntry::Attr(member)) => member,
        _ => panic!("HTTPStatus.OK missing"),
    };
    // Numeric semantics stay those of the wrapped int.
    assert_eq!(value::as_integer(ok), Some(200));
    // `str()`/`repr()` must not leak the tagged immediate (`200 << 3`).
    assert_eq!(value::to_string(ok), "200");
    assert_eq!(value::repr(ok), "<HTTPStatus.OK: 200>");
    // `format()` follows int formatting, with and without a presentation
    // type.
    let formatted = crate::core::builtins::format_builtin(ok, string(""), 0);
    assert_eq!(value::to_string(formatted), "200");
    let decimal = crate::core::builtins::format_builtin(ok, string("d"), 0);
    assert_eq!(value::to_string(decimal), "200");
    // Aliases display the canonical member name, like CPython's IntEnum.
    let alias = match value::class_lookup(class, "REQUEST_ENTITY_TOO_LARGE") {
        Some(value::ClassEntry::Attr(member)) => member,
        _ => panic!("HTTPStatus.REQUEST_ENTITY_TOO_LARGE missing"),
    };
    assert_eq!(value::as_integer(alias), Some(413));
    assert_eq!(value::to_string(alias), "413");
    assert_eq!(value::repr(alias), "<HTTPStatus.CONTENT_TOO_LARGE: 413>");
    assert!(!exc::pending());
}

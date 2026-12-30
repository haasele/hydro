#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn output(tagged: i64) -> &'static [u8] {
    value::as_bytes(tagged).expect("bytes result")
}

fn number(tagged: i64) -> i64 {
    value::as_integer(tagged).expect("integer result")
}

#[test]
fn error_class_is_a_cached_value_error_subclass() {
    exc::init();
    let class = error_class();
    assert_eq!(class, error_class(), "Error class must be cached");
    assert_eq!(class_value("binascii", "Error"), Some(class));
    assert_eq!(class_value("_binascii", "Error"), Some(class));
    assert_eq!(class_value("binascii", "hexlify"), None);
    let value_error = exc::exception_class(VALUE_ERROR);
    assert!(value::is_subclass_of(class, value_error));
    assert_eq!(
        value::as_class(class).map(|state| state.name.as_str()),
        Some("Error")
    );

    // Every conversion failure raises an instance of that class.
    call("unhexlify", &[bytes(b"abc")]);
    assert!(exc::pending());
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(class)
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn hexlify_matches_cpython() {
    exc::init();
    let data = bytes(b"tea");
    assert_eq!(output(call("hexlify", &[data])), b"746561");
    assert_eq!(output(call("b2a_hex", &[data])), b"746561");
    assert_eq!(output(call("hexlify", &[bytes(b"")])), b"");
    assert_eq!(output(call("hexlify", &[bytes(&[0x00, 0xff])])), b"00ff");
    assert!(!exc::pending());
}

#[test]
fn hexlify_grouping() {
    exc::init();
    let abcd = bytes(b"abcd");
    let dash = bytes(b"-");
    // Default group size is one.
    assert_eq!(output(call("hexlify", &[abcd, dash])), b"61-62-63-64");
    // Positive groups are anchored on the right.
    assert_eq!(output(call("hexlify", &[abcd, dash, int(3)])), b"61-626364");
    assert_eq!(
        output(call("hexlify", &[bytes(&[0, 0, 0, 0]), dash, int(3)])),
        b"00-000000"
    );
    // Negative groups are anchored on the left.
    assert_eq!(
        output(call("hexlify", &[abcd, dash, int(-3)])),
        b"616263-64"
    );
    // Zero disables grouping, and `None` never groups.
    assert_eq!(output(call("hexlify", &[abcd, dash, int(0)])), b"61626364");
    assert_eq!(output(call("hexlify", &[abcd, NONE])), b"61626364");
    assert_eq!(output(call("hexlify", &[abcd, NONE, int(2)])), b"61626364");
    assert!(!exc::pending());
}

#[test]
fn unhexlify_round_trips_and_rejects_bad_input() {
    exc::init();
    assert_eq!(output(call("unhexlify", &[bytes(b"746561")])), b"tea");
    assert_eq!(output(call("a2b_hex", &[bytes(b"746561")])), b"tea");
    assert_eq!(output(call("unhexlify", &[bytes(b"")])), b"");
    assert_eq!(
        output(call("unhexlify", &[bytes(b"0001020304ff")])),
        &[0u8, 1, 2, 3, 4, 0xff]
    );

    call("unhexlify", &[bytes(b"abc")]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("unhexlify", &[bytes(b"zz")]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn base64_line_encoding() {
    exc::init();
    assert_eq!(
        output(call("b2a_base64", &[bytes(b"hello")])),
        b"aGVsbG8=\n"
    );
    assert_eq!(
        output(call("b2a_base64", &[bytes(b"hello"), value::FALSE])),
        b"aGVsbG8="
    );
    assert_eq!(output(call("b2a_base64", &[bytes(b"")])), b"\n");
    assert_eq!(
        output(call("b2a_base64", &[bytes(b"ab"), value::FALSE])),
        b"YWI="
    );
    assert_eq!(
        output(call("b2a_base64", &[bytes(b"abc"), value::FALSE])),
        b"YWJj"
    );
    assert!(!exc::pending());
}

#[test]
fn base64_decoding_is_lenient_unless_strict() {
    exc::init();
    assert_eq!(
        output(call("a2b_base64", &[bytes(b"aGVsbG8=\n")])),
        b"hello"
    );
    assert_eq!(output(call("a2b_base64", &[bytes(b"Y Q = = ")])), b"a");
    assert_eq!(output(call("a2b_base64", &[bytes(b"!!!!")])), b"");
    assert_eq!(output(call("a2b_base64", &[bytes(b"")])), b"");

    call("a2b_base64", &[bytes(b"YQ")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("a2b_base64", &[bytes(b"Y Q = = "), value::TRUE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("a2b_base64", &[bytes(b"YQ==AAAA"), value::TRUE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn uuencode_known_vectors_and_backtick() {
    exc::init();
    assert_eq!(output(call("b2a_uu", &[bytes(b"")])), b" \n");
    assert_eq!(
        output(call_kw(
            "b2a_uu",
            &[bytes(b"")],
            &[("backtick".to_string(), value::TRUE)]
        )),
        b"`\n"
    );
    assert_eq!(output(call("b2a_uu", &[bytes(b"Cat")])), b"#0V%T\n");
    assert_eq!(
        output(call("b2a_uu", &[bytes(b"hello world")])),
        b"+:&5L;&\\@=V]R;&0 \n"
    );
    // `backtick=True` writes zero six-bit groups as '`' padding.
    assert_eq!(
        output(call_kw(
            "b2a_uu",
            &[bytes(b"hello world")],
            &[("backtick".to_string(), value::TRUE)]
        )),
        b"+:&5L;&\\@=V]R;&0`\n"
    );
    // The keyword spelling and the lowered positional slot reach the same
    // encoder (the compiler turns named parameters into slots).
    assert_eq!(
        output(call("b2a_uu", &[bytes(b"Cat"), value::TRUE])),
        b"#0V%T\n"
    );
    assert!(!exc::pending());
}

#[test]
fn uudecode_known_vectors_and_round_trip() {
    exc::init();
    assert_eq!(output(call("a2b_uu", &[bytes(b"#0V%T\n")])), b"Cat");
    assert_eq!(
        output(call("a2b_uu", &[bytes(b"+:&5L;&\\@=V]R;&0`\n")])),
        b"hello world"
    );
    // A space or backtick length byte is an empty line; '`' zero groups
    // decode like spaces.
    assert_eq!(output(call("a2b_uu", &[bytes(b"  \n")])), b"");
    assert_eq!(output(call("a2b_uu", &[bytes(b"`\n")])), b"");
    assert_eq!(output(call("a2b_uu", &[bytes(b"!")])), b"\x00");
    for payload in [
        &b""[..],
        &b"Cat"[..],
        &b"hello world"[..],
        &[0u8, 1, 2, 0xff][..],
    ] {
        let encoded = call("b2a_uu", &[bytes(payload)]);
        assert_eq!(output(call("a2b_uu", &[encoded])), payload);
    }
    assert!(!exc::pending());
}

#[test]
fn uu_errors_match_cpython() {
    exc::init();
    call("b2a_uu", &[bytes(&[b'x'; 46])]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "At most 45 bytes at once"
    );
    exc::clear();

    call("a2b_uu", &[bytes(b"")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "Missing length byte"
    );
    exc::clear();

    call("a2b_uu", &[bytes(b"#0V%T X")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(value::to_string(exc::pending_value()), "Trailing garbage");
    exc::clear();

    call("a2b_uu", &[bytes(b"#0V%T\x01")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn checksums_match_cpython() {
    exc::init();
    assert_eq!(number(call("crc32", &[bytes(b"")])), 0);
    assert_eq!(number(call("crc32", &[bytes(b"abc")])), 891_568_578);
    assert_eq!(number(call("crc32", &[bytes(b"tea")])), 2_391_201_714);
    assert_eq!(
        number(call("crc32", &[bytes(b"abc"), int(123)])),
        1_837_155_955
    );
    assert_eq!(
        number(call("crc32", &[bytes(b"abc"), int(-1)])),
        899_311_407
    );

    assert_eq!(number(call("adler32", &[bytes(b"")])), 1);
    assert_eq!(number(call("adler32", &[bytes(b"abc")])), 38_600_999);
    assert_eq!(number(call("adler32", &[bytes(b"tea")])), 42_598_715);
    assert_eq!(
        number(call("adler32", &[bytes(b"abc"), int(123)])),
        62_587_297
    );
    assert!(!exc::pending());
}

#[test]
fn unknown_function_is_an_attribute_error() {
    exc::init();
    // `a2b_uu`/`b2a_uu` are implemented now, so pick a name the module
    // never declares: the spec lookup reports AttributeError before any
    // arity check.
    call("definitely_missing", &[]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn output(tagged: i64) -> &'static [u8] {
    value::as_bytes(tagged).expect("bytes result")
}

fn fails(_tagged: i64) -> bool {
    let pending = exc::pending();
    if pending {
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
    }
    pending
}

#[test]
fn base64_round_trips() {
    exc::init();
    assert_eq!(output(call("b64encode", &[bytes(b"hello")])), b"aGVsbG8=");
    assert_eq!(output(call("b64decode", &[bytes(b"aGVsbG8=")])), b"hello");
    assert_eq!(output(call("b64encode", &[bytes(b"")])), b"");
    assert_eq!(output(call("b64decode", &[bytes(b"")])), b"");
    assert_eq!(
        output(call("standard_b64encode", &[bytes(b"tea!")])),
        b"dGVhIQ=="
    );
    assert_eq!(
        output(call("standard_b64decode", &[bytes(b"dGVhIQ==")])),
        b"tea!"
    );
    assert_eq!(
        output(call("encodestring", &[bytes(b"hello")])),
        b"aGVsbG8="
    );
    assert_eq!(
        output(call("decodestring", &[bytes(b"aGVsbG8=")])),
        b"hello"
    );
    // Decoders accept ASCII strings, like `_bytes_from_decode_data`.
    let text = value::str_alloc("aGVsbG8=".to_string());
    assert_eq!(output(call("b64decode", &[text])), b"hello");
    assert!(!exc::pending());
}

#[test]
fn alternative_alphabets() {
    exc::init();
    assert_eq!(
        output(call("b64encode", &[bytes(b"\xfb\xff"), bytes(b"-_")])),
        b"-_8="
    );
    assert_eq!(
        output(call("b64decode", &[bytes(b"-_8="), bytes(b"-_")])),
        b"\xfb\xff"
    );
    // Without `altchars`, `-`/`_` are not part of the standard alphabet.
    assert!(fails(call("b64decode", &[bytes(b"-_8=")])));
    // `+` and `/` remain valid alongside the alternatives.
    assert_eq!(
        output(call("b64decode", &[bytes(b"+/8="), bytes(b"-_")])),
        b"\xfb\xff"
    );
    // `altchars` may be an ASCII string when decoding.
    let altchars = value::str_alloc("-_".to_string());
    assert_eq!(
        output(call("b64decode", &[bytes(b"-_8="), altchars])),
        b"\xfb\xff"
    );
    assert_eq!(
        output(call("urlsafe_b64encode", &[bytes(b"\xfb\xff")])),
        b"-_8="
    );
    assert_eq!(
        output(call("urlsafe_b64decode", &[bytes(b"-_8=")])),
        b"\xfb\xff"
    );
    assert!(!exc::pending());
}

#[test]
fn decode_validation_and_padding() {
    exc::init();
    assert_eq!(output(call("b64decode", &[bytes(b"aG Vs bG8=")])), b"hello");
    assert!(fails(call(
        "b64decode",
        &[bytes(b"aG Vs bG8="), NONE, value::TRUE]
    )));
    assert!(fails(call("b64decode", &[bytes(b"YQ")])));
    assert!(fails(call("b64decode", &[bytes(b"YQ==AAAA")])));
    assert!(fails(call(
        "b64decode",
        &[bytes(b"YQ==="), NONE, value::TRUE]
    )));
    // Non-alphabet characters are discarded unless `validate` is set.
    assert_eq!(output(call("b64decode", &[bytes(b"YW]3=")])), b"am");
    assert!(fails(call(
        "b64decode",
        &[bytes(b"YW]3="), NONE, value::TRUE]
    )));
    assert!(!exc::pending());
}

#[test]
fn multi_line_helpers() {
    exc::init();
    let encoded = call("encodebytes", &[bytes(&[b'a'; 60])]);
    // 57 bytes per line -> 76 characters, then the 3-byte remainder.
    let mut expected = b"YWFh".repeat(19);
    expected.push(b'\n');
    expected.extend_from_slice(b"YWFh\n");
    assert_eq!(output(encoded), expected.as_slice());
    assert_eq!(output(call("decodebytes", &[encoded])), &[b'a'; 60]);
    assert_eq!(output(call("encodebytes", &[bytes(b"")])), b"");
    assert_eq!(
        output(call("decodebytes", &[bytes(b"aGVsbG8Kd29ybGQK\n")])),
        b"hello\nworld\n"
    );
    // `encodebytes` rejects text input.
    let text = value::str_alloc("abc".to_string());
    call("encodebytes", &[text]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn base16_codec() {
    exc::init();
    assert_eq!(output(call("b16encode", &[bytes(b"tea")])), b"746561");
    assert_eq!(output(call("b16decode", &[bytes(b"746561")])), b"tea");
    assert_eq!(
        output(call("b16decode", &[bytes(b"ABCDEF")])),
        &[0xabu8, 0xcd, 0xef]
    );
    assert_eq!(output(call("b16decode", &[bytes(b"")])), b"");
    assert!(fails(call("b16decode", &[bytes(b"abcdef")])));
    assert_eq!(
        output(call("b16decode", &[bytes(b"abcdef"), value::TRUE])),
        &[0xabu8, 0xcd, 0xef]
    );
    assert!(fails(call("b16decode", &[bytes(b"74656")])));
    assert!(!exc::pending());
}

#[test]
fn base32_codec() {
    exc::init();
    assert_eq!(output(call("b32encode", &[bytes(b"tea")])), b"ORSWC===");
    assert_eq!(output(call("b32decode", &[bytes(b"ORSWC===")])), b"tea");
    assert_eq!(output(call("b32encode", &[bytes(b"")])), b"");
    assert_eq!(output(call("b32decode", &[bytes(b"")])), b"");
    assert_eq!(output(call("b32encode", &[bytes(b"f")])), b"MY======");
    assert_eq!(output(call("b32encode", &[bytes(b"fo")])), b"MZXQ====");
    assert_eq!(output(call("b32encode", &[bytes(b"foo")])), b"MZXW6===");
    assert_eq!(
        output(call("b32encode", &[bytes(b"foobar")])),
        b"MZXW6YTBOI======"
    );
    assert_eq!(
        output(call("b32decode", &[bytes(b"MZXW6YTBOI======")])),
        b"foobar"
    );
    assert!(fails(call("b32decode", &[bytes(b"mzxw6===")])));
    assert_eq!(
        output(call("b32decode", &[bytes(b"mzxw6==="), value::TRUE])),
        b"foo"
    );
    assert_eq!(
        output(call("b32decode", &[bytes(b"01======"), NONE, bytes(b"L")])),
        b"r"
    );
    assert!(fails(call("b32decode", &[bytes(b"MZXW6")])));
    assert!(fails(call("b32decode", &[bytes(b"MZXW6==?")])));
    assert!(!exc::pending());
}

#[test]
fn base32hex_codec() {
    exc::init();
    assert_eq!(output(call("b32hexencode", &[bytes(b"")])), b"");
    assert_eq!(output(call("b32hexencode", &[bytes(b"\x00")])), b"00======");
    assert_eq!(
        output(call("b32hexencode", &[bytes(b"abcde")])),
        b"C5H66P35"
    );
    assert_eq!(
        output(call("b32hexencode", &[bytes(b"foobar")])),
        b"CPNMUOJ1E8======"
    );
    assert_eq!(
        output(call("b32hexdecode", &[bytes(b"CPNMUOJ1E8======")])),
        b"foobar"
    );
    // Lowercase requires `casefold`.
    assert!(fails(call("b32hexdecode", &[bytes(b"c5h66p35")])));
    assert_eq!(
        output(call("b32hexdecode", &[bytes(b"c5h66p35"), value::TRUE])),
        b"abcde"
    );
    assert!(fails(call("b32hexdecode", &[bytes(b"c5h66p3=")])));
    assert!(!exc::pending());
}

#[test]
fn base85_codec() {
    exc::init();
    assert_eq!(
        output(call("b85encode", &[bytes(b"www.python.org")])),
        b"cXxL#aCvlSZ*DGca%T"
    );
    assert_eq!(
        output(call("b85decode", &[bytes(b"cXxL#aCvlSZ*DGca%T")])),
        b"www.python.org"
    );
    assert_eq!(
        output(call("b85encode", &[bytes(b"x"), value::TRUE])),
        b"cmMzZ"
    );
    assert_eq!(output(call("b85decode", &[bytes(b"cmMzZ")])), b"x\0\0\0");
    assert_eq!(
        output(call("b85encode", &[bytes(b"zero compression\0\0\0\0")])),
        b"dS!BNAY*TBaB^jHb7^mG00000"
    );
    // Illegal characters and overflowing hunks are `ValueError`s.
    assert!(fails(call("b85decode", &[bytes(b"0000\"")])));
    assert!(fails(call("b85decode", &[bytes(b"|")])));
    assert!(!exc::pending());
}

#[test]
fn ascii85_codec() {
    exc::init();
    assert_eq!(
        output(call("a85encode", &[bytes(b"www.python.org")])),
        b"GB\\6`E-ZP=Df.1GEb>"
    );
    assert_eq!(
        output(call("a85decode", &[bytes(b"GB\\6`E-ZP=Df.1GEb>")])),
        b"www.python.org"
    );
    // Adobe framing and wrapping.
    assert_eq!(
        output(call(
            "a85encode",
            &[
                bytes(b"www.python.org"),
                NONE,
                value::FALSE,
                value::FALSE,
                value::TRUE
            ]
        )),
        b"<~GB\\6`E-ZP=Df.1GEb>~>"
    );
    assert_eq!(
        output(call(
            "a85decode",
            &[bytes(b"<~GB\\6`E-ZP=Df.1GEb>~>"), NONE, value::TRUE]
        )),
        b"www.python.org"
    );
    // Space folding and zero compression.
    assert_eq!(
        output(call("a85encode", &[bytes(b" "), NONE, NONE, NONE, NONE])),
        b"+9"
    );
    assert_eq!(
        output(call("a85decode", &[bytes(b"aaaaay"), value::TRUE])),
        b"\xc9\x80\x0b@    "
    );
    assert_eq!(output(call("a85decode", &[bytes(b"z")])), b"\0\0\0\0");
    assert!(fails(call("a85decode", &[bytes(b"abcx")])));
    assert!(fails(call("a85decode", &[bytes(b"s")])));
    assert!(!exc::pending());
}

#[test]
fn z85_codec() {
    exc::init();
    assert_eq!(
        output(call("z85encode", &[bytes(b"www.python.org")])),
        b"CxXl-AcVLsz/dgCA+t"
    );
    assert_eq!(
        output(call("z85decode", &[bytes(b"CxXl-AcVLsz/dgCA+t")])),
        b"www.python.org"
    );
    assert_eq!(output(call("z85encode", &[bytes(b"\xff")])), b"@@");
    assert_eq!(
        output(call("z85decode", &[bytes(b"%nSc0")])),
        b"\xff\xff\xff\xff"
    );
    // ZeroMQ-only characters are not part of the alphabet.
    assert!(fails(call("z85decode", &[bytes(b"0000;")])));
    assert!(!exc::pending());
}

#[test]
fn constants_match_cpython() {
    exc::init();
    assert_eq!(
        output(constant("_b32alphabet")),
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
    );
    assert_eq!(
        output(constant("_b32hexalphabet")),
        b"0123456789ABCDEFGHIJKLMNOPQRSTUV"
    );
    assert_eq!(output(constant("_A85START")), b"<~");
    assert_eq!(output(constant("_A85END")), b"~>");
    assert_eq!(
        value::as_integer(constant("MAXLINESIZE")),
        Some(MAXLINESIZE as i64)
    );
    assert_eq!(
        value::as_integer(constant("MAXBINSIZE")),
        Some(MAXBINSIZE as i64)
    );
    assert!(!exc::pending());
}

#[test]
fn binary_payloads_round_trip() {
    exc::init();
    let payload: Vec<u8> = (0..=255).collect();
    let encoded = call("b64encode", &[bytes(&payload)]);
    assert_eq!(output(call("b64decode", &[encoded])), payload.as_slice());
    let encoded = call("b32encode", &[bytes(&payload)]);
    assert_eq!(output(call("b32decode", &[encoded])), payload.as_slice());
    let encoded = call("b32hexencode", &[bytes(&payload)]);
    assert_eq!(output(call("b32hexdecode", &[encoded])), payload.as_slice());
    let encoded = call("b16encode", &[bytes(&payload)]);
    assert_eq!(output(call("b16decode", &[encoded])), payload.as_slice());
    let encoded = call("b85encode", &[bytes(&payload)]);
    assert_eq!(output(call("b85decode", &[encoded])), payload.as_slice());
    let encoded = call("a85encode", &[bytes(&payload)]);
    assert_eq!(output(call("a85decode", &[encoded])), payload.as_slice());
    let encoded = call("z85encode", &[bytes(&payload)]);
    assert_eq!(output(call("z85decode", &[encoded])), payload.as_slice());
    assert!(!exc::pending());
}

#[test]
fn unknown_function_is_an_attribute_error() {
    exc::init();
    call("not_a_codec", &[]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

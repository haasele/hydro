#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;
// `super::call` is this module's own dispatcher; the registry test helper
// below it needs the explicit import to win over the `super::*` glob.
use crate::modules::helpers::test_support::call;

/// Resets the process-wide runtime state and returns the lock that
/// serialises this module's tests (the global store is shared by all
/// threads, so resets must not interleave).
fn init() -> std::sync::MutexGuard<'static, ()> {
    let guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    guard
}

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn str_of(v: i64) -> String {
    value::as_str(v).expect("str value").to_string()
}

fn bytes_of(v: i64) -> Vec<u8> {
    value::as_bytes(v).expect("bytes value").to_vec()
}

/// The Python code points of a string value.
///
/// Lone surrogates are stored in the private-use mirror block, so a
/// payload can never be compared, character by character, against a
/// literal containing `\udcXX`; `str_codes` inverts the representation.
fn codes_of(v: i64) -> Vec<u32> {
    let text = value::as_str(v).expect("str value");
    value::str_codes(text).collect()
}

/// A string value built from Python code points (surrogates included).
fn text_codes(codes: &[u32]) -> i64 {
    value::str_alloc(value::str_from_codes(codes.iter().copied()))
}

fn info_entry(name: &str, index: usize) -> i64 {
    let info = super::call("lookup", &[text(name)]);
    assert!(!exc::pending(), "lookup({name}) must not fail");
    assert_eq!(
        value::instance_class_value(info),
        Some(codecs_codecinfo_class()),
        "{name} entry is a CodecInfo"
    );
    let attribute = [
        "encode",
        "decode",
        "streamreader",
        "streamwriter",
        "incrementalencoder",
        "incrementaldecoder",
        "name",
        "_is_text_encoding",
    ][index];
    value::instance_attr(info, attribute).expect("CodecInfo member")
}

#[test]
fn ascii_round_trips_through_names_and_aliases() {
    let _guard = init();
    let encoded = super::call("encode", &[text("abc"), text("ascii")]);
    assert_eq!(bytes_of(encoded), b"abc");
    let decoded = super::call("decode", &[bytes(b"abc"), text("ascii")]);
    assert_eq!(str_of(decoded), "abc");
    for alias in ["ascii", "us-ascii", "US_ASCII", "646"] {
        let encoded = super::call("encode", &[text("hi"), text(alias)]);
        assert!(!exc::pending(), "{alias}");
        assert_eq!(bytes_of(encoded), b"hi");
        let decoded = super::call("decode", &[bytes(b"hi"), text(alias)]);
        assert_eq!(str_of(decoded), "hi", "{alias}");
    }
}

#[test]
fn latin_1_decodes_every_byte_and_answers_aliases() {
    let _guard = init();
    for alias in [
        "latin-1",
        "latin1",
        "latin_1",
        "iso-8859-1",
        "ISO_8859_1",
        "l1",
    ] {
        let decoded = super::call("decode", &[bytes(&[0xff, 0x80, 0x00]), text(alias)]);
        assert!(!exc::pending(), "{alias}");
        assert_eq!(str_of(decoded), "\u{ff}\u{80}\u{0}", "{alias}");
    }
    let decoded = super::call("decode", &[bytes(&[0xe9]), text("latin-1")]);
    assert_eq!(str_of(decoded), "é");
    let encoded = super::call("encode", &[text("é"), text("latin-1")]);
    assert_eq!(bytes_of(encoded), vec![0xe9]);
    // The error-handler name is validated even though Latin-1 decoding
    // cannot fail.
    super::call("decode", &[bytes(&[0xff]), text("latin-1"), text("bogus")]);
    assert_eq!(exc::pending_tag(), i64::from(LOOKUP_ERROR));
}

#[test]
fn ascii_decode_strict_ignore_and_replace() {
    let _guard = init();
    super::call("decode", &[bytes(b"a\xffb"), text("ascii")]);
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_DECODE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "'ascii' codec can't decode byte 0xff in position 1: ordinal not in range(128)"
    );
    exc::clear();
    let decoded = super::call("decode", &[bytes(b"a\xffb"), text("ascii"), text("ignore")]);
    assert_eq!(str_of(decoded), "ab");
    let decoded = super::call(
        "decode",
        &[bytes(b"a\xffb"), text("ascii"), text("replace")],
    );
    assert_eq!(str_of(decoded), "a\u{fffd}b");
}

#[test]
fn unrepresentable_characters_raise_and_honour_error_modes() {
    let _guard = init();
    super::call("encode", &[text("aé"), text("ascii")]);
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_ENCODE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "'ascii' codec can't encode character '\\xe9' in position 1: \
         ordinal not in range(128)"
    );
    exc::clear();
    assert_eq!(
        bytes_of(super::call(
            "encode",
            &[text("aéé"), text("ascii"), text("ignore")]
        )),
        b"a"
    );
    assert_eq!(
        bytes_of(super::call(
            "encode",
            &[text("aéé"), text("ascii"), text("replace")]
        )),
        b"a??"
    );

    super::call("encode", &[text("€"), text("latin-1")]);
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_ENCODE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "'latin-1' codec can't encode character '\\u20ac' in position 0: \
         ordinal not in range(256)"
    );
    exc::clear();
    assert_eq!(
        bytes_of(super::call(
            "encode",
            &[text("€"), text("latin-1"), text("replace")]
        )),
        b"?"
    );
    assert_eq!(
        bytes_of(super::call(
            "encode",
            &[text("€"), text("latin-1"), text("ignore")]
        )),
        b""
    );
}

#[test]
fn stateless_entries_report_input_lengths() {
    let _guard = init();
    let encoded = super::call("ascii_encode", &[text("aé"), text("replace")]);
    let items = value::as_tuple(encoded).expect("tuple");
    assert_eq!(bytes_of(items[0]), b"a?");
    assert_eq!(value::as_integer(items[1]), Some(2));

    let decoded = super::call("latin_1_decode", &[bytes(&[0xff])]);
    let items = value::as_tuple(decoded).expect("tuple");
    assert_eq!(str_of(items[0]), "ÿ");
    assert_eq!(value::as_integer(items[1]), Some(1));

    // `None` means "strict" for the stateless decoders.
    let decoded = super::call("ascii_decode", &[bytes(b"ok"), NONE]);
    let items = value::as_tuple(decoded).expect("tuple");
    assert_eq!(str_of(items[0]), "ok");
    assert_eq!(value::as_integer(items[1]), Some(2));
}

#[test]
fn lookup_names_built_in_codecs_and_rejects_unknown_names() {
    let _guard = init();
    for (alias, encode_name, decode_name) in [
        ("utf-8", "utf_8_encode", "utf_8_decode"),
        ("ascii", "ascii_encode", "ascii_decode"),
        ("latin_1", "latin_1_encode", "latin_1_decode"),
        ("iso-8859-1", "latin_1_encode", "latin_1_decode"),
        ("utf-16be", "utf_16_be_encode", "utf_16_be_decode"),
        ("utf-32le", "utf_32_le_encode", "utf_32_le_decode"),
    ] {
        let encode = info_entry(alias, 0);
        assert_eq!(
            value::as_function(encode).map(|function| function.name.as_str()),
            Some(encode_name),
            "{alias}"
        );
        let decode = info_entry(alias, 1);
        assert_eq!(
            value::as_function(decode).map(|function| function.name.as_str()),
            Some(decode_name),
            "{alias}"
        );
        assert_eq!(info_entry(alias, 2), NONE, "{alias} incremental encoder");
        assert_eq!(info_entry(alias, 3), NONE, "{alias} incremental decoder");
    }
    // Charset codecs are served through the system `iconv`, so `cp1252` is
    // a real codec now; only a name no table knows is a LookupError.
    let encode = info_entry("cp1252", 0);
    assert_eq!(
        value::as_function(encode).map(|function| function.name.as_str()),
        Some("cp1252_encode"),
        "cp1252 charset entry"
    );
    super::call("lookup", &[text("no-such-codec")]);
    assert_eq!(exc::pending_tag(), i64::from(LOOKUP_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "unknown encoding: no-such-codec"
    );
}

#[test]
fn iso_8859_15_aliases_resolve_and_roundtrip_the_euro_sign() {
    let _guard = init();
    for alias in [
        "iso-8859-15",
        "iso8859_15",
        "iso_8859_15",
        "latin9",
        "l9",
        "ISO-8859-15",
        "ISO8859-15",
    ] {
        // Every CPython spelling must reach the native iconv-backed charset
        // codec, not a Python `encodings.*` charmap module.
        let encode = info_entry(alias, 0);
        assert_eq!(
            value::as_function(encode).map(|function| function.name.as_str()),
            Some("iso8859_15_encode"),
            "{alias} resolves to the native charset encoder"
        );
        let decode = info_entry(alias, 1);
        assert_eq!(
            value::as_function(decode).map(|function| function.name.as_str()),
            Some("iso8859_15_decode"),
            "{alias} resolves to the native charset decoder"
        );
        assert_eq!(str_of(info_entry(alias, 6)), "iso8859-15", "{alias}");

        // 0xA4 is the Euro sign in ISO-8859-15, and U+20AC encodes back to it.
        let decoded = super::call("decode", &[bytes(b"\xa4"), text(alias), text("strict")]);
        assert!(!exc::pending(), "{alias} decode must not fail");
        assert_eq!(str_of(decoded), "\u{20ac}", "{alias} decode");
        let encoded = super::call("encode", &[text("\u{20ac}"), text(alias), text("strict")]);
        assert!(!exc::pending(), "{alias} encode must not fail");
        assert_eq!(bytes_of(encoded), vec![0xa4], "{alias} encode");
    }
}

#[test]
fn iso_8859_15_covers_the_latin9_letter_differences() {
    let _guard = init();
    // The bytes where ISO-8859-15 replaces a Latin-1 symbol with a letter.
    let bytes_in: &[u8] = &[0xa4, 0xa6, 0xa8, 0xb4, 0xb8, 0xbc, 0xbd, 0xbe];
    let expected = "\u{20ac}\u{0160}\u{0161}\u{017d}\u{017e}\u{0152}\u{0153}\u{0178}";
    let decoded = super::call(
        "decode",
        &[bytes(bytes_in), text("iso-8859-15"), text("strict")],
    );
    assert!(!exc::pending());
    assert_eq!(str_of(decoded), expected);
    let encoded = super::call(
        "encode",
        &[text(expected), text("iso-8859-15"), text("strict")],
    );
    assert!(!exc::pending());
    assert_eq!(bytes_of(encoded), bytes_in.to_vec());

    // Latin-1 reads 0xA4 as the currency sign, so the two codecs differ.
    let latin = super::call("decode", &[bytes(b"\xa4"), text("latin-1"), text("strict")]);
    assert_eq!(str_of(latin), "\u{a4}");
    // ISO-8859-15 has no currency sign, so strict encoding rejects it.
    super::call(
        "encode",
        &[text("\u{a4}"), text("iso-8859-15"), text("strict")],
    );
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_ENCODE_ERROR));
    exc::clear();
}

#[test]
fn charset_aliases_reach_the_direct_decoder_and_encoder() {
    let _guard = init();
    // `Path.read_text`/`write_text` call these helpers directly (not through
    // `lookup`), so the alias table has to resolve there as well.
    assert_eq!(
        decode_with(b"\xa4", "latin9", None).expect("latin9 decodes"),
        "\u{20ac}"
    );
    assert_eq!(
        decode_with(b"\xa4", "l9", None).expect("l9 decodes"),
        "\u{20ac}"
    );
    assert_eq!(
        encode_with("\u{20ac}", "iso_8859_15", None).expect("iso_8859_15 encodes"),
        vec![0xa4]
    );
    // A non-ISO alias from the same table resolves through the same path.
    assert_eq!(
        decode_with(b"\x80", "windows-1252", None).expect("cp1252 decodes"),
        "\u{20ac}"
    );
}

#[test]
fn registered_handlers_apply_to_encode_and_decode() {
    let _guard = init();
    let handler = super::call("lookup_error", &[text("ignore")]);
    assert!(!exc::pending());
    assert_eq!(super::call("register_error", &[text("mine"), handler]), NONE);
    assert_eq!(
        str_of(super::call(
            "decode",
            &[bytes(b"a\xffb"), text("ascii"), text("mine")]
        )),
        "ab"
    );
    assert_eq!(
        bytes_of(super::call("encode", &[text("aé"), text("ascii"), text("mine")])),
        b"a"
    );
}

#[test]
fn surrogateescape_decodes_undecodable_bytes_without_raising() {
    let _guard = init();
    let decoded = super::call(
        "decode",
        &[bytes(b"f\x80o\xff"), text("utf-8"), text("surrogateescape")],
    );
    assert!(!exc::pending());
    // PEP 383: undecodable byte `b` becomes code point `0xDC00 + b`.
    assert_eq!(codes_of(decoded), vec![0x66, 0xDC80, 0x6F, 0xDCFF]);
    assert_eq!(codes_of(decoded).last().copied(), Some(0xDCFF));

    // Every byte in 0x80..=0xff becomes one stand-in (one per byte).
    let invalid: Vec<u8> = (0x80..=0xff).collect();
    let decoded = super::call(
        "decode",
        &[bytes(&invalid), text("utf-8"), text("surrogateescape")],
    );
    let codes = codes_of(decoded);
    assert_eq!(codes.len(), invalid.len());
    assert_eq!(
        codes,
        invalid
            .iter()
            .map(|byte| 0xDC00 + u32::from(*byte))
            .collect::<Vec<_>>()
    );

    // A surrogate encoded as UTF-8 is escaped byte by byte.
    let decoded = super::call(
        "decode",
        &[
            bytes(b"\xed\xb0\x80"),
            text("utf-8"),
            text("surrogateescape"),
        ],
    );
    assert_eq!(codes_of(decoded), vec![0xDCED, 0xDCB0, 0xDC80]);

    // ASCII takes the same per-byte path.
    let decoded = super::call(
        "decode",
        &[bytes(b"a\xffb"), text("ascii"), text("surrogateescape")],
    );
    assert_eq!(codes_of(decoded), vec![0x61, 0xDCFF, 0x62]);
}

#[test]
fn surrogateescape_encodes_the_stand_in_back_to_its_byte() {
    let _guard = init();
    let input: &[u8] = b"a\xffb";
    for codec in ["utf-8", "ascii"] {
        let decoded = super::call(
            "decode",
            &[bytes(input), text(codec), text("surrogateescape")],
        );
        assert!(!exc::pending(), "{codec}");
        assert_eq!(codes_of(decoded), vec![0x61, 0xDCFF, 0x62], "{codec}");
        let encoded = super::call("encode", &[decoded, text(codec), text("surrogateescape")]);
        assert!(!exc::pending(), "{codec}");
        assert_eq!(bytes_of(encoded), input, "{codec}");
    }

    // Latin-1 decodes every byte, so the handler only applies when
    // encoding: the stand-in still stands for 0xff.
    let decoded = super::call(
        "decode",
        &[bytes(input), text("latin-1"), text("surrogateescape")],
    );
    assert_eq!(str_of(decoded), "aÿb");
    let encoded = super::call(
        "encode",
        &[
            text_codes(&[0x61, 0xDCFF, 0x62]),
            text("latin-1"),
            text("surrogateescape"),
        ],
    );
    assert_eq!(bytes_of(encoded), input);

    // The exact acceptance case: one 0xff byte round-trips.
    let decoded = super::call(
        "decode",
        &[bytes(&[0xff]), text("utf-8"), text("surrogateescape")],
    );
    assert_eq!(codes_of(decoded), vec![0xDCFF]);
    let encoded = super::call("encode", &[decoded, text("utf-8"), text("surrogateescape")]);
    assert_eq!(bytes_of(encoded), vec![0xff]);

    // A truncated multi-byte sequence is escaped byte by byte too.
    let decoded = super::call(
        "decode",
        &[
            bytes(b"\xf0\x90\x80"),
            text("utf-8"),
            text("surrogateescape"),
        ],
    );
    assert_eq!(codes_of(decoded), vec![0xDCF0, 0xDC90, 0xDC80]);
}

#[test]
fn surrogateescape_leaves_valid_multibyte_text_alone() {
    let _guard = init();
    let decoded = super::call(
        "decode",
        &[
            bytes("é€".as_bytes()),
            text("utf-8"),
            text("surrogateescape"),
        ],
    );
    assert_eq!(str_of(decoded), "é€");
    let encoded = super::call("encode", &[decoded, text("utf-8"), text("surrogateescape")]);
    assert_eq!(bytes_of(encoded), "é€".as_bytes());
}

#[test]
fn surrogateescape_rejects_other_unrepresentable_characters() {
    let _guard = init();
    super::call(
        "encode",
        &[text("€"), text("ascii"), text("surrogateescape")],
    );
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_ENCODE_ERROR));
    exc::clear();
    super::call(
        "encode",
        &[text("€"), text("latin-1"), text("surrogateescape")],
    );
    assert_eq!(exc::pending_tag(), i64::from(UNICODE_ENCODE_ERROR));
    exc::clear();
}

#[test]
fn lookup_error_exposes_the_surrogateescape_handler() {
    let _guard = init();
    let handler = super::call("lookup_error", &[text("surrogateescape")]);
    assert!(!exc::pending());
    assert!(value::truthy(core_builtins::callable(handler)));

    let decoded = super::call(
        "decode",
        &[bytes(b"a\xffb"), text("utf-8"), text("surrogateescape")],
    );
    assert_eq!(codes_of(decoded), vec![0x61, 0xDCFF, 0x62]);
    let decoded = super::call(
        "decode",
        &[bytes(b"\xff"), text("ascii"), text("surrogateescape")],
    );
    assert_eq!(codes_of(decoded), vec![0xDCFF]);
    let encoded = super::call("encode", &[decoded, text("ascii"), text("surrogateescape")]);
    assert_eq!(bytes_of(encoded), b"\xff");
}

#[test]
fn filesystem_helpers_use_utf8_with_surrogateescape() {
    let _guard = init();
    assert_eq!(fsdecode(b"plain"), "plain");
    assert_eq!(fsencode("plain"), b"plain");
    // The undecodable byte becomes its PEP 383 stand-in code point.
    let undecodable = fsdecode(b"name-\xff");
    assert_eq!(
        value::str_codes(&undecodable).collect::<Vec<_>>(),
        vec![0x6E, 0x61, 0x6D, 0x65, 0x2D, 0xDCFF]
    );
    assert_eq!(fsencode(&undecodable), b"name-\xff");
    assert_eq!(
        fsencode(&value::str_from_codes([
            0x6E, 0x61, 0x6D, 0x65, 0x2D, 0xDCFF
        ])),
        b"name-\xff"
    );
}

#[test]
fn codecs_lookup_and_byte_order_marks_are_real() {
    exc::init();
    let info = call("codecs", "lookup", &[string("ascii")]);
    assert!(!exc::pending());
    assert!(value::as_instance(info).is_some(), "CodecInfo instance");
    assert!(value::instance_attr(info, "encode").is_some());
    assert!(value::instance_attr(info, "decode").is_some());

    assert_eq!(
        value::as_bytes(get("codecs", "BOM_UTF8")).unwrap(),
        &[0xEF, 0xBB, 0xBF]
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_UTF16_LE")).unwrap(),
        &[0xFF, 0xFE]
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_UTF16_BE")).unwrap(),
        &[0xFE, 0xFF]
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_UTF32_LE")).unwrap(),
        &[0xFF, 0xFE, 0x00, 0x00]
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_UTF32_BE")).unwrap(),
        &[0x00, 0x00, 0xFE, 0xFF]
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_LE")).unwrap(),
        value::as_bytes(get("codecs", "BOM_UTF16_LE")).unwrap()
    );
    assert_eq!(
        value::as_bytes(get("codecs", "BOM_BE")).unwrap(),
        value::as_bytes(get("codecs", "BOM_UTF16_BE")).unwrap()
    );
}

#[test]
fn codecs_codecinfo_is_a_real_class_entry() {
    exc::init();
    let class = get("codecs", "CodecInfo");
    assert!(value::as_class(class).is_some());
    assert_eq!(get("_codecs", "CodecInfo"), class);

    // `CodecInfo(*entry)` builds a class instance with every field.
    let encode = get("codecs", "utf_8_encode");
    let decode = get("codecs", "utf_8_decode");
    let entry = call_value(class, &[encode, decode]);
    assert!(value::as_instance(entry).is_some());
    assert_eq!(value::instance_class_value(entry), Some(class));
    assert_eq!(value::instance_attr(entry, "encode"), Some(encode));
    assert_eq!(value::instance_attr(entry, "decode"), Some(decode));
    assert_eq!(value::instance_attr(entry, "streamreader"), Some(NONE));
    assert_eq!(value::instance_attr(entry, "name"), Some(NONE));

    // Keyword construction fills the named slots in CPython order.
    let named = codecs_codecinfo_new(
        &[encode, decode],
        &[("name".to_string(), string("utf-8"))],
    );
    assert_eq!(
        value::as_str(value::instance_attr(named, "name").unwrap_or(NONE)),
        Some("utf-8")
    );

    // The built-in registry answers with a CodecInfo instance.
    let looked_up = call("codecs", "lookup", &[string("utf-8")]);
    assert!(value::as_instance(looked_up).is_some());
    assert_eq!(
        value::instance_attr(looked_up, "name").and_then(value::as_str),
        Some("utf-8")
    );

    // `CodecInfo` is a named tuple in CPython: positional and negative
    // indices return the declared fields, so `lookup(name)[3]` is the stream
    // writer (`urllib3.filepost` depends on it).
    let encode = value::instance_attr(looked_up, "encode").expect("encode");
    assert_eq!(
        crate::core::container::subscript(looked_up, int(0)),
        encode
    );
    let writer = value::instance_attr(looked_up, "streamwriter").expect("streamwriter");
    assert_eq!(
        crate::core::container::subscript(looked_up, int(3)),
        writer
    );
    let name = value::instance_attr(looked_up, "name").expect("name");
    assert_eq!(crate::core::container::subscript(looked_up, int(-1)), name);
}

#[test]
fn codecs_unregister_error_matches_cpython_314() {
    let handler = call("_codecs", "lookup_error", &[string("ignore")]);
    assert_eq!(
        call(
            "_codecs",
            "register_error",
            &[string("test.gap_handler"), handler]
        ),
        NONE
    );
    assert_eq!(
        call("_codecs", "lookup_error", &[string("test.gap_handler")]),
        handler
    );
    assert_eq!(
        call(
            "_codecs",
            "_unregister_error",
            &[string("test.gap_handler")]
        ),
        value::TRUE
    );
    assert_eq!(
        call("_codecs", "lookup_error", &[string("test.gap_handler")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), exc::LOOKUP_ERROR as i64);
    exc::clear();

    // Unknown custom names report `False`, built-ins and non-str raise.
    assert_eq!(
        call(
            "_codecs",
            "_unregister_error",
            &[string("test.unknown_handler")]
        ),
        value::FALSE
    );
    assert_eq!(
        call("_codecs", "_unregister_error", &[string("strict")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(
        message(),
        "cannot un-register built-in error handler 'strict'"
    );
    exc::clear();
    assert_eq!(call("_codecs", "_unregister_error", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

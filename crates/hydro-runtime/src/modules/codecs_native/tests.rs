#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(value: &str) -> i64 {
    value::str_alloc(value.to_string())
}

fn bytes(value: &[u8]) -> i64 {
    value::bytes_new(value.to_vec())
}

fn codec(module: &str, name: &str) -> i64 {
    call(module, "getcodec", &[text(name)])
}

fn encode(codec: i64, input: &str, errors: &str) -> i64 {
    call(
        MBC,
        "MultibyteCodec.encode",
        &[codec, text(input), text(errors)],
    )
}

fn decode(codec: i64, input: &[u8], errors: &str) -> i64 {
    call(
        MBC,
        "MultibyteCodec.decode",
        &[codec, bytes(input), text(errors)],
    )
}

fn tuple_of(value: i64) -> Vec<i64> {
    value::as_tuple(value).expect("tuple").to_vec()
}

fn encoded(value: i64) -> Vec<u8> {
    let items = tuple_of(value);
    value::as_bytes(items[0]).expect("bytes").to_vec()
}

fn decoded(value: i64) -> String {
    let items = tuple_of(value);
    value::as_str(items[0]).expect("str").to_string()
}

fn error_tag() -> u32 {
    exc::pending_tag() as u32
}

fn clear_error() {
    exc::clear();
}

fn incremental(class: i64, name: &str) -> i64 {
    let instance = value::instance_new(class);
    let hidden = value::str_alloc(name.to_string());
    let strict = value::str_alloc("strict".to_string());
    let roots = heap::root_values(&[instance, hidden, strict]);
    value::instance_setattr(instance, NAME_ATTR.to_string(), hidden);
    value::instance_setattr(instance, ERRORS_ATTR.to_string(), strict);
    heap::release_roots(roots);
    instance
}

#[test]
fn common_codecs_round_trip_known_vectors() {
    exc::init();
    for (module, name, encoded_bytes) in [
        ("_codecs_cn", "gb2312", &b"\xd6\xd0\xce\xc4"[..]),
        ("_codecs_cn", "gbk", &b"\xd6\xd0\xce\xc4"[..]),
        ("_codecs_cn", "gb18030", &b"\xd6\xd0\xce\xc4"[..]),
        ("_codecs_tw", "big5", &b"\xa4\xa4\xa4\xe5"[..]),
        ("_codecs_tw", "cp950", &b"\xa4\xa4\xa4\xe5"[..]),
        ("_codecs_hk", "big5hkscs", &b"\xa4\xa4\xa4\xe5"[..]),
        ("_codecs_jp", "shift_jis", &b"\x93\xfa\x96\x7b\x8c\xea"[..]),
        ("_codecs_jp", "euc_jp", &b"\xc6\xfc\xcb\xdc\xb8\xec"[..]),
    ] {
        let handle = codec(module, name);
        assert!(!exc::pending(), "{name}: getcodec failed");
        let input = if name == "shift_jis" || name == "euc_jp" {
            "日本語"
        } else {
            "中文"
        };
        assert_eq!(
            encoded(encode(handle, input, "strict")),
            encoded_bytes,
            "{name} encode"
        );
        assert_eq!(decoded(decode(handle, encoded_bytes, "strict")), input);
    }
    let korean = codec("_codecs_kr", "cp949");
    assert_eq!(
        encoded(encode(korean, "한국", "strict")),
        &b"\xc7\xd1\xb1\xb9"[..]
    );
    assert_eq!(
        decoded(decode(korean, b"\xc7\xd1\xb1\xb9", "strict")),
        "한국"
    );
}

#[test]
fn gb18030_encodes_supplementary_code_points() {
    exc::init();
    let handle = codec("_codecs_cn", "gb18030");
    assert_eq!(
        encoded(encode(handle, "😀", "strict")),
        &b"\x94\x39\xfc\x36"[..]
    );
    assert_eq!(decoded(decode(handle, b"\x94\x39\xfc\x36", "strict")), "😀");
}

#[test]
fn invalid_bytes_follow_the_error_handler() {
    exc::init();
    let handle = codec("_codecs_cn", "gbk");
    assert_eq!(
        decoded(decode(handle, b"abc\x80\x80\xc1\xc4", "replace")),
        "abc\u{FFFD}\u{FFFD}\u{804A}"
    );
    assert_eq!(
        decoded(decode(handle, b"abc\x80\x80\xc1\xc4", "ignore")),
        "abc\u{804A}"
    );
    assert_eq!(
        decoded(decode(handle, b"abc\x84\x39\x84\x39\xc1\xc4", "replace")),
        "abc\u{FFFD}9\u{FFFD}9\u{804A}"
    );
    let failure = decode(handle, b"abc\x80", "strict");
    assert_eq!(error_tag(), UNICODE_DECODE_ERROR);
    clear_error();
    assert_eq!(failure, NONE);
}

#[test]
fn encoding_errors_use_the_registered_handlers() {
    exc::init();
    let handle = codec("_codecs_cn", "gbk");
    assert_eq!(encoded(encode(handle, "\u{30FB}", "replace")), &b"?"[..]);
    assert!(encode(handle, "\u{30FB}", "strict") == NONE);
    assert_eq!(error_tag(), UNICODE_ENCODE_ERROR);
    clear_error();
}

#[test]
fn iso2022_jp_matches_cpython_vectors() {
    exc::init();
    let handle = codec("_codecs_iso2022", "iso2022_jp");
    assert_eq!(
        encoded(encode(handle, "日本語", "strict")),
        &b"\x1b$BF|K\\8l\x1b(B"[..]
    );
    assert_eq!(
        decoded(decode(handle, b"\x1b$BF|K\\8l\x1b(B", "strict")),
        "日本語"
    );
    assert_eq!(
        decoded(decode(handle, b"ab\x1Bdef", "replace")),
        "ab\x1bdef"
    );
    assert_eq!(
        decoded(decode(handle, b"ab\x1B$def", "replace")),
        "ab\u{FFFD}"
    );
}

#[test]
fn iso2022_kr_uses_the_designation_only_when_needed() {
    exc::init();
    let handle = codec("_codecs_iso2022", "iso2022_kr");
    assert_eq!(encoded(encode(handle, "abc", "strict")), &b"abc"[..]);
    assert_eq!(
        encoded(encode(handle, "한국", "strict")),
        &b"\x1b$)C\x0eGQ19\x0f"[..]
    );
    assert_eq!(
        decoded(decode(handle, b"\x1b$)C\x0eGQ19\x0f", "strict")),
        "한국"
    );
}

#[test]
fn hz_switches_between_ascii_and_gb2312() {
    exc::init();
    let handle = codec("_codecs_cn", "hz");
    assert_eq!(encoded(encode(handle, "中文", "strict")), &b"~{VPND~}"[..]);
    assert_eq!(
        encoded(encode(handle, "~中文\n", "strict")),
        &b"~~~{VPND~}\n"[..]
    );
    assert_eq!(decoded(decode(handle, b"~{VPND~}", "strict")), "中文");
    assert_eq!(decoded(decode(handle, b"~~", "strict")), "~");
    assert_eq!(decoded(decode(handle, b"~\n~{VPND~}", "strict")), "中文");
    assert!(decode(handle, b"~}", "strict") == NONE);
    assert_eq!(error_tag(), UNICODE_DECODE_ERROR);
    clear_error();
}

#[test]
fn iso2022_incremental_state_matches_cpython_layout() {
    exc::init();
    let encoder = incremental(encoder_class(), "iso2022_jp");
    let initial = call(MBC, "MultibyteIncrementalEncoder.getstate", &[encoder]);
    assert_eq!(value::as_integer(initial), Some(0x42_42_00));
    let first = call(
        MBC,
        "MultibyteIncrementalEncoder.encode",
        &[encoder, text("あ")],
    );
    assert_eq!(value::as_bytes(first).unwrap(), &b"\x1b$B$\""[..]);
    let after = call(MBC, "MultibyteIncrementalEncoder.getstate", &[encoder]);
    assert_eq!(value::as_integer(after), Some(0x42_C2_00));
    let second = call(
        MBC,
        "MultibyteIncrementalEncoder.encode",
        &[encoder, text("z")],
    );
    assert_eq!(value::as_bytes(second).unwrap(), &b"\x1b(Bz"[..]);

    let decoder = incremental(decoder_class(), "iso2022_jp");
    let initial_decoder = call(MBC, "MultibyteIncrementalDecoder.getstate", &[decoder]);
    let items = tuple_of(initial_decoder);
    assert!(value::as_bytes(items[0]).unwrap().is_empty());
    assert_eq!(value::as_integer(items[1]), Some(0x42_42_42));

    // A complete designation is consumed: CPython leaves no pending bytes
    // and keeps the designated charset in the state.
    let first = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[decoder, bytes(b"\x1b$B")],
    );
    assert_eq!(value::as_str(first).unwrap(), "");
    assert!(stored_pending(decoder).is_empty());
    let second = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[decoder, bytes(b"\x24\x22")],
    );
    assert_eq!(value::as_str(second).unwrap(), "あ");
    assert!(stored_pending(decoder).is_empty());

    // A partial designation stays pending until the next call completes it.
    let buffered = incremental(decoder_class(), "iso2022_jp");
    let first = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[buffered, bytes(b"\x1b$")],
    );
    assert_eq!(value::as_str(first).unwrap(), "");
    assert_eq!(stored_pending(buffered), b"\x1b$".to_vec());
    let second = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[buffered, bytes(b"B\x24\x22")],
    );
    assert_eq!(value::as_str(second).unwrap(), "あ");
    assert!(stored_pending(buffered).is_empty());
}

#[test]
fn incremental_decoder_buffers_partial_sequences() {
    exc::init();
    let decoder = incremental(decoder_class(), "gbk");
    let first = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[decoder, bytes(b"\xd6")],
    );
    assert_eq!(value::as_str(first).unwrap(), "");
    assert_eq!(stored_pending(decoder), b"\xd6".to_vec());
    let second = call(
        MBC,
        "MultibyteIncrementalDecoder.decode",
        &[decoder, bytes(b"\xd0")],
    );
    assert_eq!(value::as_str(second).unwrap(), "中");
}

#[test]
fn classes_and_constants_are_cached() {
    exc::init();
    let class = constant(MBC, "MultibyteCodec").expect("codec class");
    assert_eq!(class, multibytecodec_class());
    assert_eq!(
        constant(MBC, "MultibyteIncrementalEncoder"),
        Some(encoder_class())
    );
    assert_eq!(
        constant(MBC, "MultibyteStreamReader"),
        Some(stream_reader_class())
    );
    assert_eq!(
        constant(MBC, "MultibyteStreamWriter"),
        Some(stream_writer_class())
    );
    assert!(value::class_method(class, "encode").is_some());
    assert!(value::class_method(class, "decode").is_some());
}

#[test]
fn getcodec_rejects_unknown_and_foreign_names() {
    exc::init();
    assert!(codec("_codecs_cn", "big5") == NONE);
    assert_eq!(error_tag(), LOOKUP_ERROR);
    clear_error();
    assert!(codec("_codecs_jp", "gbk") == NONE);
    assert_eq!(error_tag(), LOOKUP_ERROR);
    clear_error();
    assert!(getcodec("_codecs_cn", &[ops::int_result(1)]) == NONE);
    assert_eq!(error_tag(), TYPE_ERROR);
    clear_error();
}

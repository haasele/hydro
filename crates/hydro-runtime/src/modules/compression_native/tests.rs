#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

// Reference vectors produced by CPython 3.14.9 (`bz2`/`lzma` on the
// system libraries), so a mismatch means the stream is wrong, not merely
// different.
const BZ2_HELLO: &[u8] = &[
    0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x44, 0xf7, 0x13, 0x78, 0x00,
    0x00, 0x01, 0x91, 0x80, 0x40, 0x00, 0x06, 0x44, 0x90, 0x80, 0x20, 0x00, 0x22, 0x03, 0x34,
    0x84, 0x30, 0x21, 0xb6, 0x81, 0x54, 0x27, 0x8b, 0xb9, 0x22, 0x9c, 0x28, 0x48, 0x22, 0x7b,
    0x89, 0xbc, 0x00,
];
const XZ_HELLO: &[u8] = &[
    0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4, 0x46, 0x02, 0x00, 0x21,
    0x01, 0x16, 0x00, 0x00, 0x00, 0x74, 0x2f, 0xe5, 0xa3, 0x01, 0x00, 0x0a, 0x68, 0x65, 0x6c,
    0x6c, 0x6f, 0x20, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x00, 0x00, 0xda, 0x52, 0x23, 0xef, 0xcd,
    0x7e, 0x03, 0x53, 0x00, 0x01, 0x23, 0x0b, 0xc2, 0x1b, 0xfd, 0x09, 0x1f, 0xb6, 0xf3, 0x7d,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
];
const ALONE_HELLO: &[u8] = &[
    0x5d, 0x00, 0x00, 0x80, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x34,
    0x19, 0x49, 0xee, 0x8d, 0xe9, 0x17, 0x89, 0x3a, 0x33, 0x60, 0x05, 0xf7, 0xcf, 0x64, 0xff,
    0xfb, 0x78, 0x20, 0x00,
];
const RAW_HELLO: &[u8] = &[
    0x01, 0x00, 0x0a, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x20, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x00,
];
const RAW_CHAIN: &[u8] = &[
    0xe0, 0x01, 0xff, 0x00, 0x10, 0x5d, 0x00, 0x30, 0x98, 0x88, 0x98, 0x39, 0xd2, 0x32, 0x25,
    0x19, 0x3b, 0x04, 0x36, 0xe9, 0x75, 0xfc, 0x00, 0x00,
];
const LZMA1_PROPS: &[u8] = &[0x5d, 0x00, 0x00, 0x80, 0x00];

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn int(n: i64) -> i64 {
    int_constant(n)
}

fn number(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("integer result")
}

fn data(value_arg: i64) -> Vec<u8> {
    value::as_bytes(value_arg).expect("bytes result").to_vec()
}

fn assert_bytes(value_arg: i64, expected: &[u8]) {
    assert_eq!(data(value_arg), expected, "unexpected bytes");
}

fn call(function: &str, args: &[i64]) -> i64 {
    super::call("_bz2", function, args)
}

fn lzma_call(function: &str, args: &[i64]) -> i64 {
    super::call("_lzma", function, args)
}

fn lzma_filters(items: &[(u64, &[(&str, i64)])]) -> i64 {
    let mut specs = Vec::new();
    let mut roots = Vec::new();
    for (id, options) in items {
        let mut fields = vec![("id", int_constant(*id as i64))];
        for (name, item) in *options {
            fields.push((*name, *item));
        }
        let spec = dict_from_fields(&fields);
        roots.push(heap::root_values(&[spec]));
        specs.push(spec);
    }
    let list = value::list_new(specs);
    for start in roots.into_iter().rev() {
        heap::release_roots(start);
    }
    list
}

fn bz2_compress_all(input: &[u8], level: i64) -> Vec<u8> {
    let compressor = call("BZ2Compressor", &[int(level)]);
    assert!(!exc::pending());
    let mut out = data(call("_bz2_compress", &[compressor, bytes(input)]));
    out.extend(data(call("_bz2_flush", &[compressor])));
    out
}

fn lzma_compress_all(
    input: &[u8],
    format: i64,
    check: i64,
    preset: i64,
    filters: i64,
) -> Vec<u8> {
    let compressor = lzma_call(
        "LZMACompressor",
        &[int(format), int(check), preset, filters],
    );
    assert!(!exc::pending());
    let mut out = data(lzma_call("_lzma_compress", &[compressor, bytes(input)]));
    out.extend(data(lzma_call("_lzma_flush", &[compressor])));
    out
}

#[test]
fn bz2_round_trip_matches_the_reference_stream() {
    exc::init();
    let compressed = bz2_compress_all(b"hello world", 9);
    assert_eq!(compressed, BZ2_HELLO);
    assert!(!exc::pending());

    let decompressor = call("BZ2Decompressor", &[]);
    let plain = call("_bz2_decompress", &[decompressor, bytes(&compressed)]);
    assert_bytes(plain, b"hello world");
    assert_eq!(value::instance_attr(decompressor, "eof"), Some(value::TRUE));
    assert_eq!(
        value::instance_attr(decompressor, "needs_input"),
        Some(value::FALSE)
    );
    assert_eq!(
        data(value::instance_attr(decompressor, "unused_data").expect("unused_data")),
        Vec::<u8>::new()
    );
    assert!(!exc::pending());
}

#[test]
fn bz2_streaming_compress_buffers_until_flush() {
    exc::init();
    let compressor = call("BZ2Compressor", &[int(9)]);
    let first = data(call("_bz2_compress", &[compressor, bytes(b"hello ")]));
    let second = data(call("_bz2_compress", &[compressor, bytes(b"world")]));
    let tail = data(call("_bz2_flush", &[compressor]));
    assert!(first.is_empty());
    assert!(second.is_empty());
    assert_eq!(tail, BZ2_HELLO);
    assert_eq!(bz2_compress_all(b"hello world", 9), BZ2_HELLO);
}

#[test]
fn bz2_decompressor_tracks_limits_tail_and_eof() {
    exc::init();
    let decompressor = call("BZ2Decompressor", &[]);
    let first = call("_bz2_decompress", &[decompressor, bytes(BZ2_HELLO), int(4)]);
    assert_bytes(first, b"hell");
    assert_eq!(
        value::instance_attr(decompressor, "needs_input"),
        Some(value::FALSE)
    );
    assert_eq!(
        value::instance_attr(decompressor, "eof"),
        Some(value::FALSE)
    );
    let rest = call("_bz2_decompress", &[decompressor, bytes(b"")]);
    assert_bytes(rest, b"o world");
    assert_eq!(value::instance_attr(decompressor, "eof"), Some(value::TRUE));

    // Trailing bytes after the stream are preserved, never swallowed.
    let mut with_trailer = BZ2_HELLO.to_vec();
    with_trailer.extend_from_slice(b"TRAILER");
    let decompressor = call("BZ2Decompressor", &[]);
    let plain = call(
        "_bz2_decompress",
        &[decompressor, value::bytes_new(with_trailer)],
    );
    assert_bytes(plain, b"hello world");
    assert_bytes(
        value::instance_attr(decompressor, "unused_data").expect("unused_data"),
        b"TRAILER",
    );
    assert_eq!(
        value::instance_attr(decompressor, "needs_input"),
        Some(value::FALSE)
    );
}

#[test]
fn bz2_errors_match_cpython() {
    exc::init();
    call("BZ2Compressor", &[int(0)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    let compressor = call("BZ2Compressor", &[int(9)]);
    call("_bz2_flush", &[compressor]);
    assert!(!exc::pending());
    call("_bz2_flush", &[compressor]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("_bz2_compress", &[compressor, bytes(b"x")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    let decompressor = call("BZ2Decompressor", &[]);
    call("_bz2_decompress", &[decompressor, bytes(b"junk")]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();
    // Once libbzip2 failed the object cannot be reused.
    call("_bz2_decompress", &[decompressor, bytes(b"")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    let decompressor = call("BZ2Decompressor", &[]);
    call("_bz2_decompress", &[decompressor, bytes(BZ2_HELLO)]);
    assert!(!exc::pending());
    call("_bz2_decompress", &[decompressor, bytes(b"")]);
    assert_eq!(exc::pending_tag(), EOF_ERROR as i64);
    exc::clear();
}

#[test]
fn bz2_classes_are_real_classes_and_construct_through_init() {
    exc::init();
    let class = class_value("_bz2", "BZ2Compressor").expect("BZ2Compressor class");
    assert!(value::as_class(class).is_some());
    assert_eq!(class, constant("_bz2", "BZ2Compressor"));
    let instance = crate::builtins::call(class, 1, [int(9)].as_ptr());
    assert!(!exc::pending());
    assert_eq!(value::type_name_of(instance), "BZ2Compressor");
    let compressed = call("_bz2_compress", &[instance, bytes(b"hello world")]);
    let tail = call("_bz2_flush", &[instance]);
    let mut whole = data(compressed);
    whole.extend(data(tail));
    assert_eq!(whole, BZ2_HELLO);

    let decompress_class = class_value("_bz2", "BZ2Decompressor").expect("class");
    let decompressor = crate::builtins::call(decompress_class, 0, ptr::null());
    assert_eq!(value::type_name_of(decompressor), "BZ2Decompressor");
    assert_bytes(
        call("_bz2_decompress", &[decompressor, bytes(BZ2_HELLO)]),
        b"hello world",
    );
}

#[test]
fn lzma_xz_alone_and_raw_match_the_reference_streams() {
    exc::init();
    assert_eq!(
        lzma_compress_all(b"hello world", FORMAT_XZ, -1, NONE, NONE),
        XZ_HELLO
    );
    assert_eq!(
        lzma_compress_all(b"hello world", FORMAT_ALONE, -1, NONE, NONE),
        ALONE_HELLO
    );
    let lzma2 = lzma_filters(&[(FILTER_LZMA2, &[("preset", int(6))])]);
    assert_eq!(
        lzma_compress_all(b"hello world", FORMAT_RAW, -1, NONE, lzma2),
        RAW_HELLO
    );
    let chain = lzma_filters(&[
        (FILTER_X86, &[]),
        (FILTER_DELTA, &[("dist", int(4))]),
        (FILTER_LZMA2, &[("preset", int(6))]),
    ]);
    assert_eq!(
        lzma_compress_all(
            b"abcdefgh".repeat(64).as_slice(),
            FORMAT_RAW,
            -1,
            NONE,
            chain
        ),
        RAW_CHAIN
    );
    assert!(!exc::pending());
}

#[test]
fn lzma_decompressors_read_every_reference_stream() {
    exc::init();
    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_AUTO), NONE, NONE]);
    let plain = lzma_call("_lzma_decompress", &[decompressor, bytes(XZ_HELLO)]);
    assert_bytes(plain, b"hello world");
    assert_eq!(value::instance_attr(decompressor, "eof"), Some(value::TRUE));
    assert_eq!(
        value::instance_attr(decompressor, "check"),
        Some(int(CHECK_CRC64 as i64))
    );

    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_ALONE), NONE, NONE]);
    assert_bytes(
        lzma_call("_lzma_decompress", &[decompressor, bytes(ALONE_HELLO)]),
        b"hello world",
    );

    let lzma2 = lzma_filters(&[(FILTER_LZMA2, &[("preset", int(6))])]);
    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_RAW), NONE, lzma2]);
    assert_bytes(
        lzma_call("_lzma_decompress", &[decompressor, bytes(RAW_HELLO)]),
        b"hello world",
    );

    let chain = lzma_filters(&[
        (FILTER_X86, &[]),
        (FILTER_DELTA, &[("dist", int(4))]),
        (FILTER_LZMA2, &[("preset", int(6))]),
    ]);
    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_RAW), NONE, chain]);
    assert_eq!(
        data(lzma_call(
            "_lzma_decompress",
            &[decompressor, bytes(RAW_CHAIN)]
        )),
        b"abcdefgh".repeat(64)
    );
    assert!(!exc::pending());
}

#[test]
fn lzma_streaming_and_limit_semantics_match_cpython() {
    exc::init();
    let compressor = lzma_call(
        "LZMACompressor",
        &[int(FORMAT_XZ), int(CHECK_CRC64 as i64), int(6), NONE],
    );
    let first = data(lzma_call("_lzma_compress", &[compressor, bytes(b"hello ")]));
    let second = data(lzma_call("_lzma_compress", &[compressor, bytes(b"world")]));
    let tail = data(lzma_call("_lzma_flush", &[compressor]));
    let mut whole = first;
    whole.extend(second);
    whole.extend(tail);
    assert_eq!(whole, XZ_HELLO);

    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_AUTO), NONE, NONE]);
    assert_eq!(
        value::instance_attr(decompressor, "check"),
        Some(int(CHECK_UNKNOWN as i64))
    );
    let partial = lzma_call("_lzma_decompress", &[decompressor, bytes(XZ_HELLO), int(4)]);
    assert_bytes(partial, b"hell");
    assert_eq!(
        value::instance_attr(decompressor, "needs_input"),
        Some(value::FALSE)
    );
    let rest = lzma_call("_lzma_decompress", &[decompressor, bytes(b"")]);
    assert_bytes(rest, b"o world");
    assert_eq!(value::instance_attr(decompressor, "eof"), Some(value::TRUE));

    let mut with_trailer = XZ_HELLO.to_vec();
    with_trailer.extend_from_slice(b"TRAILER");
    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_AUTO), NONE, NONE]);
    assert_bytes(
        lzma_call(
            "_lzma_decompress",
            &[decompressor, value::bytes_new(with_trailer)],
        ),
        b"hello world",
    );
    assert_bytes(
        value::instance_attr(decompressor, "unused_data").expect("unused_data"),
        b"TRAILER",
    );
    assert_eq!(
        value::instance_attr(decompressor, "check"),
        Some(int(CHECK_CRC64 as i64))
    );
}

#[test]
fn lzma_errors_match_cpython() {
    exc::init();
    // Flush/compress state machine.
    let compressor = lzma_call("LZMACompressor", &[NONE, NONE, NONE, NONE]);
    lzma_call("_lzma_flush", &[compressor]);
    assert!(!exc::pending());
    lzma_call("_lzma_flush", &[compressor]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call("_lzma_compress", &[compressor, bytes(b"x")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    // Constructor validation.
    lzma_call("LZMACompressor", &[int(9), NONE, NONE, NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call(
        "LZMACompressor",
        &[int(FORMAT_ALONE), int(CHECK_CRC32 as i64), NONE, NONE],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call(
        "LZMACompressor",
        &[NONE, NONE, int(1), lzma_filters(&[(FILTER_LZMA2, &[])])],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call("LZMACompressor", &[int(FORMAT_RAW), NONE, NONE, NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    lzma_call("LZMADecompressor", &[int(FORMAT_RAW), NONE, NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call(
        "LZMADecompressor",
        &[int(FORMAT_XZ), NONE, lzma_filters(&[(FILTER_LZMA2, &[])])],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call("LZMADecompressor", &[int(FORMAT_RAW), int(1024), NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call("LZMADecompressor", &[NONE, int(-1), NONE]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    // A corrupt stream raises LZMAError; a finished one raises EOFError.
    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_AUTO), NONE, NONE]);
    lzma_call("_lzma_decompress", &[decompressor, bytes(b"junk")]);
    assert_eq!(exc::pending_tag(), EXCEPTION as i64);
    let pending = exc::pending_value();
    assert_eq!(
        value::as_exc_instance(pending).map(|state| state.class),
        Some(lzma_error_class())
    );
    exc::clear();

    let decompressor = lzma_call("LZMADecompressor", &[int(FORMAT_AUTO), NONE, NONE]);
    lzma_call("_lzma_decompress", &[decompressor, bytes(XZ_HELLO)]);
    assert!(!exc::pending());
    lzma_call("_lzma_decompress", &[decompressor, bytes(b"")]);
    assert_eq!(exc::pending_tag(), EOF_ERROR as i64);
    exc::clear();
}

#[test]
fn lzma_filter_error_messages_are_cpythons() {
    exc::init();
    lzma_call(
        "LZMACompressor",
        &[
            NONE,
            NONE,
            NONE,
            lzma_filters(&[(FILTER_LZMA2, &[("bogus", int(1))])]),
        ],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call(
        "LZMACompressor",
        &[NONE, NONE, NONE, lzma_filters(&[(99, &[])])],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    // A filter spec without "id" and a non-dict element.
    let empty = value::dict_new(Vec::new());
    lzma_call(
        "LZMACompressor",
        &[NONE, NONE, NONE, value::list_new(vec![empty])],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    lzma_call(
        "LZMACompressor",
        &[NONE, NONE, NONE, value::list_new(vec![NONE])],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    let too_many = lzma_filters(&[
        (FILTER_LZMA2, &[]),
        (FILTER_LZMA2, &[]),
        (FILTER_LZMA2, &[]),
        (FILTER_LZMA2, &[]),
        (FILTER_LZMA2, &[]),
    ]);
    lzma_call("LZMACompressor", &[NONE, NONE, NONE, too_many]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn filter_properties_round_trip() {
    exc::init();
    let lzma1 = lzma_filters(&[(FILTER_LZMA1, &[("preset", int(6))])]);
    let filter = value::as_list(lzma1).expect("list")[0];
    let encoded = lzma_call("_encode_filter_properties", &[filter]);
    assert_bytes(encoded, LZMA1_PROPS);
    let decoded = lzma_call(
        "_decode_filter_properties",
        &[int(FILTER_LZMA1 as i64), encoded],
    );
    assert!(!exc::pending());
    let pairs = value::as_dict(decoded).expect("dict");
    let field = |name: &str| dict_lookup(pairs, name).map(number);
    assert_eq!(field("id"), Some(FILTER_LZMA1 as i64));
    assert_eq!(field("lc"), Some(3));
    assert_eq!(field("lp"), Some(0));
    assert_eq!(field("pb"), Some(2));
    assert_eq!(field("dict_size"), Some(8 * 1024 * 1024));

    // LZMA2 encodes its dictionary size as a single byte.
    let lzma2 = lzma_filters(&[(FILTER_LZMA2, &[("preset", int(6))])]);
    let filter = value::as_list(lzma2).expect("list")[0];
    let encoded = lzma_call("_encode_filter_properties", &[filter]);
    assert_eq!(data(encoded), vec![0x16]);
    let decoded = lzma_call(
        "_decode_filter_properties",
        &[int(FILTER_LZMA2 as i64), encoded],
    );
    let pairs = value::as_dict(decoded).expect("dict");
    assert_eq!(
        dict_lookup(pairs, "dict_size").map(number),
        Some(8 * 1024 * 1024)
    );

    // Delta properties are the distance byte; BCJ encodes a start offset.
    let delta = lzma_filters(&[(FILTER_DELTA, &[("dist", int(4))])]);
    let filter = value::as_list(delta).expect("list")[0];
    let encoded = lzma_call("_encode_filter_properties", &[filter]);
    assert_eq!(data(encoded), vec![0x03]);
    let decoded = lzma_call(
        "_decode_filter_properties",
        &[int(FILTER_DELTA as i64), encoded],
    );
    let pairs = value::as_dict(decoded).expect("dict");
    assert_eq!(dict_lookup(pairs, "dist").map(number), Some(4));

    let bcj = lzma_filters(&[(FILTER_X86, &[("start_offset", int(4))])]);
    let filter = value::as_list(bcj).expect("list")[0];
    let encoded = lzma_call("_encode_filter_properties", &[filter]);
    assert_eq!(data(encoded), vec![0x04, 0x00, 0x00, 0x00]);
    let decoded = lzma_call(
        "_decode_filter_properties",
        &[int(FILTER_X86 as i64), encoded],
    );
    let pairs = value::as_dict(decoded).expect("dict");
    assert_eq!(dict_lookup(pairs, "start_offset").map(number), Some(4));

    // Unknown filter ids are rejected before liblzma sees them.
    lzma_call("_decode_filter_properties", &[int(99), bytes(b"")]);
    assert_eq!(exc::pending_tag(), EXCEPTION as i64);
    exc::clear();
    lzma_call("_decode_filter_properties", &[int(-1), bytes(b"")]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn lzma_constants_and_check_support() {
    exc::init();
    assert_eq!(number(constant("_lzma", "FORMAT_AUTO")), FORMAT_AUTO);
    assert_eq!(number(constant("_lzma", "FORMAT_XZ")), FORMAT_XZ);
    assert_eq!(number(constant("_lzma", "FORMAT_ALONE")), FORMAT_ALONE);
    assert_eq!(number(constant("_lzma", "FORMAT_RAW")), FORMAT_RAW);
    assert_eq!(number(constant("_lzma", "CHECK_CRC64")), 4);
    assert_eq!(number(constant("_lzma", "CHECK_UNKNOWN")), 16);
    assert_eq!(
        number(constant("_lzma", "FILTER_LZMA1")),
        FILTER_LZMA1 as i64
    );
    assert_eq!(number(constant("_lzma", "PRESET_EXTREME")), PRESET_EXTREME);
    assert_eq!(number(constant("_lzma", "MF_BT4")), MF_BT4);

    for supported in [CHECK_NONE, CHECK_CRC32, CHECK_CRC64, CHECK_SHA256] {
        assert_eq!(
            lzma_call("is_check_supported", &[int(supported as i64)]),
            value::TRUE
        );
    }
    assert_eq!(
        lzma_call("is_check_supported", &[int(CHECK_ID_MAX as i64)]),
        value::FALSE
    );
    assert!(!exc::pending());
}

#[test]
fn lzma_classes_construct_through_init_with_keywords() {
    exc::init();
    let class = class_value("_lzma", "LZMACompressor").expect("class");
    assert!(value::as_class(class).is_some());
    assert_eq!(class, constant("_lzma", "LZMACompressor"));
    let instance = crate::builtins::call(class, 0, ptr::null());
    assert!(!exc::pending());
    assert_eq!(value::type_name_of(instance), "LZMACompressor");
    let compressed = lzma_call("_lzma_compress", &[instance, bytes(b"hello world")]);
    let tail = lzma_call("_lzma_flush", &[instance]);
    let mut whole = data(compressed);
    whole.extend(data(tail));
    assert_eq!(whole, XZ_HELLO);

    // The `_streams.DecompressReader` path builds the decompressor with
    // keyword arguments (`LZMADecompressor(format=..., filters=...)`).
    let decompress_class = class_value("_lzma", "LZMADecompressor").expect("class");
    let name = value::str_alloc("format".to_string());
    let argument = int_constant(FORMAT_ALONE);
    let keywords = [name, argument];
    let decompressor =
        crate::builtins::call_kw(decompress_class, 0, ptr::null(), 1, keywords.as_ptr());
    assert!(!exc::pending());
    assert_eq!(value::type_name_of(decompressor), "LZMADecompressor");
    assert_bytes(
        lzma_call("_lzma_decompress", &[decompressor, bytes(ALONE_HELLO)]),
        b"hello world",
    );

    assert_eq!(class_value("_lzma", "LZMAError"), Some(lzma_error_class()));
}

#[test]
fn unknown_names_are_attribute_errors() {
    exc::init();
    call("nope", &[]);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
    constant("_bz2", "nope");
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

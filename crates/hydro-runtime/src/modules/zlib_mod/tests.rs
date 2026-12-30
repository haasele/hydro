#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn number(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("integer result")
}

fn data(value_arg: i64) -> Vec<u8> {
    value::as_bytes(value_arg).expect("bytes result").to_vec()
}

fn call(function: &str, args: &[i64]) -> i64 {
    super::call(function, args)
}

#[test]
fn checksums_match_the_reference() {
    exc::init();
    assert_eq!(number(call("crc32", &[bytes(b"hello world")])), 222_957_957);
    assert_eq!(
        number(call("adler32", &[bytes(b"hello world")])),
        436_929_629
    );
    assert_eq!(number(call("crc32", &[bytes(b"")])), 0);
    assert_eq!(number(call("adler32", &[bytes(b"")])), 1);
    assert!(!exc::pending());
}

#[test]
fn compress_and_decompress_round_trip() {
    exc::init();
    let compressed = call("compress", &[bytes(b"hello world")]);
    assert_eq!(
        data(compressed),
        vec![120, 156, 203, 72, 205, 201, 201, 87, 40, 207, 47, 202, 73, 1, 0, 26, 11, 4, 93]
    );
    let plain = call("decompress", &[compressed]);
    assert_eq!(data(plain), b"hello world".to_vec());
    assert!(!exc::pending());
}

#[test]
fn bad_parameters_are_reported() {
    exc::init();
    call("compress", &[bytes(b"x"), int(10)]);
    assert!(exc::pending());
    exc::clear();

    call("compressobj", &[int(10)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("compressobj", &[int(6), int(8), int(99)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("decompress", &[bytes(b"junk")]);
    assert!(exc::pending());
    exc::clear();

    call("decompress", &[bytes(b"")]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn compress_object_streams_and_copies() {
    exc::init();
    let obj = call("compressobj", &[int(6)]);
    assert!(!exc::pending());
    let first = call("_zlib_compress", &[obj, bytes(b"hello ")]);
    let second = call("_zlib_compress", &[obj, bytes(b"world")]);
    let tail = call("_zlib_flush", &[obj]);
    assert!(!exc::pending());
    assert_eq!(data(first), vec![120, 156]);
    assert!(data(second).is_empty());
    let mut whole = data(first);
    whole.extend(data(second));
    whole.extend(data(tail));
    assert_eq!(data(call("compress", &[bytes(b"hello world")])), whole);

    // A finished stream refuses further compression.
    call("_zlib_compress", &[obj, bytes(b"x")]);
    assert!(exc::pending());
    exc::clear();

    // `copy()` continues independently.
    let original = call("compressobj", &[int(6)]);
    let copy = call("_zlib_copy", &[original]);
    assert!(!exc::pending());
    let from_copy = call("_zlib_flush", &[copy]);
    let from_original = call("_zlib_flush", &[original]);
    assert_eq!(data(from_copy), data(from_original));
}

#[test]
fn decompress_object_tracks_tail_and_eof() {
    exc::init();
    let obj = call("decompressobj", &[]);
    let compressed = call("compress", &[bytes(b"abcdef")]);
    let first = call("_zlib_decompress", &[obj, compressed, int(4)]);
    assert_eq!(data(first), b"abcd".to_vec());
    let tail = value::instance_attr(obj, "unconsumed_tail").expect("tail attribute");
    assert!(!data(tail).is_empty());
    // CPython: the caller passes `unconsumed_tail` back as the next input.
    let rest = call("_zlib_decompress", &[obj, tail]);
    assert_eq!(data(rest), b"ef".to_vec());
    assert_eq!(value::instance_attr(obj, "eof"), Some(value::TRUE));

    let obj = call("decompressobj", &[]);
    let stream = call("compress", &[bytes(b"hi")]);
    let mut with_trailer = data(stream);
    with_trailer.extend_from_slice(b"TRAILER");
    let plain = call("_zlib_decompress", &[obj, value::bytes_new(with_trailer)]);
    assert_eq!(data(plain), b"hi".to_vec());
    let unused = value::instance_attr(obj, "unused_data").expect("unused attribute");
    assert_eq!(data(unused), b"TRAILER".to_vec());
}

#[test]
fn raw_and_gzip_windows_work() {
    exc::init();
    let raw = call("compress", &[bytes(b"hello world"), int(6), int(-15)]);
    assert!(!exc::pending());
    assert_eq!(
        data(call("decompress", &[raw, int(-15)])),
        b"hello world".to_vec()
    );
    let gzip = call("compress", &[bytes(b"hello world"), int(6), int(31)]);
    assert!(!exc::pending());
    assert_eq!(
        data(call("decompress", &[gzip, int(47)])),
        b"hello world".to_vec()
    );
}

#[test]
fn private_decompressor_class_constructs_and_streams() {
    exc::init();
    // `zlib._ZlibDecompressor` is a real class value.
    let class = constant("_ZlibDecompressor");
    assert_eq!(
        value::as_class(class)
            .map(|state| state.name.clone())
            .as_deref(),
        Some("_ZlibDecompressor")
    );
    assert!(value::as_class(constant("_ZlibCompressor")).is_some());
    assert_eq!(class, constant("_ZlibDecompressor"));

    // Build a raw-deflate payload, then instantiate the class the way
    // gzip does: `_ZlibDecompressor(wbits=-MAX_WBITS)`.
    let encoder = call("compressobj", &[int(6), int(8), int(-15)]);
    let body = call("_zlib_compress", &[encoder, bytes(b"hello world")]);
    let tail = call("_zlib_flush", &[encoder]);
    let mut payload = data(body);
    payload.extend_from_slice(&data(tail));
    assert!(!exc::pending());

    let instance = crate::builtins::call(class, 1, [int(-15)].as_ptr());
    assert!(!exc::pending());
    assert_eq!(value::type_name_of(instance), "_ZlibDecompressor");
    assert_eq!(
        value::instance_attr(instance, "needs_input"),
        Some(value::TRUE)
    );

    // A limited first call reports `needs_input = False`; the buffered
    // remainder is drained with an empty input, like gzip's reader.
    let first = call(
        "_zlib_decompress",
        &[instance, value::bytes_new(payload.clone()), int(5)],
    );
    assert_eq!(data(first), b"hello".to_vec());
    assert_eq!(
        value::instance_attr(instance, "needs_input"),
        Some(value::FALSE)
    );
    let second = call("_zlib_decompress", &[instance, bytes(b"")]);
    assert_eq!(data(second), b" world".to_vec());
    // CPython 3.14 reports `needs_input = False` once the stream reached
    // EOF: the decompressor no longer accepts meaningful input.
    assert_eq!(
        value::instance_attr(instance, "needs_input"),
        Some(value::FALSE)
    );
    assert_eq!(value::instance_attr(instance, "eof"), Some(value::TRUE));
}

#[test]
fn unknown_function_is_an_attribute_error() {
    exc::init();
    call("nope", &[]);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

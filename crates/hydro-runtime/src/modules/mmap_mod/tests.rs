#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn data(value_arg: i64) -> Vec<u8> {
    value::as_bytes(value_arg).expect("bytes result").to_vec()
}

fn number(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("integer result")
}

fn call(function: &str, args: &[i64]) -> i64 {
    super::call(function, args)
}

fn slice(start: i64, stop: i64, step: i64) -> i64 {
    crate::builtins::slice_new(&[start, stop, step])
}

#[test]
fn anonymous_mapping_round_trips() {
    exc::init();
    let flags = int(i64::from(MAP_PRIVATE | MAP_ANONYMOUS));
    let object = call("mmap", &[int(-1), int(8), flags]);
    assert!(!exc::pending());
    assert_eq!(number(call("_mmap_write", &[object, bytes(b"abc")])), 3);
    assert_eq!(number(call("_mmap_seek", &[object, int(0)])), 0);
    assert_eq!(data(call("_mmap_read", &[object, int(3)])), b"abc".to_vec());
    assert_eq!(number(call("_mmap_len", &[object])), 8);
    call("_mmap_close", &[object]);
    assert!(!exc::pending());
    // Closing twice is a no-op, like CPython.
    call("_mmap_close", &[object]);
    assert!(!exc::pending());
    call("_mmap_read", &[object, int(1)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
}

#[test]
fn slice_reads_honour_the_step() {
    exc::init();
    let flags = int(i64::from(MAP_PRIVATE | MAP_ANONYMOUS));
    let object = call("mmap", &[int(-1), int(6), flags]);
    call("_mmap_write", &[object, bytes(b"abcdef")]);
    assert_eq!(
        data(call(
            "_mmap_getitem",
            &[object, slice(int(0), NONE, int(2))]
        )),
        b"ace".to_vec()
    );
    assert_eq!(
        data(call(
            "_mmap_getitem",
            &[object, slice(int(4), NONE, int(-2))]
        )),
        b"eca".to_vec()
    );
    assert_eq!(number(call("_mmap_getitem", &[object, int(-1)])), 102);
    call("_mmap_getitem", &[object, int(6)]);
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
    exc::clear();
}

#[test]
fn readonly_mappings_reject_writes() {
    exc::init();
    let flags = int(i64::from(MAP_PRIVATE | MAP_ANONYMOUS));
    let object = call("mmap", &[int(-1), int(4), flags, int(i64::from(PROT_READ))]);
    assert!(!exc::pending());
    call("_mmap_write", &[object, bytes(b"x")]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

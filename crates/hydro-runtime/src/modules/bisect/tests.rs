#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::encode_int;

fn int(n: i64) -> i64 {
    encode_int(n).expect("representable")
}

fn number(tagged: i64) -> i64 {
    value::as_integer(tagged).expect("integer result")
}

fn list(values: &[i64]) -> i64 {
    value::list_new(values.to_vec())
}

fn items(value: i64) -> Vec<i64> {
    value::as_list(value)
        .expect("list")
        .iter()
        .map(|&item| number(item))
        .collect()
}

/// `operator.neg` resolved the same way user code sees it.
fn neg() -> i64 {
    value::native_function_new("operator", "neg", 1)
}

fn bisect(name: &str, args: &[i64]) -> i64 {
    call(name, args)
}

#[test]
fn left_and_right_positions() {
    exc::init();
    let a = list(&[int(1), int(3), int(3), int(5)]);
    assert_eq!(number(bisect("bisect_left", &[a, int(3)])), 1);
    assert_eq!(number(bisect("bisect_right", &[a, int(3)])), 3);
    assert_eq!(number(bisect("bisect", &[a, int(3)])), 3);
    assert_eq!(number(bisect("bisect_left", &[a, int(0)])), 0);
    assert_eq!(number(bisect("bisect_right", &[a, int(6)])), 4);
    assert!(!exc::pending());
}

#[test]
fn negative_bounds_are_rejected() {
    exc::init();
    let a = list(&[int(1), int(2), int(3), int(4), int(5)]);
    let none = NONE;
    assert_eq!(
        number(bisect("bisect_left", &[a, int(3), int(0), int(2)])),
        2
    );
    // CPython 3.14 rejects negative bounds with ValueError.
    assert_eq!(bisect("bisect_left", &[a, int(3), int(-3), none]), NONE);
    assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(bisect("bisect_left", &[a, int(1), int(-99)]), NONE);
    assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(bisect("bisect_left", &[a, int(5), int(0), int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(
        number(bisect("bisect_right", &[a, int(3), int(4), int(2)])),
        4
    );
    assert!(!exc::pending());
}

#[test]
fn empty_list_and_duplicates() {
    exc::init();
    let empty = list(&[]);
    assert_eq!(number(bisect("bisect_right", &[empty, int(1)])), 0);
    let a = list(&[int(2), int(2), int(2)]);
    assert_eq!(number(bisect("bisect_left", &[a, int(2)])), 0);
    assert_eq!(number(bisect("bisect_right", &[a, int(2)])), 3);
    assert!(!exc::pending());
}

#[test]
fn key_applies_to_elements_only() {
    exc::init();
    // key=neg makes the keys ascending: [-1, -2, -3] -> [1, 2, 3].
    let a = list(&[int(-1), int(-2), int(-3)]);
    assert_eq!(
        number(bisect("bisect_left", &[a, int(2), NONE, NONE, neg()])),
        1
    );
    assert_eq!(
        number(bisect("bisect_right", &[a, int(2), NONE, NONE, neg()])),
        2
    );
    assert!(!exc::pending());
}

#[test]
fn insort_preserves_order_in_place() {
    exc::init();
    let a = list(&[int(1), int(3), int(5)]);
    assert_eq!(bisect("insort_right", &[a, int(2)]), NONE);
    assert_eq!(items(a), vec![1, 2, 3, 5]);
    // `insort` is `insort_right`; equal values land after existing ones.
    assert_eq!(bisect("insort", &[a, int(3)]), NONE);
    assert_eq!(items(a), vec![1, 2, 3, 3, 5]);
    assert_eq!(bisect("insort_left", &[a, int(3)]), NONE);
    assert_eq!(items(a), vec![1, 2, 3, 3, 3, 5]);
    assert!(!exc::pending());
}

#[test]
fn insort_respects_bounds() {
    exc::init();
    let a = list(&[int(1), int(2), int(4)]);
    assert_eq!(bisect("insort_left", &[a, int(3), int(0), int(2)]), NONE);
    assert_eq!(items(a), vec![1, 2, 3, 4]);
    // Negative hi is rejected before mutating the list.
    let b = list(&[int(1), int(3), int(5)]);
    assert_eq!(bisect("insort_right", &[b, int(4), NONE, int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(items(b), vec![1, 3, 5]);
    assert!(!exc::pending());
}

#[test]
fn type_errors_do_not_panic() {
    exc::init();
    let a = list(&[int(1), int(2)]);
    assert_eq!(bisect("bisect_left", &[int(1), int(2)]), NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(
        bisect("bisect_left", &[a, int(1), value::str_from_bytes(b"lo")]),
        NONE
    );
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(
        bisect("bisect_left", &[a, int(1), NONE, NONE, int(7)]),
        NONE
    );
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(bisect("unknown", &[a, int(1)]), NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), exc::ATTRIBUTE_ERROR as i64);
    exc::clear();

    // A missing argument is reported rather than indexing out of bounds.
    assert_eq!(bisect("bisect_left", &[a]), NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

use super::*;
use crate::value::{as_integer, as_list, encode_int};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn list_of(items: Vec<i64>) -> i64 {
    value::list_new(items)
}

fn integers(v: i64) -> Vec<i64> {
    as_list(v)
        .expect("list result")
        .iter()
        .map(|&item| as_integer(item).expect("integer element"))
        .collect()
}

#[test]
fn chain_concatenates_in_order() {
    exc::init();
    let first = list_of(vec![int(1), int(2)]);
    let second = list_of(vec![int(3)]);
    assert_eq!(integers(call("chain", &[first, second])), vec![1, 2, 3]);
    assert_eq!(integers(call("chain", &[])), Vec::<i64>::new());
    assert!(!exc::pending());
}

#[test]
fn islice_supports_both_spellings() {
    exc::init();
    let source = list_of(vec![int(0), int(1), int(2), int(3), int(4)]);
    assert_eq!(integers(call("islice", &[source, int(2)])), vec![0, 1]);
    assert_eq!(
        integers(call("islice", &[source, int(1), int(4)])),
        vec![1, 2, 3]
    );
    assert_eq!(
        integers(call("islice", &[source, NONE, int(3)])),
        vec![0, 1, 2]
    );
    assert_eq!(
        integers(call("islice", &[source, int(0), int(5), int(2)])),
        vec![0, 2, 4]
    );
    assert!(!exc::pending());
}

#[test]
fn islice_rejects_negative_and_zero_step() {
    exc::init();
    let source = list_of(vec![int(0)]);
    call("islice", &[source, int(-1)]);
    assert!(exc::pending());
    exc::clear();
    call("islice", &[source, int(0), int(0), int(0)]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn filterfalse_keeps_rejected_elements() {
    exc::init();
    let source = list_of(vec![int(0), int(1), int(2)]);
    assert_eq!(integers(call("filterfalse", &[NONE, source])), vec![0]);
    assert!(!exc::pending());
}

#[test]
fn zip_longest_fills_with_none() {
    exc::init();
    let first = list_of(vec![int(1), int(2)]);
    let second = list_of(vec![int(3)]);
    let result = call("zip_longest", &[first, second]);
    let rows = as_list(result).expect("rows");
    assert_eq!(rows.len(), 2);
    let first_row = value::as_tuple(rows[0]).expect("tuple row");
    assert_eq!(as_integer(first_row[0]), Some(1));
    assert_eq!(as_integer(first_row[1]), Some(3));
    let second_row = value::as_tuple(rows[1]).expect("tuple row");
    assert_eq!(as_integer(second_row[0]), Some(2));
    assert_eq!(second_row[1], NONE);
    assert!(!exc::pending());
}

#[test]
fn pairwise_yields_adjacent_overlapping_pairs() {
    exc::init();
    let source = list_of(vec![int(1), int(2), int(3)]);
    let result = call("pairwise", &[source]);
    let rows = as_list(result).expect("list result");
    assert_eq!(rows.len(), 2);
    let first = value::as_tuple(rows[0]).expect("tuple pair");
    assert_eq!(as_integer(first[0]), Some(1));
    assert_eq!(as_integer(first[1]), Some(2));
    let second = value::as_tuple(rows[1]).expect("tuple pair");
    assert_eq!(as_integer(second[0]), Some(2));
    assert_eq!(as_integer(second[1]), Some(3));
    assert!(!exc::pending());

    for items in [Vec::new(), vec![int(7)]] {
        let pairs = call("pairwise", &[list_of(items)]);
        assert!(
            as_list(pairs).is_some_and(|items| items.is_empty()),
            "fewer than two elements produce no pairs"
        );
        assert!(!exc::pending());
    }
}

#[test]
fn count_iterates_from_its_start() {
    exc::init();
    let counter = call("count", &[int(5)]);
    let first = iter::next_value(counter, NONE, false);
    let second = iter::next_value(counter, NONE, false);
    assert_eq!(as_integer(first), Some(5));
    assert_eq!(as_integer(second), Some(6));
    assert!(!exc::pending());
}

#[test]
fn repeat_materialises_a_fixed_number_of_copies() {
    exc::init();
    let value = int(7);
    assert_eq!(integers(call("repeat", &[value, int(3)])), vec![7, 7, 7]);
    assert_eq!(
        integers(call("repeat", &[value, int(0)])),
        Vec::<i64>::new()
    );
    assert!(!exc::pending());
}

#[test]
fn cycle_accumulate_and_tee_have_list_semantics() {
    exc::init();
    let source = list_of(vec![int(1), int(2), int(3)]);
    assert_eq!(integers(call("cycle", &[source])), vec![1, 2, 3]);
    assert_eq!(integers(call("accumulate", &[source])), vec![1, 3, 6]);
    let iterators = call("tee", &[source]);
    assert_eq!(value::as_tuple(iterators).map(|items| items.len()), Some(2));
    assert!(!exc::pending());
}

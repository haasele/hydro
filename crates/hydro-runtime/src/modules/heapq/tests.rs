#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::encode_int;

fn int(n: i64) -> i64 {
    encode_int(n).expect("representable")
}

fn numbers(tagged: i64) -> Vec<i64> {
    value::as_list(tagged)
        .expect("list")
        .iter()
        .map(|&item| value::as_integer(item).expect("integer"))
        .collect()
}

fn list(values: &[i64]) -> i64 {
    value::list_new(values.to_vec())
}

fn neg() -> i64 {
    value::native_function_new("operator", "neg", 1)
}

fn call_heap(name: &str, args: &[i64]) -> i64 {
    call(name, args)
}

#[test]
fn push_and_pop_keep_min_order() {
    exc::init();
    let heap = list(&[]);
    for value in [5, 1, 3, 2, 4] {
        assert_eq!(call_heap("heappush", &[heap, int(value)]), NONE);
        assert!(!exc::pending());
    }
    let mut popped = Vec::new();
    for _ in 0..5 {
        popped.push(value::as_integer(call_heap("heappop", &[heap])).expect("int"));
    }
    assert_eq!(popped, vec![1, 2, 3, 4, 5]);
    assert!(numbers(heap).is_empty());
    assert!(!exc::pending());
}

#[test]
fn pop_empty_raises_index_error() {
    exc::init();
    let empty = list(&[]);
    assert_eq!(call_heap("heappop", &[empty]), NONE);
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
    exc::clear();
    assert_eq!(call_heap("heapreplace", &[empty, int(1)]), NONE);
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
    exc::clear();
}

#[test]
fn heapify_sorts_with_duplicates() {
    exc::init();
    let heap = list(&[int(3), int(1), int(2), int(1), int(3)]);
    assert_eq!(call_heap("heapify", &[heap]), NONE);
    let mut order = Vec::new();
    while !numbers(heap).is_empty() {
        order.push(value::as_integer(call_heap("heappop", &[heap])).expect("int"));
    }
    assert_eq!(order, vec![1, 1, 2, 3, 3]);
    assert!(!exc::pending());
}

#[test]
fn pushpop_and_replace() {
    exc::init();
    let heap = list(&[int(1), int(3), int(5)]);
    assert_eq!(call_heap("heapify", &[heap]), NONE);
    // Smaller than the root: returned unchanged, heap untouched.
    assert_eq!(
        value::as_integer(call_heap("heappushpop", &[heap, int(0)])),
        Some(0)
    );
    assert_eq!(numbers(heap), vec![1, 3, 5]);
    // Larger than the root: replaces it and returns the old minimum.
    assert_eq!(
        value::as_integer(call_heap("heappushpop", &[heap, int(2)])),
        Some(1)
    );
    assert_eq!(numbers(heap), vec![2, 3, 5]);
    assert_eq!(
        value::as_integer(call_heap("heapreplace", &[heap, int(4)])),
        Some(2)
    );
    assert_eq!(numbers(heap), vec![3, 4, 5]);
    assert!(!exc::pending());
}

#[test]
fn nlargest_and_nsmallest() {
    exc::init();
    let values = list(&[int(5), int(1), int(4), int(1), int(3)]);
    assert_eq!(
        numbers(call_heap("nlargest", &[int(3), values])),
        vec![5, 4, 3]
    );
    assert_eq!(
        numbers(call_heap("nsmallest", &[int(3), values])),
        vec![1, 1, 3]
    );
    // n beyond the input, and non-positive n.
    assert_eq!(
        numbers(call_heap("nlargest", &[int(99), values])),
        vec![5, 4, 3, 1, 1]
    );
    assert!(numbers(call_heap("nsmallest", &[int(0), values])).is_empty());
    assert!(numbers(call_heap("nlargest", &[int(-2), values])).is_empty());
    assert!(!exc::pending());
}

#[test]
fn nlargest_nsmallest_custom_key() {
    exc::init();
    // key=neg reverses the order: largest by key is the smallest value.
    let values = list(&[int(1), int(2), int(3), int(4)]);
    assert_eq!(
        numbers(call_heap("nlargest", &[int(2), values, neg()])),
        vec![1, 2]
    );
    assert_eq!(
        numbers(call_heap("nsmallest", &[int(2), values, neg()])),
        vec![4, 3]
    );
    // Empty input yields an empty list for every n.
    let empty = list(&[]);
    assert!(numbers(call_heap("nlargest", &[int(2), empty])).is_empty());
    assert!(numbers(call_heap("nsmallest", &[int(1), empty])).is_empty());
    assert!(numbers(call_heap("nsmallest", &[int(3), empty])).is_empty());
    assert!(!exc::pending());
}

#[test]
fn heapify_mutates_in_place_and_accepts_iterables() {
    exc::init();
    let heap = list(&[int(4), int(2), int(3)]);
    assert_eq!(call_heap("heapify", &[heap]), NONE);
    assert_eq!(value::as_integer(value::as_list(heap).unwrap()[0]), Some(2));
    // nlargest accepts any iterable, not only lists.
    let tuple = value::tuple_new(vec![int(7), int(8), int(9)]);
    assert_eq!(numbers(call_heap("nlargest", &[int(2), tuple])), vec![9, 8]);
    assert!(!exc::pending());
}

#[test]
fn errors_do_not_panic() {
    exc::init();
    assert_eq!(call_heap("heappush", &[int(1), int(2)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(call_heap("heapify", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    let values = list(&[int(1), int(2)]);
    assert_eq!(call_heap("nlargest", &[int(1), values, int(3)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(
        call_heap("nlargest", &[value::str_from_bytes(b"x"), values]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    // `merge()` is implemented: a single sorted input streams through
    // unchanged (the older stub raised AttributeError for the name).
    assert_eq!(numbers(call_heap("merge", &[values])), vec![1, 2]);
    assert!(!exc::pending());

    // A non-iterable argument still reports TypeError without panicking.
    assert_eq!(call_heap("merge", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn merge_reads_each_sources_own_keys() {
    exc::init();
    // Three streams of different lengths with equal integer keys. The old
    // comparison read the incumbent's position from the candidate's key list,
    // running past its end and comparing an int with the `None` fallback.
    let long = list(&[int(0), int(0), int(0), int(0), int(0)]);
    let short_a = list(&[int(0)]);
    let short_b = list(&[int(0)]);
    let merged = call("merge", &[long, short_a, short_b]);
    assert!(!exc::pending(), "merge raised: {}", value::to_string(exc::pending_value()));
    let merged = numbers(merged);
    assert_eq!(merged, vec![0; 7]);

    // Equal keys keep input order (stability): all of the first stream's ties
    // are emitted before the second stream's.
    let first = list(&[int(1), int(3)]);
    let second = list(&[int(1), int(2)]);
    let merged = call("merge", &[first, second]);
    assert!(!exc::pending(), "merge raised: {}", value::to_string(exc::pending_value()));
    assert_eq!(numbers(merged), vec![1, 1, 2, 3]);
}

#[test]
fn heap_operations_read_the_live_list() {
    exc::init();
    let heap_value = list(&[int(3), int(1), int(2), int(4)]);
    assert_eq!(call("heapify", &[heap_value]), NONE);
    assert!(!exc::pending());
    let heap = HeapList { value: heap_value };
    // A user comparison may clear the list mid-sift; CPython's Python heap
    // then fails its next indexed access. The sift helpers must observe the
    // live length rather than a snapshot.
    value::list_items_mut(heap_value).unwrap().clear();
    assert!(sift_down(&heap, 0, 1, HeapKind::Min).is_err());
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
    exc::clear();
    assert!(heap.get(0).is_err());
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
    exc::clear();
    // The same guard rejects an out-of-range write after a shrink.
    assert!(heap.set(0, int(1)).is_err());
    assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
}

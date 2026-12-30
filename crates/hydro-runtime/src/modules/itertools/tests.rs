#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;
use crate::modules::helpers::test_support as support;
use crate::value::{as_integer, as_list, encode_int};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn list_of(items: Vec<i64>) -> i64 {
    value::list_new(items)
}

/// Materialises a value the combinators may now return lazily (an iterator)
/// or eagerly (a list), then extracts its integer elements.
fn integers(v: i64) -> Vec<i64> {
    let list = if as_list(v).is_some() {
        v
    } else {
        super::itertools_collect(v).unwrap_or_else(|_| value::list_new(Vec::new()))
    };
    as_list(list)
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
    assert_eq!(integers(super::call("chain", &[first, second])), vec![1, 2, 3]);
    assert_eq!(integers(super::call("chain", &[])), Vec::<i64>::new());
    assert!(!exc::pending());
}

#[test]
fn islice_supports_both_spellings() {
    exc::init();
    let source = list_of(vec![int(0), int(1), int(2), int(3), int(4)]);
    assert_eq!(integers(super::call("islice", &[source, int(2)])), vec![0, 1]);
    assert_eq!(
        integers(super::call("islice", &[source, int(1), int(4)])),
        vec![1, 2, 3]
    );
    assert_eq!(
        integers(super::call("islice", &[source, NONE, int(3)])),
        vec![0, 1, 2]
    );
    assert_eq!(
        integers(super::call("islice", &[source, int(0), int(5), int(2)])),
        vec![0, 2, 4]
    );
    assert!(!exc::pending());
}

#[test]
fn islice_rejects_negative_and_zero_step() {
    exc::init();
    let source = list_of(vec![int(0)]);
    super::call("islice", &[source, int(-1)]);
    assert!(exc::pending());
    exc::clear();
    super::call("islice", &[source, int(0), int(0), int(0)]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn filterfalse_keeps_rejected_elements() {
    exc::init();
    let source = list_of(vec![int(0), int(1), int(2)]);
    assert_eq!(integers(super::call("filterfalse", &[NONE, source])), vec![0]);
    assert!(!exc::pending());
}

#[test]
fn zip_longest_fills_with_none() {
    exc::init();
    let first = list_of(vec![int(1), int(2)]);
    let second = list_of(vec![int(3)]);
    let zipped = super::call("zip_longest", &[first, second]);
    let result = super::itertools_collect(zipped).expect("collect");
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
    let result = super::call("pairwise", &[source]);
    let rows = as_list(super::itertools_collect(result).expect("collect")).expect("list result");
    assert_eq!(rows.len(), 2);
    let first = value::as_tuple(rows[0]).expect("tuple pair");
    assert_eq!(as_integer(first[0]), Some(1));
    assert_eq!(as_integer(first[1]), Some(2));
    let second = value::as_tuple(rows[1]).expect("tuple pair");
    assert_eq!(as_integer(second[0]), Some(2));
    assert_eq!(as_integer(second[1]), Some(3));
    assert!(!exc::pending());

    for items in [Vec::new(), vec![int(7)]] {
        let pairs = super::call("pairwise", &[list_of(items)]);
        assert!(
            as_list(super::itertools_collect(pairs).expect("collect"))
                .is_some_and(|items| items.is_empty()),
            "fewer than two elements produce no pairs"
        );
        assert!(!exc::pending());
    }
}

#[test]
fn count_iterates_from_its_start() {
    exc::init();
    let counter = super::call("count", &[int(5)]);
    let first = iter::next_value(counter, NONE, false);
    let second = iter::next_value(counter, NONE, false);
    assert_eq!(as_integer(first), Some(5));
    assert_eq!(as_integer(second), Some(6));
    assert!(!exc::pending());
}

#[test]
fn repeat_yields_a_fixed_number_of_copies() {
    exc::init();
    let value = int(7);
    // `repeat` is an iterator, so materialise it before comparing.
    let three = super::itertools_collect(super::call("repeat", &[value, int(3)])).unwrap();
    assert_eq!(integers(three), vec![7, 7, 7]);
    let none = super::itertools_collect(super::call("repeat", &[value, int(0)])).unwrap();
    assert_eq!(integers(none), Vec::<i64>::new());
    let negative = super::itertools_collect(super::call("repeat", &[value, int(-2)])).unwrap();
    assert_eq!(integers(negative), Vec::<i64>::new());
    assert!(!exc::pending());
}

/// Without `times`, `repeat` is infinite: it must keep yielding the same
/// object instead of stopping at an internal materialisation cap.
#[test]
fn repeat_without_times_is_an_infinite_single_cell_iterator() {
    exc::init();
    let value = int(7);
    let repeated = super::call("repeat", &[value]);
    // Well past the 4096-copy cap the eager implementation used to apply.
    for _ in 0..5000 {
        assert_eq!(iter::next_value(repeated, NONE, false), value);
    }
    assert!(!exc::pending());
    // CPython's infinite repeat exposes no length hint, so `length_hint`
    // reports the caller's default rather than a fabricated count.
    assert_eq!(iter::length_hint(repeated), None);
}

/// A finite `repeat` is one pre-sized block: the remaining count comes from
/// the list iterator's hint, not from walking the copies at call time.
#[test]
fn repeat_with_many_times_reports_the_remaining_count() {
    exc::init();
    let value = int(7);
    let repeated = super::call("repeat", &[value, int(100_000)]);
    assert_eq!(iter::length_hint(repeated), Some(100_000));
    assert_eq!(iter::next_value(repeated, NONE, false), value);
    assert_eq!(iter::length_hint(repeated), Some(99_999));
    assert!(!exc::pending());
}

#[test]
fn cycle_accumulate_and_tee_have_lazy_but_portable_semantics() {
    exc::init();
    let source = list_of(vec![int(1), int(2), int(3)]);
    // `cycle` is infinite (CPython semantics), so bound it with `islice`.
    let cycled = super::call("cycle", &[source]);
    let bounded = super::call("islice", &[cycled, int(7)]);
    assert_eq!(integers(bounded), vec![1, 2, 3, 1, 2, 3, 1]);
    // `accumulate` is lazy; `integers` materialises it.
    assert_eq!(integers(super::call("accumulate", &[source])), vec![1, 3, 6]);
    let iterators = super::call("tee", &[source]);
    assert_eq!(value::as_tuple(iterators).map(|items| items.len()), Some(2));
    assert!(!exc::pending());
}
#[test]
fn itertools_and_literal_eval_dispatch() {
    exc::init();
    let first = value::list_new(vec![int(1), int(2)]);
    let second = value::list_new(vec![int(3)]);
    let chained = support::call("itertools", "chain", &[first, second]);
    assert_eq!(integers(chained), vec![1, 2, 3]);
    assert_eq!(
        value::as_tuple(support::call("ast", "literal_eval", &[string("(1, 2)")]))
            .map(|items| items.len()),
        Some(2)
    );
    let literal = support::call("ast", "literal_eval", &[string("42")]);
    assert_eq!(as_int(literal), 42);
    assert!(!exc::pending());
}
#[test]
fn itertools_permutations_product_takewhile_and_dropwhile_are_correct() {
    exc::init();
    let input = value::list_new(vec![int(1), int(2), int(3)]);
    let permutations = support::call("itertools", "permutations", &[input]);
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(permutations),
        vec![
            vec![1, 2, 3],
            vec![1, 3, 2],
            vec![2, 1, 3],
            vec![2, 3, 1],
            vec![3, 1, 2],
            vec![3, 2, 1],
        ]
    );

    // `r` shorter than the input and `r > len(iterable)`.
    let pairs = support::call("itertools", "permutations", &[input, int(2)]);
    assert_eq!(
        tuple_ints(pairs),
        vec![
            vec![1, 2],
            vec![1, 3],
            vec![2, 1],
            vec![2, 3],
            vec![3, 1],
            vec![3, 2],
        ]
    );
    let none = support::call("itertools", "permutations", &[input, int(5)]);
    assert!(tuple_ints(none).is_empty());
    assert!(!exc::pending());

    // `r = 0` yields exactly one empty tuple, and the empty pool does too.
    let zero = support::call("itertools", "permutations", &[input, int(0)]);
    assert!(!exc::pending());
    let zero_rows = value::as_list(zero).unwrap_or_default();
    assert_eq!(zero_rows.len(), 1);
    assert_eq!(value::as_tuple(zero_rows[0]).map(|row| row.len()), Some(0));
    assert_eq!(tuple_ints(zero), vec![Vec::<i64>::new()]);
    let empty_pool = value::list_new(Vec::new());
    let empty = support::call("itertools", "permutations", &[empty_pool]);
    assert!(!exc::pending());
    assert_eq!(tuple_ints(empty), vec![Vec::<i64>::new()]);

    // Repeated values are permuted by position: duplicates are emitted and
    // the rows still come out in non-decreasing lexicographic order.
    let duplicates = value::list_new(vec![int(1), int(1), int(2)]);
    let duplicated = support::call("itertools", "permutations", &[duplicates]);
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(duplicated),
        vec![
            vec![1, 1, 2],
            vec![1, 2, 1],
            vec![1, 1, 2],
            vec![1, 2, 1],
            vec![2, 1, 1],
            vec![2, 1, 1],
        ]
    );

    // Every row is a fresh tuple (no row aliases another or the input),
    // and the input list is never reordered by the combinator.
    let rows = value::as_list(permutations).unwrap_or_default();
    assert_eq!(rows.len(), 6);
    for (offset, row) in rows.iter().enumerate() {
        assert!(
            value::as_tuple(*row).is_some(),
            "row {offset} is not a tuple"
        );
        for (other, peer) in rows.iter().enumerate().skip(offset + 1) {
            assert_ne!(*row, *peer, "rows {offset} and {other} alias");
        }
    }
    let remaining: Vec<i64> = value::as_list(input)
        .unwrap_or_default()
        .iter()
        .map(|item| value::as_integer(*item).unwrap_or(i64::MIN))
        .collect();
    assert_eq!(remaining, vec![1, 2, 3]);

    let left = value::list_new(vec![int(1), int(2)]);
    let right = value::list_new(vec![int(3), int(4)]);
    let product = support::call("itertools", "product", &[left, right]);
    assert_eq!(
        tuple_ints(product),
        vec![vec![1, 3], vec![1, 4], vec![2, 3], vec![2, 4],]
    );

    // `repeat` is keyword-only.
    let repeated = support::call_kw("itertools", "product", &[left], &[("repeat", int(2))]);
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(repeated),
        vec![vec![1, 1], vec![1, 2], vec![2, 1], vec![2, 2]]
    );

    // `repeat=0` is the one empty tuple; an empty pool short-circuits the
    // whole product; a negative repeat raises `ValueError`.
    let collapsed = support::call_kw("itertools", "product", &[left], &[("repeat", int(0))]);
    assert!(!exc::pending());
    assert_eq!(tuple_ints(collapsed), vec![Vec::<i64>::new()]);

    let no_items = value::list_new(Vec::new());
    let empty_product = support::call("itertools", "product", &[no_items, left]);
    assert!(!exc::pending());
    assert!(tuple_ints(empty_product).is_empty());

    let _ = support::call_kw("itertools", "product", &[left], &[("repeat", int(-1))]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(message(), "repeat argument cannot be negative");
    exc::clear();

    let predicate = get("operator", "truth");
    let values = value::list_new(vec![int(1), int(2), int(0), int(4)]);
    let prefix = support::call("itertools", "takewhile", &[predicate, values]);
    assert!(!exc::pending());
    let prefix: Vec<i64> = value::as_list(prefix)
        .unwrap_or_default()
        .iter()
        .map(|item| value::as_integer(*item).unwrap_or(i64::MIN))
        .collect();
    assert_eq!(prefix, vec![1, 2]);

    // `dropwhile` skips that same prefix and keeps the first rejected
    // element plus everything after it.
    let rest = support::call("itertools", "dropwhile", &[predicate, values]);
    assert!(!exc::pending());
    let rest: Vec<i64> = value::as_list(rest)
        .unwrap_or_default()
        .iter()
        .map(|item| value::as_integer(*item).unwrap_or(i64::MIN))
        .collect();
    assert_eq!(rest, vec![0, 4]);

    // A predicate that accepts everything drops the whole input; a
    // predicate that rejects the first element drops nothing.
    let all_true = support::call("itertools", "dropwhile", &[predicate, input]);
    assert!(!exc::pending());
    assert!(value::as_list(all_true).is_some_and(|items| items.is_empty()));
    let rejects_first = support::call(
        "itertools",
        "dropwhile",
        &[predicate, value::list_new(vec![int(0), int(4)])],
    );
    assert!(!exc::pending());
    let rejects_first: Vec<i64> = value::as_list(rejects_first)
        .unwrap_or_default()
        .iter()
        .map(|item| value::as_integer(*item).unwrap_or(i64::MIN))
        .collect();
    assert_eq!(rejects_first, vec![0, 4]);
}
#[test]
fn itertools_groupby_groups_consecutive_equal_keys() {
    exc::init();
    fn drain(iterator: i64) -> Vec<i64> {
        let mut items = Vec::new();
        loop {
            let mut item = NONE;
            if iter::iter_next(iterator, &mut item) == 0 {
                return items;
            }
            items.push(item);
        }
    }

    let input = value::list_new(vec![int(1), int(1), int(2), int(3), int(3), int(3)]);
    let grouped = support::call("itertools", "groupby", &[input]);
    assert!(!exc::pending());
    let mut runs = Vec::new();
    for pair in drain(grouped) {
        let pair = value::as_tuple(pair).expect("group pair");
        let key = as_int(pair[0]);
        let members: Vec<i64> = drain(pair[1]).into_iter().map(as_int).collect();
        runs.push((key, members));
    }
    assert_eq!(
        runs,
        vec![(1, vec![1, 1]), (2, vec![2]), (3, vec![3, 3, 3]),]
    );

    // The key function groups by the computed key, preserving input order.
    let input = value::list_new(vec![int(-1), int(1), int(-2), int(2), int(3)]);
    let absolute = value::builtin_function_new(hydro_ir::Builtin::Abs);
    let grouped = support::call("itertools", "groupby", &[input, absolute]);
    assert!(!exc::pending());
    let mut keys = Vec::new();
    let mut sizes = Vec::new();
    for pair in drain(grouped) {
        let pair = value::as_tuple(pair).expect("group pair");
        keys.push(as_int(pair[0]));
        sizes.push(drain(pair[1]).len());
    }
    assert_eq!(keys, vec![1, 2, 3]);
    assert_eq!(sizes, vec![2, 2, 1]);
}
#[test]
fn itertools_pairwise_dispatches_through_the_module() {
    exc::init();
    let input = value::list_new(vec![int(1), int(2), int(3)]);
    let pairs = support::call("itertools", "pairwise", &[input]);
    assert!(!exc::pending());
    assert_eq!(tuple_ints(pairs), vec![vec![1, 2], vec![2, 3]]);

    // Zero or one element yields no pairs; both are valid inputs.
    for items in [Vec::new(), vec![int(7)]] {
        let empty = support::call("itertools", "pairwise", &[value::list_new(items)]);
        assert!(!exc::pending());
        assert!(tuple_ints(empty).is_empty());
    }

    // A second positional argument is rejected by the central spec.
    support::call("itertools", "pairwise", &[input, input]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        message(),
        "itertools.pairwise() takes 1 arguments (2 given)"
    );
    exc::clear();
}
#[test]
fn itertools_combinations_are_lexicographic() {
    exc::init();
    let input = value::list_new(vec![int(1), int(2), int(3), int(4)]);

    let pairs = support::call("itertools", "combinations", &[input, int(2)]);
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(pairs),
        vec![
            vec![1, 2],
            vec![1, 3],
            vec![1, 4],
            vec![2, 3],
            vec![2, 4],
            vec![3, 4],
        ]
    );

    // `r == 0` yields exactly one empty tuple; `r > n` yields nothing.
    let zero = support::call("itertools", "combinations", &[input, int(0)]);
    assert!(!exc::pending());
    assert_eq!(tuple_ints(zero), vec![Vec::<i64>::new()]);
    let too_many = support::call("itertools", "combinations", &[input, int(5)]);
    assert!(!exc::pending());
    assert!(tuple_ints(too_many).is_empty());

    // The empty pool only produces the empty selection.
    let empty_pool = value::list_new(Vec::new());
    let empty_zero = support::call("itertools", "combinations", &[empty_pool, int(0)]);
    assert!(!exc::pending());
    assert_eq!(tuple_ints(empty_zero), vec![Vec::<i64>::new()]);
    let empty_one = support::call("itertools", "combinations", &[empty_pool, int(1)]);
    assert!(!exc::pending());
    assert!(tuple_ints(empty_one).is_empty());

    // Positions are combined, so repeated values produce repeated rows.
    let duplicates = value::list_new(vec![int(1), int(1), int(2)]);
    let duplicated = support::call("itertools", "combinations", &[duplicates, int(2)]);
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(duplicated),
        vec![vec![1, 1], vec![1, 2], vec![1, 2]]
    );

    // Rows are fresh tuples placed in the result list, and the pool keeps
    // its order.
    let rows = value::as_list(pairs).unwrap_or_default();
    assert_eq!(rows.len(), 6);
    for (offset, row) in rows.iter().enumerate() {
        assert!(
            value::as_tuple(*row).is_some(),
            "row {offset} is not a tuple"
        );
        for (other, peer) in rows.iter().enumerate().skip(offset + 1) {
            assert_ne!(*row, *peer, "rows {offset} and {other} alias");
        }
    }
    let remaining: Vec<i64> = value::as_list(input)
        .unwrap_or_default()
        .iter()
        .map(|item| value::as_integer(*item).unwrap_or(i64::MIN))
        .collect();
    assert_eq!(remaining, vec![1, 2, 3, 4]);
}
#[test]
fn itertools_combinations_with_replacement_reuses_positions() {
    exc::init();
    let input = value::list_new(vec![int(1), int(2), int(3)]);

    let pairs = support::call(
        "itertools",
        "combinations_with_replacement",
        &[input, int(2)],
    );
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(pairs),
        vec![
            vec![1, 1],
            vec![1, 2],
            vec![1, 3],
            vec![2, 2],
            vec![2, 3],
            vec![3, 3],
        ]
    );

    // `r` may exceed the pool; only the empty pool cannot supply it.
    // Replacement allows repeated positions, so every length-5 multiset
    // of the three values appears: C(3 + 5 - 1, 5) == C(7, 5) == 21 rows,
    // in the order CPython's `combinations_with_replacement` yields.
    let longer = support::call(
        "itertools",
        "combinations_with_replacement",
        &[input, int(5)],
    );
    assert!(!exc::pending());
    assert_eq!(
        tuple_ints(longer),
        vec![
            vec![1, 1, 1, 1, 1],
            vec![1, 1, 1, 1, 2],
            vec![1, 1, 1, 1, 3],
            vec![1, 1, 1, 2, 2],
            vec![1, 1, 1, 2, 3],
            vec![1, 1, 1, 3, 3],
            vec![1, 1, 2, 2, 2],
            vec![1, 1, 2, 2, 3],
            vec![1, 1, 2, 3, 3],
            vec![1, 1, 3, 3, 3],
            vec![1, 2, 2, 2, 2],
            vec![1, 2, 2, 2, 3],
            vec![1, 2, 2, 3, 3],
            vec![1, 2, 3, 3, 3],
            vec![1, 3, 3, 3, 3],
            vec![2, 2, 2, 2, 2],
            vec![2, 2, 2, 2, 3],
            vec![2, 2, 2, 3, 3],
            vec![2, 2, 3, 3, 3],
            vec![2, 3, 3, 3, 3],
            vec![3, 3, 3, 3, 3],
        ]
    );

    let zero = support::call(
        "itertools",
        "combinations_with_replacement",
        &[input, int(0)],
    );
    assert!(!exc::pending());
    assert_eq!(tuple_ints(zero), vec![Vec::<i64>::new()]);

    let empty_pool = value::list_new(Vec::new());
    let empty_zero = support::call(
        "itertools",
        "combinations_with_replacement",
        &[empty_pool, int(0)],
    );
    assert!(!exc::pending());
    assert_eq!(tuple_ints(empty_zero), vec![Vec::<i64>::new()]);
    let empty_one = support::call(
        "itertools",
        "combinations_with_replacement",
        &[empty_pool, int(1)],
    );
    assert!(!exc::pending());
    assert!(tuple_ints(empty_one).is_empty());
}
#[test]
fn itertools_combinations_validate_r() {
    exc::init();
    let input = value::list_new(vec![int(1), int(2)]);
    support::call("itertools", "combinations", &[input, int(-1)]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(message(), "r must be non-negative");
    exc::clear();
    support::call(
        "itertools",
        "combinations_with_replacement",
        &[input, int(-1)],
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(message(), "r must be non-negative");
    exc::clear();

    let not_an_integer = value::float_new(1.0);
    support::call("itertools", "combinations", &[input, not_an_integer]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(message(), "integer argument expected, got float");
    exc::clear();
    support::call(
        "itertools",
        "combinations_with_replacement",
        &[input, not_an_integer],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(message(), "integer argument expected, got float");
    exc::clear();
}

/// Product rows are produced one at a time: a product far larger than memory
/// yields its prefix and stays lazy, where an eager implementation would have
/// to materialise every row before the first `next`.
#[test]
fn product_streams_large_products_lazily() {
    // 10 ** 9 rows: the old eager implementation would build them all.
    let pool = value::list_new((0..10).map(int).collect());
    let product = support::call_kw("itertools", "product", &[pool], &[("repeat", int(9))]);
    assert!(!exc::pending());
    assert!(
        value::as_list(product).is_none(),
        "product must return a lazy iterator"
    );
    let mut rows = Vec::new();
    for _ in 0..3 {
        let mut item = value::NONE;
        assert_eq!(crate::iter::iter_next(product, &mut item), 1);
        rows.push(
            value::as_tuple(item)
                .unwrap_or_default()
                .iter()
                .map(|value| as_integer(*value).unwrap_or(i64::MIN))
                .collect::<Vec<_>>(),
        );
    }
    // The rightmost slot varies fastest; the leading zeros stay put.
    assert_eq!(rows[0], vec![0; 9]);
    assert_eq!(rows[1], vec![0, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(rows[2], vec![0, 0, 0, 0, 0, 0, 0, 0, 2]);
    assert!(!exc::pending());
}

/// A row with more components than the runtime will build raises `MemoryError`
/// at construction, like CPython's failed pointer-array allocation, instead of
/// allocating for minutes before the first row.
#[test]
fn product_rejects_rows_with_too_many_components() {
    exc::init();
    let pool = value::list_new(vec![int(1)]);
    let _ = support::call_kw(
        "itertools",
        "product",
        &[pool],
        &[("repeat", int(1 << 25))],
    );
    assert_eq!(exc::pending_tag(), i64::from(exc::MEMORY_ERROR));
    assert_eq!(message(), "product() result has too many components");
    exc::clear();
}

fn tuple_ints(list: i64) -> Vec<Vec<i64>> {
    let list = if value::as_list(list).is_some() {
        list
    } else {
        super::itertools_collect(list).unwrap_or_else(|_| value::list_new(Vec::new()))
    };
    value::as_list(list)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            value::as_tuple(*item)
                .unwrap_or_default()
                .iter()
                .map(|value| value::as_integer(*value).unwrap_or(i64::MIN))
                .collect()
        })
        .collect()
}

/// `tee` must obtain `iter(iterable)` but never pull from it: a cursor that
/// has caught up pulls exactly one source item, and every other cursor reads
/// that item from the shared saved buffer.
#[test]
fn tee_is_lazy_and_shares_saved_items() {
    exc::init();
    let source = list_of(vec![int(1), int(2), int(3)]);
    let cursors = super::call("tee", &[source]);
    let cursors = value::as_tuple(cursors).expect("tee tuple");
    assert_eq!(cursors.len(), 2);

    // Construction only stores the source iterator; nothing was consumed.
    let cell = value::instance_attr(cursors[0], super::TEE_CELL_ATTR).expect("cursor cell");
    let state = super::tee_cell_slots(cell).expect("cell slots").0;
    let saved = super::tee_state_slots(state).expect("state slots").1;
    assert!(
        value::as_list(saved).is_some_and(|items| items.is_empty()),
        "tee() must not materialise its source"
    );

    // The first cursor pulls from the shared source...
    let first = iter::next_value(cursors[0], NONE, false);
    assert_eq!(as_integer(first), Some(1));
    // ...and the second cursor reads the same item from the saved buffer
    // instead of asking the (already advanced) source again.
    assert_eq!(
        as_integer(iter::next_value(cursors[1], NONE, false)),
        Some(1)
    );

    // Interleaved draining keeps both cursors complete and independent.
    assert_eq!(
        as_integer(iter::next_value(cursors[1], NONE, false)),
        Some(2)
    );
    assert_eq!(
        as_integer(iter::next_value(cursors[0], NONE, false)),
        Some(2)
    );
    assert_eq!(
        as_integer(iter::next_value(cursors[0], NONE, false)),
        Some(3)
    );
    assert_eq!(
        as_integer(iter::next_value(cursors[1], NONE, false)),
        Some(3)
    );

    // Once the shared source is exhausted every cursor stops; a default
    // swallows the StopIteration without corrupting the shared state.
    assert_eq!(
        iter::next_value(cursors[0], int(99), true),
        int(99),
        "caught-up cursor stops at the end of the shared source"
    );
    assert_eq!(iter::next_value(cursors[1], int(99), true), int(99));
    assert!(!exc::pending());
}

/// A tee over an unbounded source must be constructible and usable: the old
/// eager `collect` consumed the whole source before returning, which never
/// terminated for `count()`.
#[test]
fn tee_over_an_unbounded_source_does_not_materialise_it() {
    exc::init();
    let counter = super::call("count", &[]);
    let cursors = super::call("tee", &[counter]);
    assert!(!exc::pending());
    let cursors = value::as_tuple(cursors).expect("tee tuple");
    assert_eq!(cursors.len(), 2);
    for expected in [0, 1, 2] {
        assert_eq!(
            as_integer(iter::next_value(cursors[0], NONE, false)),
            Some(expected)
        );
    }
    // The trailing cursor replays the saved prefix, then pulls the next fresh
    // source item itself.
    for expected in [0, 1, 2, 3] {
        assert_eq!(
            as_integer(iter::next_value(cursors[1], NONE, false)),
            Some(expected)
        );
    }
    assert!(!exc::pending());
}

/// `n` handling and the CPython copy protocol: `n == 0` returns an empty tuple
/// without validating the iterable, a negative `n` raises `ValueError`, a
/// non-iterable source is rejected, and calling the cursor type with a cursor
/// copies its position.
#[test]
fn tee_validates_its_arguments_and_copies_cursors() {
    exc::init();
    let empty = super::call("tee", &[int(3), int(0)]);
    assert!(!exc::pending(), "n == 0 does not iterate the source");
    assert_eq!(value::as_tuple(empty).map(|items| items.len()), Some(0));

    let source = list_of(vec![int(1)]);
    super::call("tee", &[source, int(-1)]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(message(), "n must be >= 0");
    exc::clear();

    super::call("tee", &[int(3)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();

    let pair = super::call("tee", &[list_of(vec![int(10), int(20)])]);
    let pair = value::as_tuple(pair).expect("tee tuple");
    assert_eq!(as_integer(iter::next_value(pair[0], NONE, false)), Some(10));
    let class = value::instance_class_value(pair[0]).expect("cursor class");
    // `copy.copy` looks up `type(x).__copy__` and calls it with the cursor;
    // the constructor is that copier (see `tee_class`).
    assert_eq!(support::attribute(class, "__copy__"), class);
    let copied = crate::builtins::call(class, 1, std::slice::from_ref(&pair[0]).as_ptr());
    assert!(!exc::pending());
    // The copy shares the saved buffer at the cursor's current position.
    assert_eq!(as_integer(iter::next_value(copied, NONE, false)), Some(20));
    assert_eq!(as_integer(iter::next_value(pair[1], NONE, false)), Some(10));
    assert!(!exc::pending());
}

/// A step on one cursor owns the shared source while it runs: a second
/// cursor (another thread, or a reentrant `next` from the source) must raise
/// instead of pulling the source concurrently.
#[test]
fn tee_rejects_a_concurrent_step_on_the_same_state() {
    exc::init();
    let cursors = super::call("tee", &[list_of(vec![int(1), int(2)])]);
    let cursors = value::as_tuple(cursors).expect("tee tuple");
    let cell = value::instance_attr(cursors[0], super::TEE_CELL_ATTR).expect("cursor cell");
    let state = super::tee_cell_slots(cell).expect("cell slots").0;
    let lock = super::tee_state_slots(state).expect("state slots").3;
    let lock_state = value::as_lock(lock).expect("tee lock");
    // Stand in for the cursor that is inside the source's `__next__`.
    assert!(lock_state.acquire(false), "test takes the shared step lock");
    assert_eq!(iter::next_value(cursors[1], NONE, false), NONE);
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    assert_eq!(message(), "cannot re-enter the tee iterator");
    assert!(lock_state.release());
    exc::clear();
    // Releasing the step lets the other cursor continue normally.
    assert_eq!(
        as_integer(iter::next_value(cursors[1], NONE, false)),
        Some(1)
    );
    assert!(!exc::pending());
}

/// The `test_itertools` `tee(repeat(None, 20_000_000))` path: one cursor pulls
/// the whole repeat stream while the trailing cursor replays it from the saved
/// buffer. A bounded copy keeps the test deterministic while still covering
/// the lead-pull / trailing-replay indexing exactly.
#[test]
fn tee_replays_a_long_repeat_through_the_saved_buffer() {
    exc::init();
    const COUNT: i64 = 20_000;
    let repeated = super::call("repeat", &[int(5), int(COUNT)]);
    let cursors = super::call("tee", &[repeated]);
    let cursors = value::as_tuple(cursors).expect("tee tuple");
    let (lead, trail) = (cursors[0], cursors[1]);
    // `any(...)` semantics: the lead cursor consumes the whole stream.
    for _ in 0..COUNT {
        assert_eq!(iter::next_value(lead, NONE, false), int(5));
    }
    let stop = int(-1);
    assert_eq!(iter::next_value(lead, stop, true), stop);
    // The trailing cursor is served entirely from the shared saved buffer.
    for _ in 0..COUNT {
        assert_eq!(iter::next_value(trail, NONE, false), int(5));
    }
    assert_eq!(iter::next_value(trail, stop, true), stop);
    assert!(!exc::pending());
}

/// `chain.from_iterable` over many *empty* inner iterables (the
/// `test_long_chain_of_empty_iterables` shape) must report exhaustion instead
/// of yielding or looping per empty source.
#[test]
fn chain_from_iterable_skips_many_empty_sources() {
    exc::init();
    let empty = value::tuple_new(Vec::new());
    let outer = list_of(vec![empty; 2_000]);
    let chained = super::call("chain.from_iterable", &[outer]);
    let stop = int(-1);
    assert_eq!(iter::next_value(chained, stop, true), stop);
    assert!(!exc::pending());
}

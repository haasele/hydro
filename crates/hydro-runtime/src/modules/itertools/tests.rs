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
        super::collect(v).unwrap_or_else(|_| value::list_new(Vec::new()))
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
    let result = super::collect(super::call("zip_longest", &[first, second])).expect("collect");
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
    let rows = as_list(super::collect(result).expect("collect")).expect("list result");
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
            as_list(super::collect(pairs).expect("collect"))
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
    let three = super::collect(super::call("repeat", &[value, int(3)])).unwrap();
    assert_eq!(integers(three), vec![7, 7, 7]);
    let none = super::collect(super::call("repeat", &[value, int(0)])).unwrap();
    assert_eq!(integers(none), Vec::<i64>::new());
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
        super::collect(list).unwrap_or_else(|_| value::list_new(Vec::new()))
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

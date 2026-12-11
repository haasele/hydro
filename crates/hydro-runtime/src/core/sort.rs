//! `list.sort()` and `sorted()`: CPython's in-place, stable ordering of a
//! list under a key function and/or `reverse=True`.
//!
//! CPython's `list_sort_impl` empties the list before running any callback
//! (key function, `__lt__`, `__del__`) and only publishes the sorted items
//! afterwards. That makes the receiver invisible to the callbacks, and every
//! operation that touches it leaves the "allocated" slot set, which is what
//! raises `ValueError("list modified during sort")` after a successful sort.
//! This module mirrors that protocol: the items are taken out of the list
//! (the empty payload now has capacity 0), callbacks run against the extracted
//! slice, and a receiver whose payload grew in the meantime (an append, an
//! insert, a slice assignment, ...) reports the mutation.
//!
//! `sorted()` builds a plain list copy first, exactly like
//! `PySequence_List` + `newlist.sort(...)`, so mutations of the *source*
//! iterable by the key function are not errors.

use crate::core::exc::{self, TYPE_ERROR, VALUE_ERROR};
use crate::core::ops;
use crate::heap;
use crate::value::{self, NONE};

/// Sorts `receiver` in place, raising CPython's errors for a mutating callback
/// and for incomparable elements. Returns `None` on success (and on failure,
/// with a pending exception).
pub(crate) fn list_sort(receiver: i64, key: i64, reverse: i64) -> i64 {
    // CPython makes the list empty before callbacks run. Taking the vector
    // leaves an empty payload whose capacity is zero, so any later list
    // operation has to allocate and becomes observable below.
    let saved = match value::list_items_mut(receiver) {
        Some(mut items) => std::mem::take(&mut *items),
        None => return exc::raise_with_message(TYPE_ERROR, "sort() receiver is not a list"),
    };
    // The callbacks allocate, and the values now live outside the list.
    let roots = heap::root_values(&saved);
    let result = run_sort(receiver, &saved, key, reverse);
    heap::release_roots(roots);
    result
}

/// `sorted(iterable, key, reverse)`: a new ascending (or descending) list.
pub(crate) fn sorted(iterable: i64, key: i64, reverse: i64) -> i64 {
    // CPython's `sorted` uses `PySequence_List`, then calls the copy's
    // `sort` method: the source is never sorted in place.
    let copy = value::list_new(Vec::new());
    let roots = heap::root_values(&[copy]);
    let iterator = crate::iter::iter_new(iterable);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if status == 0 {
            break;
        }
        if let Some(mut stored) = value::list_items_mut(copy) {
            stored.push(item);
            heap::write_barrier_edge(copy, item);
        }
    }
    let result = list_sort(copy, key, reverse);
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    copy
}

/// The sort proper, with the receiver already emptied.
fn run_sort(receiver: i64, saved: &[i64], key: i64, reverse: i64) -> i64 {
    // `keys` is `None` when the items compare themselves; otherwise it is a
    // heap list so the key results stay reachable during the comparisons.
    let keys = if key == NONE {
        NONE
    } else {
        value::list_new(Vec::new())
    };
    let roots = heap::root_values(&[keys]);
    let result = sort_rooted(receiver, saved, key, keys, reverse);
    heap::release_roots(roots);
    result
}

fn sort_rooted(receiver: i64, saved: &[i64], key: i64, keys: i64, reverse: i64) -> i64 {
    if key != NONE && !build_key_values(saved, key, keys) {
        // A key failure beats any mutation report; CPython restores the saved
        // items and propagates the key's exception. Its already-computed keys
        // are released while the list is still protected.
        discard_key_values(keys);
        write_items(receiver, saved);
        return NONE;
    }

    let order = match sort_indices(
        (0..saved.len()).collect(),
        keys,
        saved,
        value::truthy(reverse),
    ) {
        Ok(order) => order,
        Err(_) => {
            // A comparison raised. CPython releases the keys before restoring
            // the input; the pending error suppresses any mutation report.
            discard_key_values(keys);
            write_items(receiver, saved);
            return NONE;
        }
    };

    // CPython decrefs the key results before checking for mutations, so a
    // `__del__` that touches the receiver is still reported. Hydro has no
    // reference counting: drop the sort's key references and collect only
    // when that can run an observable finalizer (a full collection for every
    // keyed sort would be far too costly).
    if keys != NONE && keys_need_finalization(keys) {
        discard_key_values(keys);
        let roots = heap::root_values(&[receiver, key]);
        heap::collect();
        heap::release_roots(roots);
    }

    let sorted: Vec<i64> = order
        .into_iter()
        .filter_map(|index| saved.get(index).copied())
        .collect();
    // Any operation on the receiver since it was emptied grew its payload.
    let mutated = receiver_mutated(receiver);
    // CPython publishes the sorted items even when it reports the mutation,
    // discarding whatever the callbacks appended.
    write_items(receiver, &sorted);
    if mutated {
        return exc::raise_with_message(VALUE_ERROR, "list modified during sort");
    }
    NONE
}

/// Applies `key` once per element in source order into `keys`.
///
/// Kept in its own non-inlined frame deliberately: the collector scans native
/// stack slots conservatively, so a key value spilled by this loop would stay
/// reachable after [`discard_key_values`] and its `__del__` would not run in
/// time. Returning first unmaps this frame from the scan (it lies below the
/// caller's stack pointer), which is Hydro's equivalent of CPython's local
/// `keys` array going out of scope.
#[inline(never)]
fn build_key_values(saved: &[i64], key: i64, keys: i64) -> bool {
    for &item in saved {
        let produced = crate::builtins::call(key, 1, &item);
        if exc::pending() {
            return false;
        }
        if let Some(mut stored) = value::list_items_mut(keys) {
            stored.push(produced);
            heap::write_barrier_edge(keys, produced);
        }
    }
    true
}

/// Drops the sort's references to the key results.
///
/// The list object itself is still rooted by the caller; emptying it removes
/// the only strong edges the sort holds, mirroring CPython's `Py_DECREF` loop
/// over the keys array.
fn discard_key_values(keys: i64) {
    if let Some(mut stored) = value::list_items_mut(keys) {
        stored.clear();
    }
}

/// Whether releasing the key results can run a `__del__`.
///
/// Only finalization is observable when a reference is dropped; a collection
/// is therefore forced only when at least one key (or an element of a tuple or
/// other builtin container used as a key) is an instance whose class defines
/// `__del__`. Sorting with ordinary keys must stay allocation- and GC-free.
fn keys_need_finalization(keys: i64) -> bool {
    const MAX_DEPTH: u32 = 8;
    fn finalizable(value: i64, depth: u32) -> bool {
        if let Some(instance) = value::as_instance(value) {
            return value::class_lookup(instance.class, "__del__").is_some();
        }
        if depth == 0 {
            return false;
        }
        let depth = depth - 1;
        if let Some(items) = value::as_tuple(value) {
            return items.iter().any(|&item| finalizable(item, depth));
        }
        if let Some(items) = value::as_list(value) {
            return items.iter().any(|&item| finalizable(item, depth));
        }
        if let Some(items) = value::as_set(value) {
            return items.iter().any(|&item| finalizable(item, depth));
        }
        if let Some(entries) = value::as_dict(value) {
            return entries
                .iter()
                .any(|&(key, item)| finalizable(key, depth) || finalizable(item, depth));
        }
        false
    }
    match value::as_list(keys) {
        Some(items) => items.iter().any(|&item| finalizable(item, MAX_DEPTH)),
        None => false,
    }
}

/// Replaces the list's contents with `items`.
fn write_items(list: i64, items: &[i64]) {
    if let Some(mut stored) = value::list_items_mut(list) {
        stored.clear();
        for &item in items {
            stored.push(item);
            heap::write_barrier_edge(list, item);
        }
    }
}

/// Whether a callback touched the receiver after it was emptied.
///
/// The emptied payload is a fresh `Vec` (capacity 0). Appending, inserting or
/// assigning a slice all reserve capacity, and clearing a list keeps the
/// capacity, so `append` followed by `pop` is still a mutation - exactly the
/// case CPython's `allocated != -1` check catches.
fn receiver_mutated(list: i64) -> bool {
    match value::list_items_mut(list) {
        Some(items) => !items.is_empty() || items.capacity() != 0,
        None => false,
    }
}

/// Reads the comparison operand at `index`: the key when `keys` is a list, the
/// element itself otherwise.
fn key_at(keys: i64, items: &[i64], index: usize) -> i64 {
    if keys == NONE {
        items.get(index).copied().unwrap_or(NONE)
    } else {
        value::as_list(keys)
            .and_then(|stored| stored.get(index).copied())
            .unwrap_or(NONE)
    }
}

/// Stable merge sort of element indices ordered by their keys.
///
/// The keys stay rooted by the caller, so comparisons may allocate freely. A
/// pending comparison error stops the sort and returns the pending value.
fn sort_indices(
    mut indices: Vec<usize>,
    keys: i64,
    items: &[i64],
    descending: bool,
) -> Result<Vec<usize>, i64> {
    let len = indices.len();
    if len <= 1 {
        return Ok(indices);
    }
    let right_half = indices.split_off(len / 2);
    let left = sort_indices(indices, keys, items, descending)?;
    let right = sort_indices(right_half, keys, items, descending)?;
    let mut merged = Vec::with_capacity(len);
    let (mut i, mut j) = (0usize, 0usize);
    while i < left.len() && j < right.len() {
        // Only a strict `<` moves the right element ahead of the left one, so
        // equal keys keep their source order in both directions.
        let (a, b) = if descending {
            (key_at(keys, items, left[i]), key_at(keys, items, right[j]))
        } else {
            (key_at(keys, items, right[j]), key_at(keys, items, left[i]))
        };
        let verdict = ops::binop(ops::OP_LT, a, b);
        if exc::pending() {
            return Err(verdict);
        }
        if value::truthy(verdict) {
            merged.push(right[j]);
            j += 1;
        } else {
            merged.push(left[i]);
            i += 1;
        }
    }
    merged.extend_from_slice(&left[i..]);
    merged.extend_from_slice(&right[j..]);
    Ok(merged)
}

/// One rich-comparison dunder on the native `int` type, reached either through
/// the type (`int.__lt__(a, b)`) or an instance (`(1).__lt__(b)`).
///
/// CPython's slot wrapper applies *int's* comparison to the operands, ignoring
/// a subclass's own `__lt__`; that matters for sort callbacks such as
/// test_sort's `WackyComparator`, which delegates to `int.__lt__` from inside
/// its override. Non-integer operands answer `NotImplemented`, as the real
/// descriptor does, so floats and strings are left to their own reflected
/// methods.
pub(crate) fn int_comparison_descriptor(
    name: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if !keywords.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() takes no keyword arguments"),
        );
    }
    let Some((&left, rest)) = args.split_first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("descriptor '{name}' of 'int' object needs an argument"),
        );
    };
    int_comparison(name, left, rest)
}

/// The same dunder with the receiver already separated (`(1).__lt__(b)`).
pub(crate) fn int_comparison_instance(
    name: &str,
    receiver: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if !keywords.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() takes no keyword arguments"),
        );
    }
    int_comparison(name, receiver, args)
}

fn int_comparison(name: &str, left: i64, rest: &[i64]) -> i64 {
    let Some(&right) = rest.first() else {
        return exc::raise_with_message(TYPE_ERROR, "expected 1 argument, got 0");
    };
    if rest.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("expected 1 argument, got {}", rest.len()),
        );
    }
    let op = match name {
        "__lt__" => ops::OP_LT,
        "__le__" => ops::OP_LE,
        "__gt__" => ops::OP_GT,
        "__ge__" => ops::OP_GE,
        "__eq__" => ops::OP_EQ,
        "__ne__" => ops::OP_NE,
        _ => return exc::raise_with_message(TYPE_ERROR, "unknown int comparison"),
    };
    // An int subclass instance carries its value as a payload; compare that
    // value directly instead of redispatching to the subclass's own method.
    let left = value::scalar_payload(left).unwrap_or(left);
    let right = value::scalar_payload(right).unwrap_or(right);
    if !is_int_operand(left) || !is_int_operand(right) {
        return value::NOT_IMPLEMENTED;
    }
    ops::binop(op, left, right)
}

fn is_int_operand(operand: i64) -> bool {
    value::as_integer(operand).is_some() || value::is_bigint(operand)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::exc::RUNTIME_ERROR;
    use crate::value::{FALSE, TRUE};
    use std::cell::Cell;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn integers(v: i64) -> Vec<i64> {
        value::as_list(v)
            .expect("list")
            .iter()
            .map(|&item| value::as_integer(item).expect("integer element"))
            .collect()
    }

    fn pending_message() -> String {
        value::to_string(exc::pending_value())
    }

    thread_local! {
        /// The list a native callback mutates, mirroring the closures used by
        /// test_sort's mutation tests.
        static TARGET: Cell<i64> = const { Cell::new(NONE) };
    }

    fn set_target(list: i64) {
        TARGET.with(|target| target.set(list));
    }

    fn append_to_target() {
        TARGET.with(|target| {
            if let Some(mut items) = value::list_items_mut(target.get()) {
                items.push(TRUE);
            }
        });
    }

    extern "C" fn appending_lt(_argv: *const i64) -> i64 {
        append_to_target();
        FALSE
    }

    extern "C" fn appending_key(argv: *const i64) -> i64 {
        // SAFETY: the call contract passes one live argument.
        let item = unsafe { *argv };
        append_to_target();
        item
    }

    extern "C" fn raising_key(_argv: *const i64) -> i64 {
        exc::raise_with_message(RUNTIME_ERROR, "boom")
    }

    extern "C" fn append_then_pop_key(argv: *const i64) -> i64 {
        // SAFETY: the call contract passes one live argument.
        let item = unsafe { *argv };
        TARGET.with(|target| {
            if let Some(mut items) = value::list_items_mut(target.get()) {
                // Net zero contents, but the payload allocated, which is
                // exactly CPython's `allocated != -1` signal.
                items.push(TRUE);
                items.pop();
            }
        });
        item
    }

    thread_local! {
        /// The class whose instances the key callback returns.
        static FINALIZER_CLASS: Cell<i64> = const { Cell::new(NONE) };
    }

    extern "C" fn finalizer_key(_argv: *const i64) -> i64 {
        value::instance_new(FINALIZER_CLASS.with(Cell::get))
    }

    extern "C" fn finalizing_del(_argv: *const i64) -> i64 {
        append_to_target();
        NONE
    }

    extern "C" fn finalizer_lt(_argv: *const i64) -> i64 {
        FALSE
    }

    extern "C" fn identity_call(argv: *const i64) -> i64 {
        // SAFETY: `__call__(self, value)` passes two live arguments.
        unsafe { *argv.add(1) }
    }

    /// test_sort's `test_bug453523`: a `__lt__` that grows the list must be
    /// reported and the sorted items published.
    #[test]
    fn sort_detects_mutation_from_a_comparison() {
        exc::init();
        let class = value::class_new(
            "Mutator".to_string(),
            NONE,
            vec![(
                "__lt__".to_string(),
                value::function_new(appending_lt as *const () as usize, 2, "__lt__".to_string()),
            )],
        );
        let items: Vec<i64> = (0..3).map(|_| value::instance_new(class)).collect();
        let list = value::list_new(items);
        set_target(list);

        assert_eq!(list_sort(list, NONE, NONE), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "list modified during sort");
        // The callback's appended value is discarded; the sorted items remain.
        assert_eq!(value::as_list(list).map(|items| items.len()), Some(3));
    }

    /// test_sort's `test_key_with_mutation`: a key that deletes and reassigns
    /// the list is reported after the sort finishes.
    #[test]
    fn sort_detects_mutation_from_a_key_function() {
        exc::init();
        let list = value::list_new(vec![int(3), int(1), int(2)]);
        set_target(list);
        let key = value::function_new(appending_key as *const () as usize, 1, "key".to_string());

        assert_eq!(list_sort(list, key, NONE), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "list modified during sort");
        assert_eq!(integers(list), vec![1, 2, 3]);
    }

    /// test_sort's `test_undetected_mutation`: an append immediately undone by
    /// a pop still counts as a mutation.
    #[test]
    fn sort_detects_net_zero_mutation_from_a_key_function() {
        exc::init();
        let list = value::list_new(vec![int(2), int(1)]);
        set_target(list);
        let key = value::function_new(
            append_then_pop_key as *const () as usize,
            1,
            "key".to_string(),
        );

        assert_eq!(list_sort(list, key, NONE), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "list modified during sort");
        assert_eq!(integers(list), vec![1, 2]);
    }

    /// test_sort's `test_key_with_mutating_del`: the sort's key results are
    /// released while the receiver is still empty, so a `__del__` that grows
    /// the list is reported like any other mutation.
    #[test]
    fn sort_detects_mutation_from_a_key_finalizer() {
        exc::init();
        let class = value::class_new(
            "SortKiller".to_string(),
            NONE,
            vec![
                (
                    "__del__".to_string(),
                    value::function_new(
                        finalizing_del as *const () as usize,
                        1,
                        "__del__".to_string(),
                    ),
                ),
                // The key objects must be orderable so the sort reaches key
                // release/collection instead of failing in the comparison.
                (
                    "__lt__".to_string(),
                    value::function_new(
                        finalizer_lt as *const () as usize,
                        2,
                        "__lt__".to_string(),
                    ),
                ),
            ],
        );
        FINALIZER_CLASS.with(|cell| cell.set(class));
        let class_root = crate::heap::root_values(&[class]);

        let list = value::list_new(vec![int(3), int(1), int(2)]);
        set_target(list);
        let key = value::function_new(finalizer_key as *const () as usize, 1, "key".to_string());

        assert_eq!(list_sort(list, key, NONE), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "list modified during sort");
        // The finalizer's appended value is discarded; CPython does not
        // specify the order of an aborted sort, only that the error is raised.
        assert_eq!(integers(list).len(), 3);

        set_target(NONE);
        FINALIZER_CLASS.with(|cell| cell.set(NONE));
        crate::heap::release_roots(class_root);
    }

    /// test_sort's `test_key_with_exception`: a raising key leaves the list as
    /// it was and propagates the original exception (no mutation report).
    #[test]
    fn sort_restores_the_input_when_the_key_raises() {
        exc::init();
        let list = value::list_new(vec![int(3), int(1), int(2)]);
        let key = value::function_new(raising_key as *const () as usize, 1, "key".to_string());

        assert_eq!(list_sort(list, key, NONE), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        assert_eq!(pending_message(), "boom");
        assert_eq!(integers(list), vec![3, 1, 2]);
    }

    /// A callable instance (the shape of `functools.cmp_to_key`'s wrapper) is
    /// a valid key; it must be invoked instead of rejected as non-callable.
    #[test]
    fn sorted_accepts_a_callable_instance_as_key() {
        exc::init();
        let class = value::class_new(
            "Key".to_string(),
            NONE,
            vec![(
                "__call__".to_string(),
                value::function_new(
                    identity_call as *const () as usize,
                    2,
                    "__call__".to_string(),
                ),
            )],
        );
        let key = value::instance_new(class);
        let list = value::list_new(vec![int(2), int(1)]);

        let result = sorted(list, key, NONE);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(integers(result), vec![1, 2]);
        // `sorted` sorts a copy, leaving the source untouched.
        assert_eq!(integers(list), vec![2, 1]);
    }

    /// `sorted` sorts the copy, so a key that mutates the source list is not a
    /// "modified during sort" error (there is no empty source list to grow).
    #[test]
    fn sorted_does_not_report_source_mutations() {
        exc::init();
        let list = value::list_new(vec![int(3), int(1)]);
        set_target(list);
        let key = value::function_new(appending_key as *const () as usize, 1, "key".to_string());

        let result = sorted(list, key, NONE);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(integers(result), vec![1, 3]);
        // The key ran on the source's elements and appended to it.
        assert_eq!(value::as_list(list).map(|items| items.len()), Some(4));
    }

    /// test_sort's `test_unsafe_object_compare` reaches `int.__lt__` from a
    /// subclass override; the descriptor must use int's own comparison and
    /// leave non-integer operands to the other type.
    #[test]
    fn int_comparison_dunders_use_int_semantics() {
        exc::init();
        assert_eq!(
            int_comparison_descriptor("__lt__", &[int(1), int(2)], &[]),
            TRUE
        );
        assert_eq!(
            int_comparison_descriptor("__lt__", &[int(2), int(1)], &[]),
            FALSE
        );
        assert_eq!(
            int_comparison_descriptor("__lt__", &[int(1), value::float_new(2.0)], &[]),
            value::NOT_IMPLEMENTED
        );
        assert_eq!(
            int_comparison_descriptor("__lt__", &[int(1), value::str_from_bytes(b"a")], &[]),
            value::NOT_IMPLEMENTED
        );

        // The same descriptor is reachable through the type spelling.
        exc::init();
        let int_type = value::builtin_function_new(hydro_ir::Builtin::Int);
        let method = crate::methods::getattr(int_type, b"__lt__".as_ptr(), 6);
        assert!(!exc::pending(), "{}", pending_message());
        let operands = [int(1), int(2)];
        assert_eq!(crate::builtins::call(method, 2, operands.as_ptr()), TRUE);

        // And through an instance.
        exc::init();
        let method = crate::methods::getattr(int(1), b"__lt__".as_ptr(), 6);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(crate::builtins::call(method, 1, [int(2)].as_ptr()), TRUE);
    }
}

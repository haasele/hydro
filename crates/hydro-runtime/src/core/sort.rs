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

use std::cmp::Ordering;

use num_bigint::Sign;
use num_traits::ToPrimitive;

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
    if let Some(items) = plain_list_items(iterable) {
        // An exact builtin list needs no iterator protocol: copy its items
        // directly, mirroring `PySequence_List`'s list fast path.
        if let Some(mut stored) = value::list_items_mut(copy) {
            stored.extend_from_slice(items);
        }
        for &item in items {
            heap::write_barrier_edge(copy, item);
        }
    } else {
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

    let descending = value::truthy(reverse);
    if exc::pending() && saved.len() > 1 {
        // Mirrors a comparison failing after a raising `bool(reverse)`: the
        // input is restored and the original error wins.
        discard_key_values(keys);
        write_items(receiver, saved);
        return NONE;
    }

    let sorted: Vec<i64> = if keys == NONE
        && saved.len() > 1
        && saved
            .iter()
            .all(|&item| value::as_plain_float(item).is_some())
    {
        // Plain-float no-key sort: compare native `f64` values with Python's
        // `<` semantics (no total order; NaN compares false either way),
        // carrying the original objects so identity and stability survive.
        sort_plain_floats(saved, descending)
    } else {
        let key_items: &[i64] = if keys == NONE {
            saved
        } else {
            value::as_list(keys).unwrap_or(&[])
        };
        let mut order: Vec<usize> = (0..saved.len()).collect();
        if let Some(prepared) = PreparedKeys::build(key_items, saved.len()) {
            sort_prepared_indices(&mut order, &prepared, descending);
        } else if sort_indices(&mut order, key_items, descending).is_err() {
            // A comparison raised. CPython releases the keys before restoring
            // the input; the pending error suppresses any mutation report.
            discard_key_values(keys);
            write_items(receiver, saved);
            return NONE;
        }
        order
            .into_iter()
            .filter_map(|index| saved.get(index).copied())
            .collect()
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

/// Reads the comparison operand at `index`: the key when `keys` is a slice of
/// key values, the element itself otherwise.
#[inline]
fn key_at(keys: &[i64], index: usize) -> i64 {
    keys.get(index).copied().unwrap_or(NONE)
}

/// A tagged value's plain builtin kind for the allocation-free comparison
/// fast paths. Only exact builtin kinds qualify; subclass instances (whose
/// dunders may be overridden) classify as `PK_OTHER` and take the full
/// rich-comparison protocol.
const PK_OTHER: u8 = 0;
const PK_INT: u8 = 1;
const PK_FLOAT: u8 = 2;
const PK_STR: u8 = 3;
const PK_TUPLE: u8 = 4;

#[inline]
fn plain_kind(v: i64) -> u8 {
    if value::is_int(v) || v == value::TRUE || v == value::FALSE {
        return PK_INT;
    }
    if value::is_heap(v) {
        if let Some(obj) = unsafe { value::as_obj(v) } {
            return match obj.kind {
                value::KIND_BIGINT => PK_INT,
                value::KIND_FLOAT => PK_FLOAT,
                value::KIND_STR => PK_STR,
                value::KIND_TUPLE => PK_TUPLE,
                _ => PK_OTHER,
            };
        }
    }
    PK_OTHER
}

#[inline]
fn plain_int_i64(v: i64) -> Option<i64> {
    if value::is_int(v) {
        Some(v >> 3)
    } else if v == value::TRUE {
        Some(1)
    } else if v == value::FALSE {
        Some(0)
    } else {
        None
    }
}

/// Exact ordering for two plain integers (immediates, booleans or BigInts).
fn cmp_plain_ints(a: i64, b: i64) -> Ordering {
    if let (Some(x), Some(y)) = (plain_int_i64(a), plain_int_i64(b)) {
        return x.cmp(&y);
    }
    match (value::as_bigint(a), value::as_bigint(b)) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(x), None) => {
            let y = plain_int_i64(b).unwrap_or(0);
            match x.to_i64() {
                Some(x) => x.cmp(&y),
                None if x.sign() == Sign::Minus => Ordering::Less,
                None => Ordering::Greater,
            }
        }
        (None, Some(y)) => {
            let x = plain_int_i64(a).unwrap_or(0);
            match y.to_i64() {
                Some(y) => x.cmp(&y),
                None if y.sign() == Sign::Minus => Ordering::Greater,
                None => Ordering::Less,
            }
        }
        (None, None) => Ordering::Equal,
    }
}

/// Borrows a plain tuple's payload (excluding tuple subclass instances).
fn plain_tuple_items(v: i64) -> Option<&'static [i64]> {
    if !value::is_heap(v) {
        return None;
    }
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_TUPLE {
        return None;
    }
    // SAFETY: a plain tuple's payload is an immutable `Vec<i64>`.
    Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() })
}

/// Borrows an exact plain list's payload (excluding list subclass instances).
fn plain_list_items(v: i64) -> Option<&'static [i64]> {
    if !value::is_heap(v) {
        return None;
    }
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_LIST {
        return None;
    }
    // SAFETY: a plain list's payload is a `Vec<i64>`.
    Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() })
}

/// Maximum nesting of the plain-tuple fast comparator before handing the
/// comparison to the full protocol (which enforces CPython's recursion guard).
const MAX_FAST_TUPLE_DEPTH: u32 = 16;

/// Native ordering of plain builtins, or `None` when the pair must use the
/// full rich-comparison protocol (mixed types, NaN, subclass instances, any
/// type with overrides or unsupported kinds).
fn fast_cmp(a: i64, b: i64) -> Option<Ordering> {
    fast_cmp_depth(a, b, 0)
}

fn fast_cmp_depth(a: i64, b: i64, depth: u32) -> Option<Ordering> {
    if value::is_int(a) && value::is_int(b) {
        return Some((a >> 3).cmp(&(b >> 3)));
    }
    match (plain_kind(a), plain_kind(b)) {
        (PK_INT, PK_INT) => Some(cmp_plain_ints(a, b)),
        (PK_FLOAT, PK_FLOAT) => {
            let x = value::as_plain_float(a)?;
            let y = value::as_plain_float(b)?;
            if x.is_nan() || y.is_nan() {
                return None;
            }
            x.partial_cmp(&y)
        }
        (PK_STR, PK_STR) => {
            let x = value::plain_str_view(a)?;
            let y = value::plain_str_view(b)?;
            Some(x.bytes.cmp(y.bytes))
        }
        (PK_TUPLE, PK_TUPLE) => {
            if depth >= MAX_FAST_TUPLE_DEPTH {
                return None;
            }
            let x = plain_tuple_items(a)?;
            let y = plain_tuple_items(b)?;
            let common = x.len().min(y.len());
            for index in 0..common {
                let ordering = fast_cmp_depth(x[index], y[index], depth + 1)?;
                if ordering != Ordering::Equal {
                    return Some(ordering);
                }
            }
            Some(x.len().cmp(&y.len()))
        }
        _ => None,
    }
}

/// Strict Python `<` for one merge step, using the native fast path when the
/// operands are plain builtins and the rich protocol otherwise. `Err(())`
/// means a comparison raised and the pending exception is set.
fn less_key(a: i64, b: i64) -> Result<bool, ()> {
    if exc::pending() {
        return Err(());
    }
    if let Some(ordering) = fast_cmp(a, b) {
        return Ok(ordering == Ordering::Less);
    }
    let verdict = ops::binop(ops::OP_LT, a, b);
    if exc::pending() {
        return Err(());
    }
    Ok(value::truthy(verdict))
}

#[derive(Clone, Copy)]
struct FloatSortItem {
    key: f64,
    item: i64,
}

/// Stable bottom-up merge sort of a list whose items are all plain
/// `KIND_FLOAT`, using native `f64` `<` comparisons. One auxiliary buffer is
/// allocated and reused across the merge passes.
///
/// A NaN compares false with `<` in both directions, so the merge split shape
/// decides its position. CPython's recursive split-half merge (split at
/// `len / 2`) places NaNs the same way, while the bottom-up passes do not;
/// lists containing a NaN therefore use that recursive merge instead.
fn sort_plain_floats(saved: &[i64], descending: bool) -> Vec<i64> {
    let mut src: Vec<FloatSortItem> = Vec::with_capacity(saved.len());
    for &item in saved {
        let key = value::as_plain_float(item).unwrap_or(0.0);
        src.push(FloatSortItem { key, item });
    }
    let n = src.len();
    if n <= 1 {
        return src.into_iter().map(|entry| entry.item).collect();
    }
    if src.iter().any(|entry| entry.key.is_nan()) {
        let mut buf = src.clone();
        merge_sort_floats_with_nan(&mut src, &mut buf, descending);
        return src.into_iter().map(|entry| entry.item).collect();
    }
    let mut dst = src.clone();
    let mut width = 1usize;
    let mut in_src = true;
    while width < n {
        if in_src {
            merge_float_pass(&src, &mut dst, width, descending);
        } else {
            merge_float_pass(&dst, &mut src, width, descending);
        }
        in_src = !in_src;
        width = width.saturating_mul(2);
    }
    if in_src {
        src.into_iter().map(|entry| entry.item).collect()
    } else {
        dst.into_iter().map(|entry| entry.item).collect()
    }
}
/// Stable recursive split-half merge sort preserving CPython's ordering for
/// NaN values. Comparisons use strict native `f64` `<`; `buf` is the sole
/// scratch buffer.
fn merge_sort_floats_with_nan(
    items: &mut [FloatSortItem],
    buf: &mut [FloatSortItem],
    descending: bool,
) {
    let n = items.len();
    if n <= 1 {
        return;
    }
    let mid = n / 2;
    merge_sort_floats_with_nan(&mut items[..mid], &mut buf[..mid], descending);
    merge_sort_floats_with_nan(&mut items[mid..], &mut buf[mid..], descending);
    let (mut left, mut right, mut out) = (0usize, mid, 0usize);
    while left < mid && right < n {
        // Like the bottom-up merge, only a strict `<` moves the right run
        // ahead of the left, keeping equal values (and NaN) stable.
        let take_right = if descending {
            items[left].key < items[right].key
        } else {
            items[right].key < items[left].key
        };
        if take_right {
            buf[out] = items[right];
            right += 1;
        } else {
            buf[out] = items[left];
            left += 1;
        }
        out += 1;
    }
    while left < mid {
        buf[out] = items[left];
        left += 1;
        out += 1;
    }
    while right < n {
        buf[out] = items[right];
        right += 1;
        out += 1;
    }
    items.copy_from_slice(&buf[..n]);
}

fn merge_float_pass(
    src: &[FloatSortItem],
    dst: &mut [FloatSortItem],
    width: usize,
    descending: bool,
) {
    let n = src.len();
    let mut lo = 0usize;
    while lo < n {
        let mid = lo.saturating_add(width).min(n);
        let hi = lo.saturating_add(width.saturating_mul(2)).min(n);
        if mid >= hi {
            dst[lo..hi].copy_from_slice(&src[lo..hi]);
        } else {
            let (mut left, mut right, mut out) = (lo, mid, lo);
            while left < mid && right < hi {
                // Only a strict `<` takes the right run's element ahead, so
                // equal keys (and NaN, whose `<` is false) stay stable.
                let take_right = if descending {
                    src[left].key < src[right].key
                } else {
                    src[right].key < src[left].key
                };
                if take_right {
                    dst[out] = src[right];
                    right += 1;
                } else {
                    dst[out] = src[left];
                    left += 1;
                }
                out += 1;
            }
            while left < mid {
                dst[out] = src[left];
                left += 1;
                out += 1;
            }
            while right < hi {
                dst[out] = src[right];
                right += 1;
                out += 1;
            }
        }
        lo = hi;
    }
}

/// Maximum tuple arity that gets flat prepared key columns. Wider tuples and
/// nested tuples stay on the generic comparison path.
const MAX_PREPARED_TUPLE_ARITY: usize = 8;

#[derive(Clone, Copy)]
enum PreparedColumnKind {
    Int,
    Float,
    Str,
}

/// One flat, homogeneous key column. Strings borrow the immutable bytes of
/// the rooted plain `str` objects, so merging never reaches into the heap.
enum KeyColumn {
    Int(Vec<i64>),
    Float(Vec<f64>),
    Str(Vec<&'static [u8]>),
}

/// Flat key columns prepared once per sort, before any comparison runs.
struct PreparedKeys {
    columns: Vec<KeyColumn>,
}

/// Exact integer that fits the native `i64` column (immediates, booleans and
/// small `BigInt`s). Larger `BigInt`s make preparation fall back.
#[inline]
fn prepared_int_value(v: i64) -> Option<i64> {
    if let Some(value) = plain_int_i64(v) {
        Some(value)
    } else {
        value::as_bigint(v).and_then(|n| n.to_i64())
    }
}

#[inline]
fn prepared_float_value(v: i64) -> Option<f64> {
    let number = value::as_plain_float(v)?;
    if number.is_nan() {
        None
    } else {
        Some(number)
    }
}

#[inline]
fn prepared_str_bytes(v: i64) -> Option<&'static [u8]> {
    Some(value::plain_str_view(v)?.bytes)
}

#[inline]
fn prepared_scalar_kind(v: i64) -> Option<PreparedColumnKind> {
    match plain_kind(v) {
        PK_INT => Some(PreparedColumnKind::Int),
        PK_FLOAT => Some(PreparedColumnKind::Float),
        PK_STR => Some(PreparedColumnKind::Str),
        _ => None,
    }
}

impl PreparedKeys {
    /// Builds flat columns when every key has a uniform supported shape.
    /// Returns `None` for any mixed kind, NaN, subclass instance, nested tuple,
    /// differing tuple arity, oversized BigInt or other unsupported value, so
    /// the caller keeps the exact generic comparison protocol.
    fn build(items: &[i64], expected_len: usize) -> Option<Self> {
        if expected_len <= 1 || items.len() != expected_len {
            return None;
        }
        let first_kind = plain_kind(items[0]);
        match first_kind {
            PK_INT | PK_FLOAT | PK_STR => Self::build_scalar(items, first_kind),
            PK_TUPLE => Self::build_tuples(items),
            _ => None,
        }
    }

    fn build_scalar(items: &[i64], first_kind: u8) -> Option<Self> {
        let capacity = items.len();
        match first_kind {
            PK_INT => {
                let mut column = Vec::with_capacity(capacity);
                for &item in items {
                    if plain_kind(item) != PK_INT {
                        return None;
                    }
                    column.push(prepared_int_value(item)?);
                }
                Some(PreparedKeys {
                    columns: vec![KeyColumn::Int(column)],
                })
            }
            PK_FLOAT => {
                let mut column = Vec::with_capacity(capacity);
                for &item in items {
                    if plain_kind(item) != PK_FLOAT {
                        return None;
                    }
                    column.push(prepared_float_value(item)?);
                }
                Some(PreparedKeys {
                    columns: vec![KeyColumn::Float(column)],
                })
            }
            PK_STR => {
                let mut column = Vec::with_capacity(capacity);
                for &item in items {
                    if plain_kind(item) != PK_STR {
                        return None;
                    }
                    column.push(prepared_str_bytes(item)?);
                }
                Some(PreparedKeys {
                    columns: vec![KeyColumn::Str(column)],
                })
            }
            _ => None,
        }
    }

    fn build_tuples(items: &[i64]) -> Option<Self> {
        let first = plain_tuple_items(items[0])?;
        let arity = first.len();
        if arity > MAX_PREPARED_TUPLE_ARITY {
            return None;
        }
        // Every item must be a plain tuple of the same arity, even when the
        // arity is zero (no column loop below would inspect them).
        for &item in items {
            let tuple = plain_tuple_items(item)?;
            if tuple.len() != arity {
                return None;
            }
        }
        let mut columns = Vec::with_capacity(arity);
        for position in 0..arity {
            let kind = prepared_scalar_kind(first[position])?;
            let capacity = items.len();
            match kind {
                PreparedColumnKind::Int => {
                    let mut column = Vec::with_capacity(capacity);
                    for &item in items {
                        let tuple = plain_tuple_items(item)?;
                        if tuple.len() != arity {
                            return None;
                        }
                        let component = tuple[position];
                        if plain_kind(component) != PK_INT {
                            return None;
                        }
                        column.push(prepared_int_value(component)?);
                    }
                    columns.push(KeyColumn::Int(column));
                }
                PreparedColumnKind::Float => {
                    let mut column = Vec::with_capacity(capacity);
                    for &item in items {
                        let tuple = plain_tuple_items(item)?;
                        if tuple.len() != arity {
                            return None;
                        }
                        let component = tuple[position];
                        if plain_kind(component) != PK_FLOAT {
                            return None;
                        }
                        column.push(prepared_float_value(component)?);
                    }
                    columns.push(KeyColumn::Float(column));
                }
                PreparedColumnKind::Str => {
                    let mut column = Vec::with_capacity(capacity);
                    for &item in items {
                        let tuple = plain_tuple_items(item)?;
                        if tuple.len() != arity {
                            return None;
                        }
                        let component = tuple[position];
                        if plain_kind(component) != PK_STR {
                            return None;
                        }
                        column.push(prepared_str_bytes(component)?);
                    }
                    columns.push(KeyColumn::Str(column));
                }
            }
        }
        Some(PreparedKeys { columns })
    }

    #[inline(always)]
    fn compare(&self, a: usize, b: usize) -> Ordering {
        let columns = &self.columns;
        match columns.len() {
            0 => Ordering::Equal,
            1 => column_cmp(&columns[0], a, b),
            2 => {
                let first = column_cmp(&columns[0], a, b);
                if first != Ordering::Equal {
                    first
                } else {
                    column_cmp(&columns[1], a, b)
                }
            }
            _ => {
                for column in columns {
                    let ordering = column_cmp(column, a, b);
                    if ordering != Ordering::Equal {
                        return ordering;
                    }
                }
                Ordering::Equal
            }
        }
    }

    #[inline(always)]
    fn less(&self, a: usize, b: usize) -> bool {
        self.compare(a, b) == Ordering::Less
    }
}

#[inline(always)]
fn column_cmp(column: &KeyColumn, a: usize, b: usize) -> Ordering {
    match column {
        KeyColumn::Int(values) => values[a].cmp(&values[b]),
        KeyColumn::Float(values) => {
            let x = values[a];
            let y = values[b];
            // NaN was rejected during preparation, so `<`/`>` fully orders
            // the values and `-0.0 == 0.0` compares equal.
            if x < y {
                Ordering::Less
            } else if x > y {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        KeyColumn::Str(values) => values[a].cmp(values[b]),
    }
}

/// Stable bottom-up merge sort of element indices using flat prepared keys.
fn sort_prepared_indices(order: &mut [usize], keys: &PreparedKeys, descending: bool) {
    let n = order.len();
    if n <= 1 {
        return;
    }
    let mut scratch = vec![0usize; n];
    let mut width = 1usize;
    let mut in_order = true;
    while width < n {
        if in_order {
            merge_prepared_pass(order, &mut scratch[..], width, keys, descending);
        } else {
            merge_prepared_pass(&scratch[..], order, width, keys, descending);
        }
        in_order = !in_order;
        width = width.saturating_mul(2);
    }
    if !in_order {
        order.copy_from_slice(&scratch);
    }
}

fn merge_prepared_pass(
    src: &[usize],
    dst: &mut [usize],
    width: usize,
    keys: &PreparedKeys,
    descending: bool,
) {
    let n = src.len();
    let mut lo = 0usize;
    while lo < n {
        let mid = lo.saturating_add(width).min(n);
        let hi = lo.saturating_add(width.saturating_mul(2)).min(n);
        if mid >= hi {
            dst[lo..hi].copy_from_slice(&src[lo..hi]);
        } else {
            let (mut left, mut right, mut out) = (lo, mid, lo);
            while left < mid && right < hi {
                let left_item = src[left];
                let right_item = src[right];
                // Same strict `<` rule as the generic pass: only a strict less
                // takes the right run first, preserving stability in both
                // directions for equal keys.
                let take_right = if descending {
                    keys.less(left_item, right_item)
                } else {
                    keys.less(right_item, left_item)
                };
                if take_right {
                    dst[out] = right_item;
                    right += 1;
                } else {
                    dst[out] = left_item;
                    left += 1;
                }
                out += 1;
            }
            while left < mid {
                dst[out] = src[left];
                left += 1;
                out += 1;
            }
            while right < hi {
                dst[out] = src[right];
                right += 1;
                out += 1;
            }
        }
        lo = hi;
    }
}

/// Stable bottom-up merge sort of element indices ordered by their keys,
/// reusing one auxiliary buffer across every pass.
///
/// The keys stay rooted by the caller, so comparisons may allocate freely. A
/// pending comparison error stops the sort with `Err(())`.
fn sort_indices(order: &mut [usize], keys: &[i64], descending: bool) -> Result<(), ()> {
    let n = order.len();
    if n <= 1 {
        return Ok(());
    }
    let mut scratch = vec![0usize; n];
    let mut width = 1usize;
    let mut in_order = true;
    while width < n {
        if in_order {
            merge_index_pass(order, &mut scratch[..], width, keys, descending)?;
        } else {
            merge_index_pass(&scratch[..], order, width, keys, descending)?;
        }
        in_order = !in_order;
        width = width.saturating_mul(2);
    }
    if !in_order {
        order.copy_from_slice(&scratch);
    }
    Ok(())
}

fn merge_index_pass(
    src: &[usize],
    dst: &mut [usize],
    width: usize,
    keys: &[i64],
    descending: bool,
) -> Result<(), ()> {
    let n = src.len();
    let mut lo = 0usize;
    while lo < n {
        let mid = lo.saturating_add(width).min(n);
        let hi = lo.saturating_add(width.saturating_mul(2)).min(n);
        if mid >= hi {
            dst[lo..hi].copy_from_slice(&src[lo..hi]);
        } else {
            let (mut left, mut right, mut out) = (lo, mid, lo);
            while left < mid && right < hi {
                let left_item = src[left];
                let right_item = src[right];
                let left_key = key_at(keys, left_item);
                let right_key = key_at(keys, right_item);
                // Only a strict `<` moves the right element ahead of the left
                // one, so equal keys keep their source order in both
                // directions.
                let take_right = if descending {
                    less_key(left_key, right_key)?
                } else {
                    less_key(right_key, left_key)?
                };
                if take_right {
                    dst[out] = right_item;
                    right += 1;
                } else {
                    dst[out] = left_item;
                    left += 1;
                }
                out += 1;
            }
            while left < mid {
                dst[out] = src[left];
                left += 1;
                out += 1;
            }
            while right < hi {
                dst[out] = src[right];
                right += 1;
                out += 1;
            }
        }
        lo = hi;
    }
    Ok(())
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

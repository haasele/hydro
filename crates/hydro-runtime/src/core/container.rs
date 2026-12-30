//! List/dict/tuple construction, indexing, unpacking and structural equality
//! (ARCHITECTURE §3.2).
//!
//! Every entry point is total: malformed pointers or values yield a pending
//! exception (or an empty container for a `NULL` literal buffer), never a
//! panic.
//!
//! Containers are not internally synchronised. Once `_thread` has started a
//! second thread (shared heap, no GIL), mutating the same list/dict/set from
//! several threads requires a user lock (`_thread.allocate_lock`); the
//! runtime only keeps its own registry and heap metadata mutex-protected.

use std::borrow::Cow;

use num_bigint::{BigInt, Sign};

use crate::exc::{self, INDEX_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::value::{self, Num, NONE};

// Literals

/// Copies `argc` tagged values from `argv`. A `NULL` buffer with `argc == 0`
/// is the empty list; a `NULL` buffer with items present yields an empty list
/// defensively instead of dereferencing it.
pub(crate) fn list_new(argc: usize, argv: *const i64) -> i64 {
    value::list_new(copy_values(argc, argv))
}

/// Copies `argc` tagged values from `argv` into a fresh tuple. A `NULL`
/// buffer yields the empty tuple defensively.
pub(crate) fn tuple_new(argc: usize, argv: *const i64) -> i64 {
    if argc == 0 || argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return value::tuple_new_from_slice(&[]);
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length
    // checked above.
    let items = unsafe { std::slice::from_raw_parts(argv, argc) };
    value::tuple_new_from_slice(items)
}

fn copy_values(argc: usize, argv: *const i64) -> Vec<i64> {
    if argc == 0 || argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return Vec::new();
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let items = unsafe { std::slice::from_raw_parts(argv, argc) };
    items.to_vec()
}

/// Builds a dict from parallel key/value buffers. Duplicate keys keep their
/// first position and the last value. Unhashable keys raise `TypeError` and
/// produce no object (`None`).
pub(crate) fn dict_new(argc: usize, keys: *const i64, values: *const i64) -> i64 {
    if argc == 0 || keys.is_null() || values.is_null() {
        return value::dict_new(Vec::new());
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return value::dict_new(Vec::new());
    }
    // SAFETY: ABI contract: both buffers hold `argc` readable values; length checked above.
    let (keys, values) = unsafe {
        (
            std::slice::from_raw_parts(keys, argc),
            std::slice::from_raw_parts(values, argc),
        )
    };
    let mut pairs = DictData::new(Vec::new());
    for (key, val) in keys.iter().zip(values.iter()) {
        if unhashable_name(*key).is_some() {
            return exc::raise_with_message(TYPE_ERROR, &dict_key_unhashable_message(*key));
        }
        // No barrier: the dict does not exist yet; it is allocated below with
        // the complete pair list and is born grey while marking is active.
        dict_insert(&mut pairs, *key, *val);
    }
    value::dict_new_data(pairs)
}

/// `set` literal: dedupes `argc` tagged items while preserving first
/// occurrence. Every item must be hashable; unhashable ones raise `TypeError`.
pub(crate) fn set_new(argc: usize, argv: *const i64) -> i64 {
    build_set(copy_values(argc, argv))
}

/// `set(iterable)`: consumes any iterable — a list, tuple, set, dict (keys),
/// the characters of a string, a range, an iterator or a generator — and
/// keeps the first occurrence of each element.
///
/// The iterator protocol decides what is iterable, so the `TypeError` for a
/// non-iterable comes from `iter()` (`'int' object is not iterable`). Every
/// element must be hashable; the check is interleaved with the iteration, so a
/// generator is not drained before its first unhashable element is reported.
/// The result is allocated before the loop, so the collector traces every
/// element that has already been inserted.
pub(crate) fn set_from(iterable: i64) -> i64 {
    if let Some(data) = SetData::from_plain(iterable) {
        // The iterable keeps the elements alive until the set exists.
        let roots = crate::heap::root_values(&[iterable]);
        let result = value::set_from_data(data);
        crate::heap::release_roots(roots);
        return result;
    }
    let iterator = crate::iter::iter_of(iterable);
    if exc::pending() {
        return NONE;
    }
    let result = value::set_new(Vec::new());
    // The result lives in a Rust local while the loop runs, so the collector
    // cannot see it; root it (and every element before it is hashed).
    let result_root = crate::heap::root_values(&[result]);
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(result_root);
            return NONE;
        }
        if status == 0 {
            break;
        }
        if unhashable_name(item).is_some() {
            crate::heap::release_roots(result_root);
            return type_error(set_element_unhashable_message(item));
        }
        // `key_hash`/`equals` may allocate or run a user `__hash__`/`__eq__`,
        // which can collect; keep the item reachable for that window.
        let item_root = crate::heap::root_values(&[item]);
        let ok = set_insert_indexed(result, item);
        crate::heap::release_roots(item_root);
        if !ok {
            crate::heap::release_roots(result_root);
            return NONE;
        }
    }
    crate::heap::release_roots(result_root);
    result
}

/// Appends `item` to a freshly built `set` unless an equal element was already
/// appended, using a hash index over the positions appended so far.
///
/// The caller roots `item` before the call, because `key_hash`/`equals` may
/// allocate or raise. Returns `false` when they raised a pending exception.
/// `index` must describe only elements this builder appended to `set`, so the
/// recorded positions match the set's first-occurrence order.
fn set_insert_indexed(set: i64, item: i64) -> bool {
    // Bucket by the value `hash()` exposes, not the internal `key_hash`: a user
    // `__hash__` can return `hash(other)` and must collide with `other`
    // (`test_numeric_tower.test_hash_normalization`).
    let hash = set_element_hash(item);
    if exc::pending() {
        return false;
    }
    let duplicate = value::set_data(set).is_some_and(|data| data.find_hashed_or_scan(hash, item));
    if exc::pending() {
        return false;
    }
    if !duplicate {
        if let Some(mut data) = value::set_data_mut(set) {
            data.push_hashed_or_plain(item, hash);
            crate::heap::write_barrier_edge(set, item);
        }
    }
    true
}

/// Returns the pending-exception value for the first unhashable element.
fn hashability_error(items: &[i64]) -> Option<i64> {
    items.iter().find_map(|&item| {
        unhashable_name(item)
            .map(|_| exc::raise_with_message(TYPE_ERROR, &set_element_unhashable_message(item)))
    })
}

/// Validates hashability of every item, then creates a set with the first
/// occurrence of each item. The result is allocated before items are inserted
/// so the collector traces them during the incremental build.
fn build_set(items: Vec<i64>) -> i64 {
    if let Some(err) = hashability_error(&items) {
        return err;
    }
    // Both the result and the candidate items live in Rust locals the
    // collector cannot scan; root the candidates before allocating the result
    // because hashing/equality may collect.
    let items_root = crate::heap::root_values(&items);
    let result = value::set_new(Vec::new());
    let result_root = crate::heap::root_values(&[result]);
    for item in items {
        if !set_insert_indexed(result, item) {
            crate::heap::release_roots(result_root);
            crate::heap::release_roots(items_root);
            return NONE;
        }
    }
    crate::heap::release_roots(result_root);
    crate::heap::release_roots(items_root);
    result
}

/// `frozenset(items)`: deduplicates `items`, then freezes the result.
pub(crate) fn frozenset_new(argc: usize, argv: *const i64) -> i64 {
    let set = build_set(copy_values(argc, argv));
    if exc::pending() {
        return NONE;
    }
    value::frozenset_from_set(set)
}

/// `frozenset(iterable)`: consumes any iterable — a list, tuple, set,
/// frozenset, dict (keys), the characters of a string, a range, an iterator
/// or a generator — and freezes the deduplicated result.
pub(crate) fn frozenset_from(iterable: i64) -> i64 {
    // `frozenset(fs)` returns `fs` itself when `type(fs) is frozenset`,
    // matching CPython's immutable-constructor identity.
    if value::is_exact_frozenset(iterable) {
        return iterable;
    }
    let set = set_from(iterable);
    if exc::pending() {
        return NONE;
    }
    value::frozenset_from_set(set)
}

/// Inserts `item` into `set` unless Python equality says it is present.
pub(crate) fn insert_set_item(set: i64, item: i64) {
    if let Some(mut data) = value::set_data_mut(set) {
        if data.insert(item) {
            crate::heap::write_barrier_edge(set, item);
        }
    }
}

/// First position of `target` under Python equality.
///
/// A mutable `set` operand is converted to the equal `frozenset` form first,
/// matching CPython's set lookups (`__contains__`, `discard`, `remove`), which
/// freeze the operand before hashing it.
pub(crate) fn set_find(items: &[i64], target: i64) -> Option<usize> {
    if !value::is_plain_set(target) {
        return items.iter().position(|&item| equals(item, target));
    }
    // The conversion allocates, so keep the operand and its frozen form
    // reachable while `equals` may allocate through a user `__eq__`.
    let start = crate::heap::root_values(&[target]);
    let frozen = value::frozenset_from_set(target);
    let start_frozen = crate::heap::root_values(&[frozen]);
    let found = items.iter().position(|&item| equals(item, frozen));
    crate::heap::release_roots(start_frozen);
    crate::heap::release_roots(start);
    found
}

/// Membership probe over a slice of unique elements: a hash index when the
/// slice is large enough for it to pay off, a linear scan otherwise.
pub(crate) struct SetProbe<'a> {
    items: &'a [i64],
    index: Option<SetData>,
}

impl<'a> SetProbe<'a> {
    pub(crate) fn new(items: &'a [i64]) -> SetProbe<'a> {
        let index = (items.len() > 16).then(|| SetData::new(items.to_vec()));
        SetProbe { items, index }
    }

    pub(crate) fn contains(&self, target: i64) -> bool {
        match &self.index {
            // A plain-set operand is probed in its frozen form (see `set_find`).
            Some(index) if !value::is_plain_set(target) => index.contains(target),
            _ => set_contains(self.items, target),
        }
    }
}

/// Membership under Python equality.
pub(crate) fn set_contains(items: &[i64], target: i64) -> bool {
    set_find(items, target).is_some()
}

/// First position of `target` in the indexed payload of `set`.
pub(crate) fn set_find_value(set: i64, target: i64) -> Option<usize> {
    value::set_data(set).and_then(|data| data.find(target))
}

/// Membership of `target` in the indexed payload of `set`.
pub(crate) fn set_contains_value(set: i64, target: i64) -> bool {
    value::set_data(set).is_some_and(|data| data.contains(target))
}

/// Length of a value that can be unpacked without consuming an iterator.
///
/// Strings count Unicode scalar values, matching `iter(str)` and `str` index
/// access.
fn sequence_len(value: i64) -> Option<usize> {
    if let Some(items) = value::as_list(value) {
        Some(items.len())
    } else if let Some(items) = value::as_tuple(value) {
        Some(items.len())
    } else if let Some(bytes) = value::as_bytes(value) {
        Some(bytes.len())
    } else if let Some(view) = value::as_memoryview(value) {
        Some(view.len())
    } else {
        value::str_len(value)
    }
}

/// Raises the length-mismatch error for `expected` when `len` differs.
fn check_unpack_len(len: usize, expected: usize) -> i64 {
    if len > expected {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("too many values to unpack (expected {})", expected),
        );
    }
    if len < expected {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "not enough values to unpack (expected {}, got {})",
                expected, len
            ),
        );
    }
    NONE
}

/// `a, b, ... = value`: checks that `value` is a list, tuple, string or bytes
/// with exactly `expected` elements. On success returns `None`; mismatches
/// raise `ValueError` and non-sequences `TypeError`.
pub(crate) fn unpack(value: i64, expected: usize) -> i64 {
    let Some(len) = sequence_len(value) else {
        return type_error(format!(
            "cannot unpack non-iterable {} object",
            value::type_name(value)
        ));
    };
    check_unpack_len(len, expected)
}

/// Sequence-producing variant of [`unpack`] for unpacking assignments.
///
/// Lists, tuples, strings and bytes are returned unchanged after the length
/// check. Every other iterable (including an existing iterator or generator)
/// is consumed into a fresh list, which the caller keeps rooted while it reads
/// the elements. Raises `ValueError` on a length mismatch and `TypeError` for
/// non-iterables, returning `None` in both cases.
pub(crate) fn unpack_seq(value: i64, expected: usize) -> i64 {
    if let Some(len) = sequence_len(value) {
        check_unpack_len(len, expected);
        return if exc::pending() { NONE } else { value };
    }

    let source_roots = crate::heap::root_values(std::slice::from_ref(&value));
    let iterator = crate::iter::iter_of(value);
    if exc::pending() {
        // `iter()` reports its generic not-iterable error; unpacking keeps its
        // own wording.
        exc::clear();
        crate::heap::release_roots(source_roots);
        return type_error(format!(
            "cannot unpack non-iterable {} object",
            value::type_name(value)
        ));
    }
    let iter_roots = crate::heap::root_values(std::slice::from_ref(&iterator));
    let result = value::list_new(Vec::new());
    let result_roots = crate::heap::root_values(std::slice::from_ref(&result));
    let mut count = 0usize;
    let mut failure = None;
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            failure = Some(NONE);
            break;
        }
        if status == 0 {
            break;
        }
        if count == expected {
            failure = Some(exc::raise_with_message(
                VALUE_ERROR,
                &format!("too many values to unpack (expected {})", expected),
            ));
            break;
        }
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
        count += 1;
    }
    if failure.is_none() && count < expected {
        failure = Some(exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "not enough values to unpack (expected {}, got {})",
                expected, count
            ),
        ));
    }
    crate::heap::release_roots(result_roots);
    crate::heap::release_roots(iter_roots);
    crate::heap::release_roots(source_roots);
    match failure {
        Some(value) => value,
        None => result,
    }
}

/// Starred unpacking-assignment source (`a, *rest, b = value`).
///
/// `before` targets bind elements from the front and `after` from the back; the
/// starred target receives a fresh list of everything between them. Returns a
/// fresh list with `before + 1 + after` elements whose slot `before` is that
/// middle list, so codegen reads it exactly like the exact-length case.
///
/// Lists and tuples are read in place (the caller keeps the source rooted);
/// every other iterable is consumed into a list first, including strings,
/// bytes, ranges and generators. Fewer than `before + after` elements raises
/// CPython's "not enough values" `ValueError`; a non-iterable raises the
/// unpack-specific `TypeError`.
pub(crate) fn unpack_star(value: i64, before: usize, after: usize) -> i64 {
    let minimum = match before.checked_add(after) {
        Some(minimum) => minimum,
        None => {
            return exc::raise_with_message(TYPE_ERROR, "unpacking has too many targets");
        }
    };
    // The source and the iterator/collected list keep every element alive
    // while the result lists allocate: the copied pointers live in a Rust
    // `Vec`, which the collector does not scan.
    let source_roots = crate::heap::root_values(std::slice::from_ref(&value));
    let items_list = if value::as_list(value).is_some() || value::as_tuple(value).is_some() {
        value
    } else {
        let iterator = crate::iter::iter_of(value);
        if exc::pending() {
            // `iter()` reports its generic not-iterable error; unpacking keeps
            // its own wording.
            exc::clear();
            crate::heap::release_roots(source_roots);
            return type_error(format!(
                "cannot unpack non-iterable {} object",
                value::type_name(value)
            ));
        }
        let iter_roots = crate::heap::root_values(std::slice::from_ref(&iterator));
        let collected = value::list_new(Vec::new());
        let collected_roots = crate::heap::root_values(std::slice::from_ref(&collected));
        let mut failed = false;
        loop {
            let mut item = NONE;
            let status = crate::iter::iter_next(iterator, &mut item);
            if exc::pending() {
                failed = true;
                break;
            }
            if status == 0 {
                break;
            }
            if let Some(mut items) = value::list_items_mut(collected) {
                items.push(item);
                crate::heap::write_barrier_edge(collected, item);
            }
        }
        crate::heap::release_roots(collected_roots);
        crate::heap::release_roots(iter_roots);
        if failed {
            crate::heap::release_roots(source_roots);
            return NONE;
        }
        collected
    };
    let items_roots = crate::heap::root_values(std::slice::from_ref(&items_list));
    let items: Vec<i64> = if let Some(items) = value::as_list(items_list) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(items_list) {
        items.to_vec()
    } else {
        Vec::new()
    };
    if items.len() < minimum {
        crate::heap::release_roots(items_roots);
        crate::heap::release_roots(source_roots);
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "not enough values to unpack (expected at least {}, got {})",
                minimum,
                items.len()
            ),
        );
    }
    let tail = items.len() - after;
    // Root both result lists while the middle one is built and appended; the
    // source root keeps the element pointers in `items` valid.
    let result = value::list_new(Vec::with_capacity(minimum + 1));
    let middle = value::list_new(items[before..tail].to_vec());
    let out_roots = crate::heap::root_values(&[result, middle]);
    let values = items[..before]
        .iter()
        .chain(std::iter::once(&middle))
        .chain(items[tail..].iter());
    for &item in values {
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
    }
    crate::heap::release_roots(out_roots);
    crate::heap::release_roots(items_roots);
    crate::heap::release_roots(source_roots);
    result
}

// Dict payload: insertion-ordered entries plus a hash index

/// Insertion-ordered `(key, value)` entries with an index over the key hashes.
///
/// `entries` is the observable order (iteration, `repr`, `keys()`/`values()`).
/// `table` maps [`key_hash`] to the positions of the live entries sharing that
/// hash, so a lookup only compares keys inside one bucket. Positions are
/// stable across overwrites. Removing a key erases its table slot by
/// backward-shift deletion and leaves a tombstone at the old position
/// (`dead[pos] == true`, `entries[pos] == (NONE, NONE)`, `hashes[pos] == 0`),
/// so later live entries keep their positions and insertion order. Trailing
/// tombstones are trimmed and the payload compacts once `dead_count > live`.
pub(crate) struct DictData {
    entries: Vec<(i64, i64)>,
    /// Key hash of every entry, parallel to `entries` (rebuilds and probes
    /// compare it before the slower Python equality; tombstones store zero).
    hashes: Vec<u64>,
    /// Open-addressing table of `position + 1` (0 = empty), a power of two
    /// in length and kept at most half full, probed linearly. Entries always
    /// point at live positions.
    table: Vec<u32>,
    /// Bumped whenever the set of keys changes (a new key is appended, a pair
    /// is removed, or a non-empty dict is cleared). Value overwrites leave it
    /// untouched, so a dict iterator can tell a safe overwrite from a key
    /// insertion/removal (CPython's `dictionary changed keys` check).
    epoch: u64,
    /// Whether each backing position is a tombstone, parallel to `entries`.
    dead: Vec<bool>,
    /// Number of live entries (`len()`), excluding tombstones.
    live: usize,
    /// Number of tombstones currently stored in `entries`.
    dead_count: usize,
}

/// Largest element count a set reserves room for before it is filled.
const MAX_PRESIZED_SET: usize = 1 << 20;

/// Whether `item` hashes and compares without running user code.
#[inline]
fn is_plain_element(item: i64) -> bool {
    value::is_int(item) || value::is_special(item) || value::plain_str_view(item).is_some()
}

/// `hash(item)` of a small `int` or an exact `str`, without the allocation
/// that a hash beyond the immediate `int` range costs.
#[inline]
fn plain_hash(item: i64) -> Option<u64> {
    if value::is_int(item) {
        return Some(py_hash_int(item >> 3) as u64);
    }
    if value::is_special(item) {
        let tagged = crate::builtins::hash(item);
        return value::as_integer(tagged).map(|hash| hash as u64);
    }
    value::plain_str_view(item).map(|text| py_hash_bytes(text.bytes) as u64)
}

#[inline]
fn slot_of(hash: u64, mask: usize) -> usize {
    (hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & mask
}

impl DictData {
    /// Builds the payload from `entries`, deduplicating duplicate keys with
    /// Python equality (first position, last value) so the index is
    /// consistent with the observable order.
    pub(crate) fn new(entries: Vec<(i64, i64)>) -> DictData {
        let mut data = DictData {
            entries: Vec::with_capacity(entries.len()),
            hashes: Vec::with_capacity(entries.len()),
            table: Vec::new(),
            epoch: 0,
            dead: Vec::with_capacity(entries.len()),
            live: 0,
            dead_count: 0,
        };
        if !entries.is_empty() {
            data.rebuild_table((entries.len() * 2).next_power_of_two().max(8));
        }
        for (key, value) in entries {
            data.set(key, value);
        }
        data
    }

    #[inline]
    fn is_dead(&self, position: usize) -> bool {
        self.dead.get(position).copied().unwrap_or(false)
    }

    /// Raw backing slice, which may contain tombstones; callers needing a
    /// dense view must compact first.
    pub(crate) fn entries(&self) -> &[(i64, i64)] {
        &self.entries
    }

    /// Live `(key, value)` pairs in insertion order, skipping tombstones.
    pub(crate) fn live_entries(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.entries
            .iter()
            .enumerate()
            .filter_map(move |(position, &pair)| (!self.is_dead(position)).then_some(pair))
    }

    /// Last live `(key, value)` pair in insertion order.
    ///
    /// Removal trims trailing tombstones, so this is normally a single-step
    /// tail read; the backward scan only skips an interior tombstone.
    pub(crate) fn last_live_entry(&self) -> Option<(i64, i64)> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(position, &pair)| (!self.is_dead(position)).then_some(pair))
    }

    /// Whether any tombstone remains in the backing vectors.
    pub(crate) fn has_tombstones(&self) -> bool {
        self.dead_count > 0
    }

    /// Position of the entry whose key equals `key` under Python equality.
    pub(crate) fn find(&self, key: i64) -> Option<usize> {
        self.find_hashed_key(key_hash(key), key)
    }

    /// Value stored for `key`, using the hashed index (expected O(1)).
    #[inline]
    pub(crate) fn get(&self, key: i64) -> Option<i64> {
        self.find(key).map(|position| self.entries[position].1)
    }

    /// [`get`] using a key hash already computed by the caller.
    #[inline]
    pub(crate) fn get_hashed(&self, hash: u64, key: i64) -> Option<i64> {
        self.find_hashed(hash, key)
            .map(|position| self.entries[position].1)
    }

    /// Position of the entry whose key equals `key`, using a hash already
    /// computed by the caller (known-hash lookup, e.g. `lru_cache`).
    #[inline]
    pub(crate) fn find_hashed_key(&self, hash: u64, key: i64) -> Option<usize> {
        self.find_hashed(hash, key)
    }

    #[inline]
    fn find_hashed(&self, hash: u64, key: i64) -> Option<usize> {
        if self.table.is_empty() {
            return None;
        }
        let mask = self.table.len() - 1;
        let mut slot = slot_of(hash, mask);
        loop {
            let stored = self.table[slot];
            if stored == 0 {
                return None;
            }
            let position = (stored - 1) as usize;
            if self.hashes[position] == hash && key_equals(self.entries[position].0, key) {
                return Some(position);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Value of the entry whose key is the string `target`, without allocating
    /// a key value. String keys hash by their bytes, so the slot is reachable
    /// directly from the borrowed text (`sys.modules` lookups run in tight
    /// loops and must not scan or allocate).
    pub(crate) fn get_str(&self, target: &str) -> Option<i64> {
        self.find_str(target)
            .map(|position| self.entries[position].1)
    }

    /// Value at a position [`Self::find_str`] returned earlier, if the entry
    /// there still belongs to `target`.
    #[inline]
    pub(crate) fn str_entry_at(&self, position: usize, target: &str) -> Option<i64> {
        let &(key, value) = self.entries.get(position)?;
        (value::as_str(key) == Some(target)).then_some(value)
    }

    /// Position of the string key `target`.
    pub(crate) fn find_str(&self, target: &str) -> Option<usize> {
        if self.table.is_empty() {
            return None;
        }
        let hash = py_hash_bytes(target.as_bytes()) as u64;
        let mask = self.table.len() - 1;
        let mut slot = slot_of(hash, mask);
        loop {
            let stored = self.table[slot];
            if stored == 0 {
                return None;
            }
            let position = (stored - 1) as usize;
            if self.hashes[position] == hash
                && value::as_str(self.entries[position].0) == Some(target)
            {
                return Some(position);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Overwrites the value of an existing key (keeping its position) or
    /// appends a new entry. Returns `true` when a new entry was appended.
    /// A raising user `__hash__`/`__eq__` leaves the dict untouched.
    pub(crate) fn set(&mut self, key: i64, value: i64) -> bool {
        let pending_before = exc::pending();
        let hash = key_hash(key);
        if !pending_before && exc::pending() {
            return false;
        }
        self.set_hashed(hash, key, value)
    }

    /// [`set`] using a caller-computed key hash. Returns `true` when a new
    /// entry was appended; an equality probe that raises leaves the dict
    /// untouched and the exception pending.
    pub(crate) fn set_hashed(&mut self, hash: u64, key: i64, value: i64) -> bool {
        let pending_before = exc::pending();
        if let Some(position) = self.find_hashed(hash, key) {
            if !pending_before && exc::pending() {
                return false;
            }
            self.entries[position].1 = value;
            return false;
        }
        if !pending_before && exc::pending() {
            return false;
        }
        self.push_entry(hash, key, value);
        true
    }

    /// Appends `key` (known to be absent) and indexes its position.
    fn push_entry(&mut self, hash: u64, key: i64, value: i64) {
        self.epoch = self.epoch.wrapping_add(1);
        if (self.live + 1) * 2 > self.table.len() {
            let grown = (self.table.len() * 2).max(8);
            self.rebuild_table(grown);
        }
        let position = self.entries.len();
        self.entries.push((key, value));
        self.hashes.push(hash);
        self.dead.push(false);
        self.live += 1;
        let mask = self.table.len() - 1;
        let mut slot = slot_of(hash, mask);
        while self.table[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        self.table[slot] = position as u32 + 1;
    }

    /// Empties the table slot that holds `position` (backward-shift deletion,
    /// so linear probing stays valid without table tombstones).
    fn erase_position(&mut self, position: usize) {
        let mask = self.table.len() - 1;
        let wanted = position as u32 + 1;
        let mut hole = slot_of(self.hashes[position], mask);
        while self.table[hole] != wanted {
            hole = (hole + 1) & mask;
        }
        let mut probe = hole;
        loop {
            probe = (probe + 1) & mask;
            let entry = self.table[probe];
            if entry == 0 {
                break;
            }
            let ideal = slot_of(self.hashes[entry as usize - 1], mask);
            let within = if hole <= probe {
                hole < ideal && ideal <= probe
            } else {
                hole < ideal || ideal <= probe
            };
            if !within {
                self.table[hole] = entry;
                hole = probe;
            }
        }
        self.table[hole] = 0;
    }

    fn trim_trailing_dead(&mut self) {
        while !self.entries.is_empty() && self.is_dead(self.entries.len() - 1) {
            self.entries.pop();
            self.hashes.pop();
            self.dead.pop();
            self.dead_count = self.dead_count.saturating_sub(1);
        }
    }

    /// Retains live entries in order and rebuilds the index without changing
    /// the epoch.
    pub(crate) fn compact(&mut self) {
        let mut entries = Vec::with_capacity(self.live);
        let mut hashes = Vec::with_capacity(self.live);
        for (position, &pair) in self.entries.iter().enumerate() {
            if self.is_dead(position) {
                continue;
            }
            entries.push(pair);
            hashes.push(self.hashes[position]);
        }
        self.live = entries.len();
        self.entries = entries;
        self.dead = vec![false; self.live];
        self.dead_count = 0;
        if self.live == 0 {
            self.hashes.clear();
            self.table.clear();
        } else {
            self.hashes = hashes;
            self.rebuild_table((self.live * 2).next_power_of_two().max(8));
        }
    }

    /// Removes and returns the last live entry in insertion order.
    ///
    /// Trailing tombstones are trimmed on every removal, so the backing tail
    /// is normally the live tail; the backward scan only covers an interior
    /// tombstone left by a cold delete path.
    pub(crate) fn pop_last(&mut self) -> Option<(i64, i64)> {
        let position = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(position, _)| (!self.is_dead(position)).then_some(position))?;
        let pair = self.entries[position];
        self.erase_position(position);
        self.entries[position] = (NONE, NONE);
        self.hashes[position] = 0;
        if let Some(dead) = self.dead.get_mut(position) {
            *dead = true;
        }
        self.live -= 1;
        self.dead_count += 1;
        self.epoch = self.epoch.wrapping_add(1);
        self.trim_trailing_dead();
        if self.dead_count > self.live {
            self.compact();
        }
        Some(pair)
    }

    /// Removes the entry for `key` in expected O(1) time, leaving a tombstone
    /// at its position so later live entries keep their insertion order.
    pub(crate) fn remove(&mut self, key: i64) -> Option<(i64, i64)> {
        let pending_before = exc::pending();
        let hash = key_hash(key);
        if !pending_before && exc::pending() {
            return None;
        }
        self.remove_hashed(hash, key)
    }

    /// [`remove`] using a caller-computed key hash, so deletion does not
    /// re-enter a user `__hash__`. A raising equality probe leaves the dict
    /// untouched and the exception pending.
    pub(crate) fn remove_hashed(&mut self, hash: u64, key: i64) -> Option<(i64, i64)> {
        let pending_before = exc::pending();
        let position = self.find_hashed(hash, key)?;
        if !pending_before && exc::pending() {
            return None;
        }
        let pair = self.entries[position];
        self.erase_position(position);
        self.entries[position] = (NONE, NONE);
        self.hashes[position] = 0;
        if let Some(dead) = self.dead.get_mut(position) {
            *dead = true;
        }
        self.live -= 1;
        self.dead_count += 1;
        self.epoch = self.epoch.wrapping_add(1);
        self.trim_trailing_dead();
        if self.dead_count > self.live {
            self.compact();
        }
        Some(pair)
    }

    /// Drops every entry and clears the index.
    pub(crate) fn clear(&mut self) {
        if self.live > 0 {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.entries.clear();
        self.hashes.clear();
        self.table.clear();
        self.dead.clear();
        self.live = 0;
        self.dead_count = 0;
    }

    /// Appends every pair with dict semantics (duplicates overwrite in place).
    pub(crate) fn extend_from_slice(&mut self, pairs: &[(i64, i64)]) {
        for &(key, value) in pairs {
            self.set(key, value);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.live
    }

    /// Monotonic counter of key-set changes (see the private `epoch` field).
    pub(crate) fn key_epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Rebuilds the slot table with `size` slots (a power of two) from the
    /// stored live hashes.
    fn rebuild_table(&mut self, size: usize) {
        self.table.clear();
        self.table.resize(size, 0);
        let mask = size - 1;
        for (position, &hash) in self.hashes.iter().enumerate() {
            if self.is_dead(position) {
                continue;
            }
            let mut slot = slot_of(hash, mask);
            while self.table[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.table[slot] = position as u32 + 1;
        }
    }
}

/// Insertion-ordered unique elements with an open-addressing hash index over
/// them, so construction, membership, insertion, removal and `pop` stay O(1)
/// expected instead of degrading to quadratic deep equality.
///
/// `table` stores `position + 1` per slot (0 = empty), `hashes` the public
/// `hash()` of each element. Removing an element erases its table slot by
/// backward-shift deletion and leaves a tombstone at the old position
/// (`dead[pos] == true`, `items[pos] == NONE`, `hashes[pos] == 0`), so live
/// positions stay stable and insertion order is preserved; trailing tombstones
/// are trimmed and the payload compacts once `dead_count > live`.
///
/// A mutation path that hands out the raw `Vec` calls [`SetData::invalidate`],
/// which compacts first so the vector holds only live elements, and the caller
/// restores the index with [`SetData::reindex`] once it is done; while the
/// index is absent lookups fall back to a linear scan and inserts only append.
pub(crate) struct SetData {
    pub(crate) items: Vec<i64>,
    /// Whether each backing position is a tombstone, parallel to `items`.
    dead: Vec<bool>,
    hashes: Vec<u64>,
    table: Vec<u32>,
    indexed: bool,
    /// Number of live elements (`len()`), excluding tombstones.
    live: usize,
    /// Number of tombstones currently stored in `items`.
    dead_count: usize,
}

impl SetData {
    /// An empty indexed set with room for `capacity` elements.
    fn with_capacity(capacity: usize) -> SetData {
        let mut data = SetData {
            items: Vec::with_capacity(capacity),
            dead: Vec::with_capacity(capacity),
            hashes: Vec::with_capacity(capacity),
            table: Vec::new(),
            indexed: true,
            live: 0,
            dead_count: 0,
        };
        if capacity > 0 {
            data.rebuild_table((capacity * 2).next_power_of_two().max(8));
        }
        data
    }

    /// Live elements with their stored hashes. The set must be indexed.
    fn hashed_items(&self) -> impl Iterator<Item = (i64, u64)> + '_ {
        self.items
            .iter()
            .zip(&self.hashes)
            .enumerate()
            .filter(|&(position, _)| !self.is_dead(position))
            .map(|(_, (&item, &hash))| (item, hash))
    }

    /// The distinct elements of an exact `range`, `list` or `tuple` whose
    /// elements hash and compare without running user code or allocating.
    fn from_plain(iterable: i64) -> Option<SetData> {
        if let Some((start, stop, step)) = value::as_range(iterable) {
            let length = usize::try_from(value::range_len(start, stop, step)).ok()?;
            // Every element lies between `start` and `stop`.
            value::encode_int(start)?;
            value::encode_int(stop)?;
            let mut data = SetData::with_capacity(length.min(MAX_PRESIZED_SET));
            let mut next = start;
            for _ in 0..length {
                if let Some(item) = value::encode_int(next) {
                    data.push_hashed(item, py_hash_int(next) as u64);
                }
                next = next.wrapping_add(step);
            }
            return Some(data);
        }
        // Another thread could change a list while it is read here.
        if value::as_instance(iterable).is_some() || crate::heap::shared_mode() {
            return None;
        }
        let items = value::as_list(iterable).or_else(|| value::as_tuple(iterable))?;
        if !items.iter().all(|&item| is_plain_element(item)) {
            return None;
        }
        // Duplicates are common, so the table grows with the set instead of
        // being sized for the whole sequence.
        let mut data = SetData::with_capacity(0);
        for &item in items {
            let hash = plain_hash(item)?;
            if data.find_hashed(hash, item).is_none() {
                data.push_hashed(item, hash);
            }
        }
        Some(data)
    }

    /// Set algebra on the stored hashes, for operands whose elements compare
    /// without running user code; `None` leaves the operation to the generic
    /// element-by-element path.
    fn plain_operation(op: SetOp, left: &SetData, right: &SetData) -> Option<SetData> {
        let plain =
            |data: &SetData| data.indexed && data.items.iter().all(|&item| is_plain_element(item));
        if !plain(left) || !plain(right) {
            return None;
        }
        let in_left = |&(item, hash): &(i64, u64)| left.find_hashed(hash, item).is_some();
        let in_right = |&(item, hash): &(i64, u64)| right.find_hashed(hash, item).is_some();
        let mut result = SetData::with_capacity(match op {
            SetOp::And => left.live.min(right.live),
            SetOp::Or => left.live.max(right.live),
            SetOp::Sub => left.live,
            SetOp::Xor => 0,
        });
        let mut extend = |items: &mut dyn Iterator<Item = (i64, u64)>| {
            for (item, hash) in items {
                result.push_hashed(item, hash);
            }
        };
        match op {
            // CPython keeps the elements of the smaller operand, the right one
            // on a tie; it shows when equal elements differ (`3` and `3.0`).
            SetOp::And if right.live > left.live => {
                extend(&mut left.hashed_items().filter(in_right));
            }
            SetOp::And => extend(&mut right.hashed_items().filter(in_left)),
            SetOp::Or => {
                extend(&mut left.hashed_items());
                extend(&mut right.hashed_items().filter(|entry| !in_left(entry)));
            }
            SetOp::Sub => extend(&mut left.hashed_items().filter(|entry| !in_right(entry))),
            SetOp::Xor => {
                extend(&mut left.hashed_items().filter(|entry| !in_right(entry)));
                extend(&mut right.hashed_items().filter(|entry| !in_left(entry)));
            }
        }
        Some(result)
    }

    /// Builds a set from `items`, keeping the first occurrence of each element
    /// under Python equality.
    pub(crate) fn new(items: Vec<i64>) -> SetData {
        let mut data = SetData {
            items: Vec::with_capacity(items.len()),
            dead: Vec::with_capacity(items.len()),
            hashes: Vec::with_capacity(items.len()),
            table: Vec::new(),
            indexed: true,
            live: 0,
            dead_count: 0,
        };
        for item in items {
            data.insert(item);
        }
        data
    }

    #[inline]
    fn is_dead(&self, position: usize) -> bool {
        self.dead.get(position).copied().unwrap_or(false)
    }

    /// Raw backing slice, which may contain tombstones; callers needing a
    /// dense view must compact first.
    pub(crate) fn items(&self) -> &[i64] {
        &self.items
    }

    /// Live elements in insertion order, skipping tombstones.
    pub(crate) fn live_items(&self) -> impl Iterator<Item = i64> + '_ {
        self.items
            .iter()
            .enumerate()
            .filter_map(move |(position, &item)| (!self.is_dead(position)).then_some(item))
    }

    /// Whether any tombstone remains in the backing vectors.
    pub(crate) fn has_tombstones(&self) -> bool {
        self.dead_count > 0
    }

    pub(crate) fn len(&self) -> usize {
        self.live
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.live == 0
    }

    fn find_hashed(&self, hash: u64, target: i64) -> Option<usize> {
        if self.table.is_empty() {
            return None;
        }
        let mask = self.table.len() - 1;
        let mut slot = slot_of(hash, mask);
        loop {
            let entry = self.table[slot];
            if entry == 0 {
                return None;
            }
            let position = entry as usize - 1;
            if self.hashes[position] == hash && key_equals(self.items[position], target) {
                return Some(position);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Position of the element equal to `target` under Python equality.
    pub(crate) fn find(&self, target: i64) -> Option<usize> {
        if !self.indexed {
            for (position, &item) in self.items.iter().enumerate() {
                if !self.is_dead(position) && equals(item, target) {
                    return Some(position);
                }
            }
            return None;
        }
        self.find_hashed(set_element_hash(target), target)
    }

    pub(crate) fn contains(&self, target: i64) -> bool {
        self.find(target).is_some()
    }

    /// Appends `item` unless an equal element is already present.
    pub(crate) fn insert(&mut self, item: i64) -> bool {
        if !self.indexed {
            if self.contains(item) {
                return false;
            }
            self.items.push(item);
            self.live += 1;
            return true;
        }
        let hash = set_element_hash(item);
        if self.find_hashed(hash, item).is_some() {
            return false;
        }
        self.push_hashed(item, hash);
        true
    }

    /// Position of a stored weak reference whose referent is `target`.
    ///
    /// Internal weak registries (`asyncio`'s scheduled-task WeakSet) need to
    /// discard a task without allocating a temporary `ReferenceType` just to
    /// probe the set. The stored reference hashes like its referent, so the
    /// bucket walk compares `hashes[position]` and the weak target identity.
    pub(crate) fn find_weak_target(&self, hash: u64, target: i64) -> Option<usize> {
        if self.indexed {
            if self.table.is_empty() {
                return None;
            }
            let mask = self.table.len() - 1;
            let mut slot = slot_of(hash, mask);
            loop {
                let entry = self.table[slot];
                if entry == 0 {
                    return None;
                }
                let position = entry as usize - 1;
                if self.hashes[position] == hash
                    && !self.is_dead(position)
                    && crate::heap::weakref_target_raw(self.items[position]) == Some(target)
                {
                    return Some(position);
                }
                slot = (slot + 1) & mask;
            }
        }
        self.items.iter().enumerate().find_map(|(position, &item)| {
            (!self.is_dead(position) && crate::heap::weakref_target_raw(item) == Some(target))
                .then_some(position)
        })
    }

    /// Whether an element equal to `item` is present, given its `hash()`.
    pub(crate) fn find_hashed_or_scan(&self, hash: u64, item: i64) -> bool {
        if self.indexed {
            self.find_hashed(hash, item).is_some()
        } else {
            self.items
                .iter()
                .enumerate()
                .any(|(position, &stored)| !self.is_dead(position) && equals(stored, item))
        }
    }

    /// Appends `item` (known to be new) whose `hash()` is `hash`.
    pub(crate) fn push_hashed_or_plain(&mut self, item: i64, hash: u64) {
        if self.indexed {
            self.push_hashed(item, hash);
        } else {
            self.items.push(item);
            self.live += 1;
        }
    }

    fn push_hashed(&mut self, item: i64, hash: u64) {
        if (self.live + 1) * 2 > self.table.len() {
            let grown = (self.table.len() * 2).max(8);
            self.rebuild_table(grown);
        }
        let position = self.items.len();
        self.items.push(item);
        self.dead.push(false);
        self.hashes.push(hash);
        self.live += 1;
        let mask = self.table.len() - 1;
        let mut slot = slot_of(hash, mask);
        while self.table[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        self.table[slot] = position as u32 + 1;
    }

    fn rebuild_table(&mut self, size: usize) {
        self.table.clear();
        self.table.resize(size, 0);
        let mask = size - 1;
        for (position, &hash) in self.hashes.iter().enumerate() {
            if self.is_dead(position) {
                continue;
            }
            let mut slot = slot_of(hash, mask);
            while self.table[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.table[slot] = position as u32 + 1;
        }
    }

    /// Empties the table slot that holds `position` (backward-shift deletion,
    /// so linear probing stays valid without tombstones).
    fn erase_position(&mut self, position: usize) {
        let mask = self.table.len() - 1;
        let wanted = position as u32 + 1;
        let mut hole = slot_of(self.hashes[position], mask);
        while self.table[hole] != wanted {
            hole = (hole + 1) & mask;
        }
        let mut probe = hole;
        loop {
            probe = (probe + 1) & mask;
            let entry = self.table[probe];
            if entry == 0 {
                break;
            }
            let ideal = slot_of(self.hashes[entry as usize - 1], mask);
            let within = if hole <= probe {
                hole < ideal && ideal <= probe
            } else {
                hole < ideal || ideal <= probe
            };
            if !within {
                self.table[hole] = entry;
                hole = probe;
            }
        }
        self.table[hole] = 0;
    }

    /// Drops trailing tombstones so `pop_last` observes the live tail.
    fn trim_trailing_dead(&mut self) {
        while !self.items.is_empty() && self.is_dead(self.items.len() - 1) {
            self.items.pop();
            self.dead.pop();
            if self.indexed {
                self.hashes.pop();
            }
            self.dead_count = self.dead_count.saturating_sub(1);
        }
    }

    /// Retains live elements in order, clears tombstones and rebuilds the
    /// table (or clears it when no elements remain).
    pub(crate) fn compact(&mut self) {
        let mut items = Vec::with_capacity(self.live);
        let mut hashes = Vec::with_capacity(if self.indexed { self.live } else { 0 });
        for (position, &item) in self.items.iter().enumerate() {
            if self.is_dead(position) {
                continue;
            }
            items.push(item);
            if self.indexed {
                hashes.push(self.hashes[position]);
            }
        }
        self.live = items.len();
        self.items = items;
        self.dead = vec![false; self.live];
        self.dead_count = 0;
        if self.indexed {
            if self.live == 0 {
                self.hashes.clear();
                self.table.clear();
            } else {
                self.hashes = hashes;
                let mut size = 8;
                while size < self.live * 2 {
                    size *= 2;
                }
                self.rebuild_table(size);
            }
        } else {
            self.hashes.clear();
            self.table.clear();
        }
    }

    /// Removes the element at `position` in expected O(1) time, leaving a
    /// tombstone so later live elements keep their positions and order.
    pub(crate) fn remove(&mut self, position: usize) -> i64 {
        if !self.indexed {
            if self.dead.len() != self.items.len() {
                self.dead.resize(self.items.len(), false);
            }
            let item = self.items[position];
            self.items[position] = NONE;
            self.dead[position] = true;
            self.live = self.live.saturating_sub(1);
            self.dead_count += 1;
            self.trim_trailing_dead();
            if self.dead_count > self.live {
                self.compact();
            }
            return item;
        }
        self.erase_position(position);
        let item = self.items[position];
        self.items[position] = NONE;
        self.hashes[position] = 0;
        self.dead[position] = true;
        self.live -= 1;
        self.dead_count += 1;
        self.trim_trailing_dead();
        if self.dead_count > self.live {
            self.compact();
        }
        item
    }

    /// Removes and returns the most recently added live element.
    pub(crate) fn pop_last(&mut self) -> Option<i64> {
        self.trim_trailing_dead();
        if self.live == 0 || self.items.is_empty() {
            return None;
        }
        let position = self.items.len() - 1;
        Some(self.remove(position))
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.dead.clear();
        self.hashes.clear();
        self.table.clear();
        self.live = 0;
        self.dead_count = 0;
    }

    /// Compacts pending tombstones first, then drops the index; lookups scan
    /// linearly until [`SetData::reindex`].
    pub(crate) fn invalidate(&mut self) {
        self.compact();
        self.indexed = false;
        self.hashes.clear();
        self.table.clear();
    }

    /// Rebuilds the index over the current (dense, live) elements after a bulk
    /// mutation of the raw vector. Equal elements are not merged: the callers
    /// only filter or reorder elements that were already unique.
    pub(crate) fn reindex(&mut self) {
        self.live = self.items.len();
        self.dead = vec![false; self.live];
        self.dead_count = 0;
        self.hashes.clear();
        self.table.clear();
        self.indexed = true;
        let hashes: Vec<u64> = self
            .items
            .iter()
            .map(|&item| set_element_hash(item))
            .collect();
        self.hashes = hashes;
        let mut size = 8;
        while size < self.items.len() * 2 {
            size *= 2;
        }
        self.rebuild_table(size);
    }
}

/// Bucket hash for a set element, using the value `hash()` exposes.
///
/// [`key_hash`] is the runtime's internal dict-key hash, but a user
/// `__hash__` can legitimately return the public `hash(other)` of another
/// object (`__hash__ = lambda self: hash('halibut')`). Bucketing through the
/// public hash keeps such a key in the same bucket as the object it compares
/// equal to, which is what CPython guarantees.
fn set_element_hash(v: i64) -> u64 {
    if let Some(hash) = plain_hash(v) {
        return hash;
    }
    let tagged = crate::builtins::hash(v);
    value::as_integer(tagged).map_or(0, |hash| hash as u64)
}

/// Read side of a `(key, value)` table: the hashed [`DictData`] and the plain
/// pair vectors used by `defaultdict` and structural equality.
pub(crate) trait PairLookup {
    /// Position of the entry equal to `key`.
    fn find_pair(&self, key: i64) -> Option<usize>;
}

/// Mutation side of a `(key, value)` table.
pub(crate) trait PairMut: PairLookup {
    /// Overwrites an existing key in place or appends a new entry. Returns
    /// `true` when a new entry was appended.
    fn insert_pair(&mut self, key: i64, value: i64) -> bool;
}

impl PairLookup for [(i64, i64)] {
    fn find_pair(&self, key: i64) -> Option<usize> {
        self.iter().position(|(stored, _)| equals(*stored, key))
    }
}

impl PairLookup for Vec<(i64, i64)> {
    fn find_pair(&self, key: i64) -> Option<usize> {
        self.iter().position(|(stored, _)| equals(*stored, key))
    }
}

impl PairMut for Vec<(i64, i64)> {
    fn insert_pair(&mut self, key: i64, value: i64) -> bool {
        match self.find_pair(key) {
            Some(position) => {
                self[position].1 = value;
                false
            }
            None => {
                self.push((key, value));
                true
            }
        }
    }
}

impl PairLookup for DictData {
    fn find_pair(&self, key: i64) -> Option<usize> {
        self.find(key)
    }
}

impl PairMut for DictData {
    fn insert_pair(&mut self, key: i64, value: i64) -> bool {
        self.set(key, value)
    }
}

impl<T: PairLookup + 'static> PairLookup for value::ContainerGuard<T> {
    fn find_pair(&self, key: i64) -> Option<usize> {
        (**self).find_pair(key)
    }
}

impl<T: PairMut + 'static> PairMut for value::ContainerGuard<T> {
    fn insert_pair(&mut self, key: i64, value: i64) -> bool {
        (**self).insert_pair(key, value)
    }
}

// Key hashing

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Domain seeds keep values of different kinds in different bucket families.
const HASH_TUPLE: u64 = FNV_OFFSET ^ 0x04;
const HASH_RANGE: u64 = FNV_OFFSET ^ 0x05;
const HASH_NONE: u64 = FNV_OFFSET ^ 0x06;
const HASH_IDENTITY: u64 = FNV_OFFSET ^ 0x07;
const HASH_PATH: u64 = FNV_OFFSET ^ 0x08;
const HASH_BUILTIN_TYPE: u64 = FNV_OFFSET ^ 0x09;
const HASH_FROZENSET: u64 = FNV_OFFSET ^ 0x0a;
/// Bound-method keys (receiver identity plus underlying-callable identity).
const HASH_BOUND_METHOD: u64 = FNV_OFFSET ^ 0x0c;
const HASH_BOUND_METHOD_FUNCTION: u64 = FNV_OFFSET ^ 0x0d;
const HASH_BOUND_METHOD_NAME: u64 = FNV_OFFSET ^ 0x0e;

#[inline]
fn fnv_mix(hash: u64, word: u64) -> u64 {
    (hash ^ word).wrapping_mul(FNV_PRIME)
}

fn fnv_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = fnv_mix(hash, byte as u64);
    }
    hash
}

/// Heap object kind of `v`, or `None` for immediate / malformed values.
#[inline]
fn heap_kind(v: i64) -> Option<u32> {
    if !value::is_heap(v) {
        return None;
    }
    // SAFETY: the heap tag was checked; the object is rooted by the caller.
    unsafe { value::as_obj(v) }.map(|object| object.kind)
}

fn tuple_key_hash(items: &[i64]) -> u64 {
    let mut hash = fnv_mix(HASH_TUPLE, items.len() as u64);
    for &item in items {
        hash = fnv_mix(hash, key_hash(item));
    }
    hash
}

fn frozenset_key_hash(items: &[i64]) -> u64 {
    let mut hash = fnv_mix(HASH_FROZENSET, items.len() as u64);
    for &item in items {
        hash ^= fnv_mix(HASH_FROZENSET ^ 0x1f, key_hash(item));
    }
    hash
}

fn range_key_hash(bounds: &value::RangeBounds) -> u64 {
    // CPython hashes the canonical key `(len, start, step)`: the length of
    // a range is hashed always, the start only for a non-empty range and
    // the step only when there are at least two members. Equal ranges
    // therefore share a bucket even when their raw bounds differ
    // (`range(0, 5, 2)`/`range(0, 6, 2)`, `range(5, 6)`/`range(5, 6, 2)`).
    // The `i64` and arbitrary-precision payloads hash the same key here, so
    // `range(-2, 10, 2**100) == range(-2, -1)` (both one member) also
    // lands in one bucket.
    let len = bounds.length();
    let mut hash = fnv_mix(HASH_RANGE, py_hash_bigint(&len) as u64);
    if len.sign() != Sign::NoSign {
        hash = fnv_mix(hash, py_hash_bigint(&bounds.start()) as u64);
        if len != BigInt::from(1) {
            hash = fnv_mix(hash, py_hash_bigint(&bounds.step()) as u64);
        }
    }
    hash
}

/// Hash of a dict key, consistent with [`equals`]: equal values always hash
/// equally, so every Python-equal int/float/bool lands in the same bucket.
///
/// Numbers, strings, bytes and `complex` use their value-based CPython hash,
/// so a user `__hash__` that returns `hash(x)` of one of them meets the same
/// bucket as the builtin key. The remaining kinds use deterministic domain
/// seeds. Unhashable values never reach a dict, but they are still hashed by
/// identity defensively.
pub(crate) fn key_hash(v: i64) -> u64 {
    // Values with a value-based Python hash use that same number as their
    // bucket. A user `__hash__` may return `hash(x)` of a builtin value (a
    // key class hashing its string, e.g. tomlkit's `SingleKey`), and the
    // probe reaches this path as the plain builtin; both sides must therefore
    // agree with `hash()`.
    if value::is_int(v) {
        return py_hash_int(v >> 3) as u64;
    }
    if value::is_special(v) {
        return match v >> 3 {
            1 => 0, // False
            2 => 1, // True
            _ if v == NONE => HASH_NONE,
            _ => identity_hash(v),
        };
    }
    // Native complex values hash by their components, matching int/float when
    // the imaginary part is zero.
    if let Some(data) = value::as_complex(v) {
        let (real, imag) = (data.real, data.imag);
        return py_hash_complex(real, imag, identity_hash(v)) as u64;
    }
    let kind = heap_kind(v);
    match kind {
        Some(value::KIND_EXT_OBJECT) => {
            if let Some(tuple) = crate::modules::extension::ext_tuple(v) {
                return with_root(tuple, || key_hash(tuple));
            }
        }
        Some(value::KIND_STR) => {
            if let Some(s) = value::as_str(v) {
                return py_hash_bytes(s.as_bytes()) as u64;
            }
        }
        Some(value::KIND_FLOAT) => {
            if let Some(f) = value::as_float(v) {
                return py_hash_f64(f, identity_hash(v)) as u64;
            }
        }
        Some(value::KIND_BIGINT) => {
            if let Some(n) = value::as_bigint(v) {
                return py_hash_bigint(n) as u64;
            }
        }
        Some(value::KIND_BYTES) | Some(value::KIND_BYTEARRAY) => {
            if let Some(bytes) = value::as_bytes(v) {
                return py_hash_bytes(bytes) as u64;
            }
        }
        Some(value::KIND_MEMORYVIEW) => {
            if let Some(view) = value::as_memoryview(v) {
                if view.readonly && !view.released {
                    if let Ok(bytes) = value::memoryview_bytes(view) {
                        return py_hash_bytes(&bytes) as u64;
                    }
                }
            }
        }
        Some(value::KIND_PATH) => {
            if let Some(path) = value::as_path(v) {
                return fnv_bytes(HASH_PATH, path.path().as_bytes());
            }
        }
        Some(value::KIND_TUPLE) => {
            if let Some(items) = value::as_tuple(v) {
                return tuple_key_hash(items);
            }
        }
        Some(value::KIND_RANGE) => {
            if let Some(bounds) = value::range_bounds(v) {
                return range_key_hash(&bounds);
            }
        }
        Some(value::KIND_INSTANCE) | Some(value::KIND_EXC_INSTANCE) => {
            // Plain instances without a reserved payload cannot be scalar,
            // path, tuple or frozenset subclasses: skip those attribute
            // probes entirely. The class marker checks below stay cached.
            if kind == Some(value::KIND_INSTANCE) && value::instance_has_reserved_attrs(v) {
                if let Some(payload) = value::scalar_payload(v) {
                    if let Some(n) = value::as_integer(payload) {
                        return py_hash_int(n) as u64;
                    }
                    if let Some(n) = value::as_bigint(payload) {
                        return py_hash_bigint(n) as u64;
                    }
                    if let Some(f) = value::as_float(payload) {
                        return py_hash_f64(f, identity_hash(v)) as u64;
                    }
                    if let Some(s) = value::as_str(payload) {
                        return py_hash_bytes(s.as_bytes()) as u64;
                    }
                    if let Some(bytes) = value::as_bytes(payload) {
                        return py_hash_bytes(bytes) as u64;
                    }
                }
                // Paths hash by their stored text, the same rule as `equals`.
                if let Some(path) = value::as_path(v) {
                    return fnv_bytes(HASH_PATH, path.path().as_bytes());
                }
                if let Some(items) = value::as_tuple(v) {
                    return tuple_key_hash(items);
                }
                // A frozenset hashes by its elements, independent of insertion
                // order, so two equal frozen sets always share a bucket.
                if let Some(items) = value::as_frozenset(v) {
                    return frozenset_key_hash(items);
                }
            }
            // `complex` values are native instances of the cached `complex`
            // class, whose implicit `__hash__` is `None`. They must not reach
            // the generic instance arm (which would call that slot and raise
            // `TypeError`): CPython hashes them numerically.
            if crate::builtins::is_complex_instance(v) {
                let (real, imag) = crate::builtins::complex_components(v).unwrap_or((0.0, 0.0));
                return py_hash_complex(real, imag, identity_hash(v)) as u64;
            }
            // Default `object.__hash__` / native `__object_hash__`: skip the
            // full method dispatch and return the same shifted identity value
            // `__object_hash__` exposes (consistent with `builtins::hash`).
            let class = if kind == Some(value::KIND_INSTANCE) {
                value::as_instance(v).map(|instance| instance.class)
            } else {
                value::as_exc_instance(v).map(|instance| instance.class)
            };
            if let Some(class) = class {
                if value::class_hash_is_identity(class) {
                    return identity_hash(v) >> 4;
                }
            }
            // A user instance participates through its class's `__hash__` slot.
            // Dict/set lookup must use that value or equal keys with a shared
            // hash never meet in the same bucket (and their `__eq__` is never
            // consulted).
            if let Some(instance) = value::as_instance(v) {
                if value::class_lookup(instance.class, "__hash__").is_some() {
                    let result = crate::core::methods::call(
                        v,
                        b"__hash__".as_ptr(),
                        "__hash__".len(),
                        0,
                        std::ptr::null(),
                    );
                    if exc::pending() {
                        return 0;
                    }
                    if let Some(hash) = value::as_integer(result) {
                        return hash as u64;
                    }
                }
            }
            return identity_hash(v);
        }
        Some(value::KIND_FUNCTION) => {
            // A builtin type has two runtime spellings (the cached native
            // class `type(x)` returns and the builtin function value source
            // code names). Both hash by the type name so dict lookup and
            // [`equals`] agree.
            if let Some(token) = value::builtin_type_token(v) {
                return fnv_bytes(HASH_BUILTIN_TYPE, token.as_bytes());
            }
            // A bound method hashes by receiver and underlying callable,
            // matching the structural equality in `ops::compare`.
            if let Some((receiver, target)) = crate::ops::bound_method_parts(v) {
                let hash = fnv_mix(HASH_BOUND_METHOD, identity_hash(receiver));
                return match target {
                    crate::ops::BoundTarget::Function(function) => fnv_mix(
                        fnv_mix(hash, HASH_BOUND_METHOD_FUNCTION),
                        identity_hash(function),
                    ),
                    crate::ops::BoundTarget::Name(name) => {
                        fnv_bytes(fnv_mix(hash, HASH_BOUND_METHOD_NAME), name.as_bytes())
                    }
                };
            }
            return identity_hash(v);
        }
        Some(value::KIND_CLASS) => {
            if let Some(token) = value::builtin_type_token(v) {
                return fnv_bytes(HASH_BUILTIN_TYPE, token.as_bytes());
            }
            return identity_hash(v);
        }
        _ => {}
    }
    identity_hash(v)
}

/// CPython's SipHash-1-3 with the *fixed* secret used when hash randomization
/// is disabled (`PYTHONHASHSEED=0`, the mode the package gate runs in).
///
/// `hash(str)`/`hash(bytes)` must match the oracle byte-for-byte because a
/// program may print a hash (attrs' generated `__hash__` hashes a name string
/// into its tuple). The internal dict/set buckets use [`key_hash`], which is
/// independent; only the `hash()` surface needs the CPython algorithm.
pub(crate) fn siphash13_zero(source: &[u8]) -> u64 {
    let mut v0: u64 = 0x736f_6d65_7073_6575;
    let mut v1: u64 = 0x646f_7261_6e64_6f6d;
    let mut v2: u64 = 0x6c79_6765_6e65_7261;
    let mut v3: u64 = 0x7465_6462_7974_6573;
    let mut tail: u64 = (source.len() as u64) << 56;
    let (chunks, remainder) = source.as_chunks::<8>();
    for &word in chunks {
        let mi = u64::from_le_bytes(word);
        v3 ^= mi;
        siphash_single_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= mi;
    }
    let mut bytes = [0u8; 8];
    for (slot, byte) in bytes.iter_mut().zip(remainder) {
        *slot = *byte;
    }
    tail |= u64::from_le_bytes(bytes);
    v3 ^= tail;
    siphash_single_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= tail;
    v2 ^= 0xff;
    for _ in 0..3 {
        siphash_single_round(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    (v0 ^ v1) ^ (v2 ^ v3)
}

fn siphash_single_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v2 = v2.wrapping_add(*v3);
    *v1 = v1.rotate_left(13) ^ *v0;
    *v3 = v3.rotate_left(16) ^ *v2;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v1);
    *v0 = v0.wrapping_add(*v3);
    *v1 = v1.rotate_left(17) ^ *v2;
    *v3 = v3.rotate_left(21) ^ *v0;
    *v2 = v2.rotate_left(32);
}

/// CPython's `Py_hash_t` result for a string/bytes payload (SipHash-1-3 with
/// the fixed disabled-randomization secret), normalized like `_Py_HashBytes`
/// (`-1` becomes `-2`).
pub(crate) fn py_hash_bytes(source: &[u8]) -> i64 {
    let hash = siphash13_zero(source) as i64;
    if hash == -1 {
        -2
    } else {
        hash
    }
}

/// Unconditional identity hash, the generic `object.__hash__` result.
///
/// Unlike [`key_hash`] this ignores per-type hashing (`str`, `bytes`, numbers,
/// tuples, `None`) and never reports an unhashable value, matching CPython's
/// `object.__hash__` slot that `type.__hash__` exposes. The tagged
/// representation is hashed directly, so a value whose type overrides
/// `__hash__` (an `int`, a `str`, a `list`'s identity, …) gets the generic
/// hash rather than the type-specific one.
pub(crate) fn identity_hash(v: i64) -> u64 {
    fnv_mix(HASH_IDENTITY, v as u64)
}

/// CPython's numeric hash modulus (`2**61 - 1` on 64-bit builds).
pub(crate) const PYHASH_MODULUS: u64 = (1 << 61) - 1;
/// CPython's `_PyHASH_INF`: the hash of an infinity and the fallback for a
/// rational whose denominator is not invertible modulo the modulus.
pub(crate) const PYHASH_INF: i64 = 314159;

/// CPython's `_Py_HashDouble`.
///
/// `identity` is the runtime's generic identity hash, used for NaN exactly
/// like CPython's `PyObject_GenericHash` (the hash of NaN is based on the
/// object identity, not its value).
pub(crate) fn py_hash_f64(v: f64, identity: u64) -> i64 {
    if v.is_nan() {
        return identity as i64;
    }
    if v.is_infinite() {
        return if v > 0.0 { PYHASH_INF } else { -PYHASH_INF };
    }
    // `frexp`: split `v = m * 2**e` with `|m|` in `[0.5, 1)`.
    let (mut m, mut e) = frexp(v);
    let sign = if m < 0.0 {
        m = -m;
        -1i64
    } else {
        1i64
    };
    let mut x: u64 = 0;
    while m != 0.0 {
        x = ((x << 28) & PYHASH_MODULUS) | (x >> (61 - 28));
        m *= 268_435_456.0; // 2**28
        e -= 28;
        let y = m as u64;
        m -= y as f64;
        x += y;
        if x >= PYHASH_MODULUS {
            x -= PYHASH_MODULUS;
        }
    }
    let e = if e >= 0 {
        e % 61
    } else {
        61 - 1 - ((-1 - e) % 61)
    };
    let e = e as u32;
    x = ((x << e) & PYHASH_MODULUS) | (x >> (61 - e));
    let mut result = x.wrapping_mul(sign as u64) as i64;
    if result == -1 {
        result = -2;
    }
    result
}

/// `frexp(v)` for finite `v`: `(m, e)` with `v == m * 2**e` and `|m|` in
/// `[0.5, 1)` (`(0, 0)` for zero).
fn frexp(v: f64) -> (f64, i32) {
    if v == 0.0 {
        return (v, 0);
    }
    let sign = v.is_sign_negative();
    let bits = v.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, power, bits) = if exponent == 0 {
        // Subnormal: the highest set bit of the fraction is the leading one.
        let leading = 63 - fraction.leading_zeros() as i32;
        (fraction as f64, -1074, leading + 1)
    } else {
        (((1u64 << 52) | fraction) as f64, exponent - 1075, 53)
    };
    let m = (mantissa / (1u64 << bits) as f64) * if sign { -1.0 } else { 1.0 };
    (m, power + bits)
}

/// CPython's `long_hash`: the magnitude reduced modulo `2**61 - 1` with the
/// sign reapplied, mapping the invalid value `-1` to `-2`.
pub(crate) fn py_hash_bigint(n: &BigInt) -> i64 {
    let modulus = BigInt::from(PYHASH_MODULUS);
    let magnitude_value = BigInt::from_biguint(Sign::Plus, n.magnitude().clone());
    let mut magnitude = magnitude_value % &modulus;
    if magnitude.sign() == Sign::Minus {
        magnitude += &modulus;
    }
    let value = i64::try_from(magnitude).unwrap_or(0);
    let result = if n.sign() == Sign::Minus {
        -value
    } else {
        value
    };
    if result == -1 {
        -2
    } else {
        result
    }
}

/// CPython's hash of an exact integer.
pub(crate) fn py_hash_int(n: i64) -> i64 {
    let magnitude = n.unsigned_abs() % PYHASH_MODULUS;
    let result = if n < 0 {
        -(magnitude as i64)
    } else {
        magnitude as i64
    };
    if result == -1 {
        -2
    } else {
        result
    }
}

/// The numeric hash of a tagged value when it is an int/bool/bigint/float.
pub(crate) fn py_numeric_hash(v: i64) -> Option<i64> {
    if value::is_int(v) {
        return Some(py_hash_int(v >> 3));
    }
    if value::is_special(v) {
        return match v >> 3 {
            1 => Some(0), // False
            2 => Some(1), // True
            _ => None,
        };
    }
    match heap_kind(v) {
        Some(value::KIND_FLOAT) => value::as_float(v).map(|f| py_hash_f64(f, identity_hash(v))),
        Some(value::KIND_BIGINT) => value::as_bigint(v).map(py_hash_bigint),
        Some(value::KIND_INSTANCE) => {
            if !value::instance_has_reserved_attrs(v) {
                return None;
            }
            let payload = value::scalar_payload(v)?;
            if let Some(n) = value::as_integer(payload) {
                return Some(py_hash_int(n));
            }
            if let Some(n) = value::as_bigint(payload) {
                return Some(py_hash_bigint(n));
            }
            if let Some(f) = value::as_float(payload) {
                return Some(py_hash_f64(f, identity_hash(v)));
            }
            None
        }
        _ => None,
    }
}

/// CPython's `complex_hash`: the real and imaginary hashes combined with
/// `_PyHASH_IMAG` (1000003), so `hash(x + 0j) == hash(x)`.
pub(crate) fn py_hash_complex(real: f64, imag: f64, identity: u64) -> i64 {
    let real_hash = py_hash_f64(real, identity);
    if real_hash == -1 {
        return -1;
    }
    let imag_hash = py_hash_f64(imag, identity);
    if imag_hash == -1 {
        return -1;
    }
    let combined = (real_hash as u64).wrapping_add(1_000_003u64.wrapping_mul(imag_hash as u64));
    let combined = if combined == u64::MAX {
        u64::MAX - 1
    } else {
        combined
    };
    combined as i64
}

/// CPython's rational hash: `|numerator| * inverse(denominator) mod P`, with
/// the sign of the numerator. A denominator sharing a factor with the modulus
/// has no inverse and hashes like infinity.
pub(crate) fn py_hash_ratio(numerator: &BigInt, denominator: &BigInt) -> i64 {
    let modulus = BigInt::from(PYHASH_MODULUS);
    let denominator = ((denominator % &modulus) + &modulus) % &modulus;
    let magnitude = if denominator.sign() == Sign::NoSign {
        return if numerator.sign() == Sign::Minus {
            -PYHASH_INF
        } else {
            PYHASH_INF
        };
    } else {
        let inverse = denominator.modpow(&(&modulus - BigInt::from(2)), &modulus);
        let magnitude_value = BigInt::from_biguint(Sign::Plus, numerator.magnitude().clone());
        let abs = ((magnitude_value % &modulus) + &modulus) % &modulus;
        (abs * inverse) % &modulus
    };
    let value = i64::try_from(magnitude).unwrap_or(0);
    let result = if numerator.sign() == Sign::Minus {
        -value
    } else {
        value
    };
    if result == -1 {
        -2
    } else {
        result
    }
}

/// Type name of an unhashable object (`list`, `dict`, `iterator`, a bytes-like
/// mutable/view value, or a tuple containing one), if any. Tuples are hashable
/// exactly when every element is.
pub(crate) fn unhashable_name(v: i64) -> Option<&'static str> {
    match heap_kind(v)? {
        value::KIND_LIST => Some("list"),
        value::KIND_DICT | value::KIND_DEFAULTDICT => Some("dict"),
        value::KIND_SET => value::is_plain_set(v).then_some("set"),
        value::KIND_ITER => Some("iterator"),
        value::KIND_BYTEARRAY => Some("bytearray"),
        value::KIND_MEMORYVIEW => match value::as_memoryview(v) {
            Some(view) if view.readonly && !view.released => None,
            Some(_) => Some("memoryview"),
            None => None,
        },
        value::KIND_DICT_VIEW => value::as_dict_view(v).map(|view| view.kind.type_name()),
        value::KIND_TUPLE => match value::as_tuple(v) {
            Some(items) => items.iter().find_map(|item| unhashable_name(*item)),
            None => None,
        },
        value::KIND_INSTANCE => {
            if value::instance_has_reserved_attrs(v) {
                if value::as_list(v).is_some() {
                    return Some("list");
                }
                if value::dict_data(v).is_some() || value::as_defaultdict(v).is_some() {
                    return Some("dict");
                }
                if value::is_plain_set(v) {
                    return Some("set");
                }
                if value::as_iter(v).is_some() {
                    return Some("iterator");
                }
                if value::as_bytearray(v).is_some() {
                    return Some("bytearray");
                }
                if let Some(view) = value::as_dict_view(v) {
                    return Some(view.kind.type_name());
                }
                if let Some(items) = value::as_tuple(v) {
                    return items.iter().find_map(|item| unhashable_name(*item));
                }
            }
            // A `class D(dict)` instance inherits `dict`'s `__hash__ = None`;
            // the class-marker probe is cached in value.rs.
            if value::dict_subclass_unhashable(v) {
                Some("dict")
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn unhashable_message(name: &str) -> String {
    format!("unhashable type: '{}'", name)
}

/// The `TypeError` text CPython 3.14 uses when a set operation rejects an
/// unhashable element.
///
/// `%T` is the element's own type and `%S` is the underlying hash error, so a
/// tuple containing a list reads
/// `cannot use 'tuple' as a set element (unhashable type: 'list')`.
pub(crate) fn set_element_unhashable_message(item: i64) -> String {
    let outer = value::type_name(item);
    let inner = unhashable_name(item).unwrap_or(outer);
    format!("cannot use '{outer}' as a set element (unhashable type: '{inner}')")
}

/// The `TypeError` text CPython 3.14 uses when a dict operation rejects an
/// unhashable key, mirroring [`set_element_unhashable_message`].
pub(crate) fn dict_key_unhashable_message(key: i64) -> String {
    let outer = value::type_name(key);
    let inner = unhashable_name(key).unwrap_or(outer);
    format!("cannot use '{outer}' as a dict key (unhashable type: '{inner}')")
}

/// Why `item` cannot be a set *lookup* operand (`in`, `discard`, `remove`), if
/// it cannot.
///
/// Unlike insertion and hashing, CPython converts a mutable `set` operand to a
/// `frozenset` before a membership lookup (`set_contains_key`, `set_discard`,
/// `set_remove`), so `set() in {1}` answers `False` and `{1}.discard(set())`
/// succeeds even though `hash(set())` raises. `set.add` keeps rejecting a
/// mutable set. Every other unhashable value reports CPython 3.14's contextual
/// `TypeError`.
pub(crate) fn set_lookup_error(item: i64) -> Option<i64> {
    if value::is_plain_set(item) {
        // A mutable set only participates as the immutable form; equality
        // already compares set and frozenset contents alike.
        return None;
    }
    unhashable_name(item)
        .map(|_| exc::raise_with_message(TYPE_ERROR, &set_element_unhashable_message(item)))
}

/// Number of entries a live `dict` view observes.
pub(crate) fn dict_view_len(view: &value::DictViewState) -> usize {
    value::dict_data(view.dict).map_or(0, |data| data.len())
}

/// Whether `item` is present in a live `dict` view.
///
/// Keys compare by key equality, values by value equality and items by a
/// `(key, value)` pair with both halves equal.
pub(crate) fn dict_view_contains(view: &value::DictViewState, item: i64) -> bool {
    let Some(data) = value::dict_data(view.dict) else {
        return false;
    };
    match view.kind {
        value::DictViewKind::Keys => data.live_entries().any(|(key, _)| equals(key, item)),
        value::DictViewKind::Values => data.live_entries().any(|(_, value)| equals(value, item)),
        value::DictViewKind::Items => {
            let pair = value::as_tuple(item)
                .or_else(|| value::as_list(item))
                .filter(|pair| pair.len() == 2);
            let Some(pair) = pair else {
                return false;
            };
            data.live_entries()
                .any(|(key, val)| equals(key, pair[0]) && equals(val, pair[1]))
        }
    }
}

/// Elements a `dict` view contributes to set equality and set operators.
///
/// `dict_values` has no set-like element view, so it returns `None`. The
/// `dict_items` tuples are accumulated in a heap list so they stay reachable
/// while later tuples are allocated.
pub(crate) fn dict_view_elements(view: &value::DictViewState) -> Option<Vec<i64>> {
    let data = value::dict_data(view.dict)?;
    match view.kind {
        value::DictViewKind::Keys => Some(data.live_entries().map(|(key, _)| key).collect()),
        value::DictViewKind::Values => None,
        value::DictViewKind::Items => {
            let pairs: Vec<(i64, i64)> = data.live_entries().collect();
            let accumulator = value::list_new(Vec::new());
            for (key, val) in pairs {
                let item = value::tuple_new(vec![key, val]);
                list_append(accumulator, item);
            }
            Some(
                value::as_list(accumulator)
                    .map(|items| items.to_vec())
                    .unwrap_or_default(),
            )
        }
    }
}

/// Set-like equality: same size and every element of `left` in `right`.
pub(crate) fn set_like_equal(left: &[i64], right: &[i64]) -> bool {
    let probe = SetProbe::new(right);
    left.len() == right.len() && left.iter().all(|item| probe.contains(*item))
}

/// Set operators supported on sets and `dict_keys`/`dict_items` views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetOp {
    And,
    Or,
    Sub,
    Xor,
}

/// Elements of a value that participates in set operations.
fn set_like_elements(v: i64) -> Option<Vec<i64>> {
    if let Some(items) = value::as_set(v) {
        return Some(items.to_vec());
    }
    value::as_dict_view(v).and_then(dict_view_elements)
}

/// Whether `v` participates in set operations (`set` or a keys/items view).
pub(crate) fn is_set_like(v: i64) -> bool {
    value::set_data(v).is_some()
        || value::as_dict_view(v).is_some_and(|view| view.kind != value::DictViewKind::Values)
}

/// `a & b`, `a | b`, `a - b` and `a ^ b` over sets and `dict` views.
///
/// Returns `None` when either operand is not set-like, so the caller keeps its
/// existing numeric/type-error behaviour. The result is a fresh value: CPython
/// returns a `frozenset` only when *both* operands are frozensets, otherwise a
/// mutable `set`. A `dict_keys`/`dict_items` view therefore produces a `set`
/// even against a frozenset (`frozenset(d) & d.keys()` is a `set`).
pub(crate) fn set_operation(op: SetOp, a: i64, b: i64) -> Option<i64> {
    let frozen = value::is_frozen_set(a) && value::is_frozen_set(b);
    if let (Some(left), Some(right)) = (value::set_data(a), value::set_data(b)) {
        if let Some(data) = SetData::plain_operation(op, left, right) {
            // The operands keep the elements alive until the set exists.
            let roots = crate::heap::root_values(&[a, b]);
            let result = value::set_from_data(data);
            crate::heap::release_roots(roots);
            return Some(if frozen {
                value::frozenset_from_set(result)
            } else {
                result
            });
        }
    }
    let left = set_like_elements(a)?;
    let right = set_like_elements(b)?;
    // The payload views below are borrowed across the result allocation and the
    // loop, and inserting elements runs user `__hash__` slots, so keep both
    // operands rooted for the whole operation.
    let operand_roots = crate::heap::root_values(&[a, b]);
    // A set operand carries a hash index; use it instead of scanning the
    // element vector for every membership test (set algebra over large sets is
    // otherwise quadratic).
    let left_data = value::set_data(a);
    let right_data = value::set_data(b);
    let in_left = |item: i64| match left_data {
        Some(data) => data.contains(item),
        None => set_contains(&left, item),
    };
    let in_right = |item: i64| match right_data {
        Some(data) => data.contains(item),
        None => set_contains(&right, item),
    };
    let result = value::set_new(Vec::new());
    match op {
        SetOp::And if left_data.is_some() && right_data.is_some() && right.len() <= left.len() => {
            for &item in &right {
                if in_left(item) {
                    insert_set_item(result, item);
                }
            }
        }
        SetOp::And => {
            for &item in &left {
                if in_right(item) {
                    insert_set_item(result, item);
                }
            }
        }
        SetOp::Or => {
            for &item in left.iter().chain(right.iter()) {
                insert_set_item(result, item);
            }
        }
        SetOp::Sub => {
            for &item in &left {
                if !in_right(item) {
                    insert_set_item(result, item);
                }
            }
        }
        SetOp::Xor => {
            for &item in &left {
                if !in_right(item) {
                    insert_set_item(result, item);
                }
            }
            for &item in &right {
                if !in_left(item) {
                    insert_set_item(result, item);
                }
            }
        }
    }
    crate::heap::release_roots(operand_roots);
    Some(if frozen {
        value::frozenset_from_set(result)
    } else {
        result
    })
}

/// Inclusion comparison kinds for set-like values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetOrdering {
    /// `a < b`: every element of `a` is in `b`, and the sets differ.
    ProperSubset,
    /// `a <= b`: every element of `a` is in `b`.
    Subset,
}

/// `a < b` / `a <= b` over sets and `dict_keys`/`dict_items` views.
///
/// Returns `None` when either operand is not set-like, so the caller keeps its
/// generic comparison behaviour (`dict_values` and non-containers).
pub(crate) fn set_inclusion(a: i64, b: i64, ordering: SetOrdering) -> Option<bool> {
    if !is_set_like(a) || !is_set_like(b) {
        return None;
    }
    let left = set_like_elements(a)?;
    let right = set_like_elements(b)?;
    let probe = SetProbe::new(&right);
    let subset = left.iter().all(|item| probe.contains(*item));
    Some(match ordering {
        SetOrdering::Subset => subset,
        SetOrdering::ProperSubset => subset && left.len() != right.len(),
    })
}

// Dict operations over a pair table

/// Equality of two dict keys, with a direct plain-string comparison so hot
/// lookups on freshly allocated equal strings skip the full equality cascade.
/// String subclass instances (whose class may override `__eq__`) still take
/// [`equals`].
#[inline]
fn key_equals(stored: i64, key: i64) -> bool {
    if stored == key {
        return true;
    }
    if let (Some(left), Some(right)) = (value::plain_str_view(stored), value::plain_str_view(key)) {
        return left.bytes == right.bytes;
    }
    equals(stored, key)
}

/// Position of `key` in a pair table (`O(1)` for [`DictData`], a scan for the
/// plain pair slices used by structural equality).
pub(crate) fn dict_find<P: PairLookup + ?Sized>(pairs: &P, key: i64) -> Option<usize> {
    pairs.find_pair(key)
}

/// Number of entries a dict-like iteration target currently holds.
///
/// `dict`, `collections.defaultdict` and a live dict view qualify; everything
/// else returns `None`. Used by dict iterators to detect a size change made
/// during iteration.
pub(crate) fn dict_like_len(v: i64) -> Option<usize> {
    if let Some(data) = value::dict_data(v) {
        Some(data.len())
    } else if let Some((pairs, _)) = value::as_defaultdict(v) {
        Some(pairs.len())
    } else if let Some(view) = value::as_dict_view(v) {
        value::dict_data(view.dict).map(|data| data.len())
    } else {
        None
    }
}

/// Key-set change counter of a dict-like iteration target.
///
/// A dict answers its own [`DictData::key_epoch`]; a dict view answers the
/// epoch of the dict it projects. `defaultdict` and non-dicts are not tracked
/// and return `None`.
pub(crate) fn dict_like_epoch(v: i64) -> Option<u64> {
    if let Some(data) = value::dict_data(v) {
        Some(data.key_epoch())
    } else if let Some(view) = value::as_dict_view(v) {
        value::dict_data(view.dict).map(|data| data.key_epoch())
    } else {
        None
    }
}

/// Inserts or overwrites `key` while preserving its first insertion position
/// (the same rule as the dict constructor).
pub(crate) fn dict_insert(pairs: &mut DictData, key: i64, new_value: i64) {
    pairs.set(key, new_value);
}

/// [`dict_insert`] plus the insertion barriers for the edges it creates.
///
/// Must be called while `pairs` is borrowed through [`value::dict_pairs_mut`],
/// so the barriers run under the graph lock. A new key publishes barriers for
/// both the key (new edge) and the value; overwriting an existing key only
/// publishes the new value, because the key edge already exists. The key is
/// looked up once.
pub(crate) fn dict_insert_barrier<P: PairMut + ?Sized>(
    dict: i64,
    pairs: &mut P,
    key: i64,
    new_value: i64,
) {
    if pairs.insert_pair(key, new_value) {
        // New key: both the key and the value are new edges.
        crate::heap::write_barrier_edge(dict, key);
        crate::heap::write_barrier_edge(dict, new_value);
    } else {
        // Overwrite: the key edge already exists.
        crate::heap::write_barrier_edge(dict, new_value);
    }
}

/// [`dict_insert_barrier`] for a [`DictData`] whose key hash is already
/// computed, so the caller's hash (and any user `__hash__`) runs once.
///
/// Must be called while `pairs` is borrowed through [`value::dict_pairs_mut`]
/// so the barriers run under the container graph lock.
pub(crate) fn dict_insert_barrier_hashed(
    dict: i64,
    pairs: &mut DictData,
    hash: u64,
    key: i64,
    new_value: i64,
) {
    let pending_before = exc::pending();
    let appended = pairs.set_hashed(hash, key, new_value);
    if !pending_before && exc::pending() {
        return;
    }
    if appended {
        crate::heap::write_barrier_edge(dict, key);
    }
    crate::heap::write_barrier_edge(dict, new_value);
}

// Comprehension builders

/// Appends `item` to a list comprehension result. Non-lists raise `TypeError`
/// and return `None`.
pub(crate) fn list_append(list: i64, item: i64) -> i64 {
    match value::list_items_mut(list) {
        Some(mut items) => {
            items.push(item);
            crate::heap::write_barrier_edge(list, item);
            NONE
        }
        None => type_error(format!(
            "descriptor 'append' for 'list' objects doesn't apply to a '{}' object",
            value::type_name(list)
        )),
    }
}

/// Adds `item` to a set comprehension result unless it is already present.
/// Unhashable items raise `TypeError`; other receiver kinds raise `TypeError`
/// too. Returns `None`.
pub(crate) fn set_add(set: i64, item: i64) -> i64 {
    if value::set_data(set).is_none() {
        return type_error(format!(
            "descriptor 'add' for 'set' objects doesn't apply to a '{}' object",
            value::type_name(set)
        ));
    }
    if unhashable_name(item).is_some() {
        return type_error(set_element_unhashable_message(item));
    }
    insert_set_item(set, item);
    NONE
}

/// Removes the weak reference to `target` from `set` without allocating a
/// temporary lookup reference.
pub(crate) fn set_discard_weak_target(set: i64, target: i64) -> i64 {
    if value::set_data(set).is_none() {
        return type_error(format!(
            "descriptor 'discard' for 'set' objects doesn't apply to a '{}' object",
            value::type_name(set)
        ));
    }
    if unhashable_name(target).is_some() {
        return type_error(set_element_unhashable_message(target));
    }
    let hash = set_element_hash(target);
    if let Some(mut data) = value::set_data_mut(set) {
        if let Some(position) = data.find_weak_target(hash, target) {
            crate::heap::weakref_disarm(data.remove(position));
        }
    }
    NONE
}

/// Sets `dict[key] = new_value` for a dict comprehension result: an existing
/// key keeps its first position and takes the last value. Unhashable keys and
/// non-dict receivers raise `TypeError`. Returns `None`.
pub(crate) fn dict_set(dict: i64, key: i64, new_value: i64) -> i64 {
    if value::dict_data(dict).is_none() {
        return type_error(format!(
            "'{}' object does not support item assignment",
            value::type_name(dict)
        ));
    }
    if unhashable_name(key).is_some() {
        return type_error(dict_key_unhashable_message(key));
    }
    if let Some(mut pairs) = value::dict_pairs_mut(dict) {
        dict_insert_barrier(dict, &mut pairs, key, new_value);
    }
    NONE
}

// Indexing

/// `object[index]` for lists, strings, tuples, dicts, bytes-likes and views.
pub(crate) fn subscript(obj: i64, index: i64) -> i64 {
    // A native container subclass instance (`class L(list)`, `class S(str)`)
    // may override `__getitem__`; the Python-level protocol takes precedence
    // over the inherited native payload before the fast paths below.
    if value::as_instance(obj).is_some() {
        if let Some(result) =
            deque_syntax_index_error(obj, index, crate::modules::collections::DequeOp::GetItem)
        {
            return result;
        }
        if let Some(item) = crate::modules::codecs::codecinfo_subscript(obj, index) {
            return item;
        }
        let entry = value::as_instance(obj)
            .and_then(|state| value::class_lookup(state.class, "__getitem__"));
        if matches!(entry, Some(value::ClassEntry::Method(_, _))) {
            let args = [index];
            return crate::core::methods::call(
                obj,
                b"__getitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
        }
    }
    // Fast path for the hot `sequence[int]` shape: an immediate integer index
    // resolves lists, strings and tuples directly, without walking the
    // slice/`re.Match`/bytearray/memoryview chain that the fully generic
    // dispatch below performs on every access.
    if value::is_int(index) {
        let raw = index >> 3;
        if let Some(items) = value::as_list(obj) {
            return match normalize_index(raw, items.len()) {
                Some(pos) => items[pos],
                None => exc::raise_with_message(INDEX_ERROR, "list index out of range"),
            };
        }
        if let Some(data) = value::as_str_data(obj) {
            // One payload lookup covers both the length and the character; the
            // earlier `str_len` + `str_char_at` shape dereferenced the object
            // twice per indexed character.
            return match normalize_index(raw, data.char_len()) {
                Some(pos) => match data.char_at(pos) {
                    Some(ch) => value::str_char_value(ch),
                    None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
                },
                None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
            };
        }
        if let Some(items) = value::as_tuple(obj) {
            return match normalize_index(raw, items.len()) {
                Some(pos) => items[pos],
                None => exc::raise_with_message(INDEX_ERROR, "tuple index out of range"),
            };
        }
    }
    // `defaultdict[key]`: the native mapping handles both integer and object
    // keys before the generic sequence/view dispatch below.
    if value::as_defaultdict(obj).is_some() {
        return crate::modules::collections::getitem(obj, index);
    }
    // `re.Match` supports `m[name_or_index]` as `m.group(...)`.
    if value::as_match(obj).is_some() {
        return crate::modules::re::match_method(obj, "group", &[index]);
    }
    // A real `slice` object indexes builtin sequences by slicing them; user
    // classes receive the slice object itself through `__getitem__`.
    if let Some((start, stop, step)) = crate::builtins::slice_bounds(index) {
        if value::as_bytearray(obj).is_some()
            || value::as_memoryview(obj).is_some()
            || value::as_list(obj).is_some()
            || value::as_str(obj).is_some()
            || value::as_bytes(obj).is_some()
            || value::as_tuple(obj).is_some()
            || value::range_bounds(obj).is_some()
        {
            return slice(obj, start, stop, step);
        }
    }
    // Checked before `as_bytes`, which also accepts a `bytearray`.
    if let Some(bytes) = value::as_bytearray(obj) {
        if value::as_bigint(index).is_some() {
            return exc::raise_with_message(INDEX_ERROR, "bytearray index out of range");
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "bytearray indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        let len = bytes.len();
        return match normalize_index(raw, len) {
            Some(pos) => crate::ops::int_result(bytes[pos] as i64),
            None => exc::raise_with_message(INDEX_ERROR, "bytearray index out of range"),
        };
    }
    if let Some(view) = value::as_memoryview(obj) {
        if view.released {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        if let Some(items) = value::as_tuple(index) {
            if items.len() > 1
                && items
                    .iter()
                    .all(|item| crate::builtins::slice_bounds(*item).is_some())
            {
                return exc::raise_with_message(
                    crate::exc::NOT_IMPLEMENTED_ERROR,
                    "memoryview: multidimensional slicing is not implemented",
                );
            }
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error("memoryview: invalid indices for memoryview".to_string());
        };
        if value::as_memoryview(obj).is_some_and(|view| view.released) {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        let Some(pos) = normalize_index(raw, view.len()) else {
            return exc::raise_with_message(INDEX_ERROR, value::MEMORYVIEW_OUT_OF_RANGE);
        };
        return match value::memoryview_get(view, pos) {
            Ok(item) => item,
            Err(message) => memoryview_error(message),
        };
    }
    if let Some(items) = value::as_list(obj) {
        if value::as_bigint(index).is_some() {
            return exc::raise_with_message(INDEX_ERROR, "list index out of range");
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "list indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        return match normalize_index(raw, items.len()) {
            Some(pos) => items[pos],
            None => exc::raise_with_message(INDEX_ERROR, "list index out of range"),
        };
    }
    if let Some(len) = value::str_len(obj) {
        if value::as_bigint(index).is_some() {
            return exc::raise_with_message(INDEX_ERROR, "string index out of range");
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "string indices must be integers, not {}",
                value::type_name(index)
            ));
        };
        return match normalize_index(raw, len) {
            Some(pos) => match value::str_char_at(obj, pos) {
                Some(ch) => ch,
                None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
            },
            None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
        };
    }
    if let Some(bytes) = value::as_bytes(obj) {
        if value::as_bigint(index).is_some() {
            return exc::raise_with_message(INDEX_ERROR, "index out of range");
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "byte indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        return match normalize_index(raw, bytes.len()) {
            // Indexing bytes yields an integer in `0..=255`.
            Some(pos) => crate::ops::int_result(bytes[pos] as i64),
            None => exc::raise_with_message(INDEX_ERROR, "index out of range"),
        };
    }
    if let Some(items) = value::as_tuple(obj) {
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "tuple indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        return match normalize_index(raw, items.len()) {
            Some(pos) => items[pos],
            None => exc::raise_with_message(INDEX_ERROR, "tuple index out of range"),
        };
    }
    if let Some(bounds) = value::range_bounds(obj) {
        return range_subscript(&bounds, index);
    }
    if let Some(dict) = value::dict_data(obj) {
        if unhashable_name(index).is_some() {
            return type_error(dict_key_unhashable_message(index));
        }
        return match dict.find(index) {
            Some(position) => dict.entries()[position].1,
            // CPython raises the key itself, so `e.args == (key,)` and the
            // message is its repr.
            None => exc::raise_key_error(index),
        };
    }
    if value::as_instance(obj).is_some() {
        // CPython's `CodecInfo` is a named tuple; positional access returns
        // the codec fields even though Hydro stores them as attributes.
        if let Some(item) = crate::modules::codecs::codecinfo_subscript(obj, index) {
            return item;
        }
        let entry = value::as_instance(obj)
            .and_then(|state| value::class_lookup(state.class, "__getitem__"));
        if entry.is_some() {
            let args = [index];
            return crate::core::methods::call(
                obj,
                b"__getitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
        }
    }
    // Builtin class values are function values at runtime (`tuple`, `list`,
    // ...), so their generic subscription (`tuple[int, ...]`, `list[str]`)
    // is resolved before the class path. A non-generic builtin (`print[int]`)
    // falls through to the usual `TypeError`.
    if let Some(alias) = crate::modules::typing::builtin_generic_subscript(obj, index) {
        return alias;
    }
    // A class value follows `type.__getitem__`'s protocol: the metaclass
    // `__getitem__` slot wins, then the class's own (possibly inherited)
    // `__class_getitem__`, then the Hydro typing/PEP 695 alias surfaces. A
    // plain class with none of those is not subscriptable, like CPython.
    if value::as_class(obj).is_some() {
        // `types.UnionType[A, B]` is a class subscript with real semantics:
        // it builds a native union value (PEP 604).
        if let Some(union) = crate::modules::types::union_subscript(obj, index) {
            return union;
        }
        // `type(C).__getitem__` is consulted first (CPython's `mp_subscript`
        // of the metatype), so a metaclass slot beats `__class_getitem__`.
        if let Some(result) = metaclass_subscript(obj, index) {
            return result;
        }
        // `C.__class_getitem__` is an implicit classmethod: CPython's
        // `type.__new__` wraps a plain function from the class body, and a
        // classmethod (including one patched in later) binds the owner.
        if let Some(entry) = value::class_lookup(obj, "__class_getitem__") {
            if let Some(callable) = class_subscript_callable(obj, entry) {
                let roots = crate::heap::root_values(&[callable, index]);
                let result = crate::builtins::call(callable, 1, &index as *const i64);
                crate::heap::release_roots(roots);
                return result;
            }
            // `__class_getitem__ = None` behaves like an absent hook.
        }
        // A PEP 695 generic class (`class C[T]`) builds a real
        // `typing._GenericAlias` carrying `__origin__`/`__args__`; the bare
        // typing parameterized aliases (`typing.Tuple[int]`) resolve here too.
        if let Some(alias) = crate::modules::typing::generic_class_subscript(obj, index) {
            return alias;
        }
        // CPython's `collections.abc` ABCs publish
        // `__class_getitem__ = classmethod(GenericAlias)`, so the parameterized
        // form is legal (and commonly used as a class base:
        // `class X(Mapping[str, str])`). Hydro stores these native ABC classes
        // without a typing hook; keep the pre-hook tolerance for exactly the
        // cached ABC class objects instead of breaking every such base.
        if let Some(name) = value::class_display_name(obj) {
            let key = format!("collections.abc.{name}");
            if crate::core::globals::registry_get(&key) == Some(obj) {
                return obj;
            }
        }
        return type_error(format!(
            "type '{}' is not subscriptable",
            value::class_display_name(obj).unwrap_or("?")
        ));
    }
    if let Some(tuple) = crate::modules::extension::ext_tuple(obj) {
        return with_root(tuple, || subscript(tuple, index));
    }
    type_error(format!(
        "'{}' object is not subscriptable",
        item_type_name(obj)
    ))
}

/// Runs `body` while `value` is a collection root.
fn with_root<T>(value: i64, body: impl FnOnce() -> T) -> T {
    let roots = crate::heap::root_values(&[value]);
    let result = body();
    crate::heap::release_roots(roots);
    result
}

/// Binds a class-namespace entry used as a subscript hook.
///
/// `owner` is the class receiving the subscript. A classmethod (or an
/// attribute holding a `classmethod` descriptor, the shape
/// `__class_getitem__ = classmethod(...)` produces) binds `owner`; a plain
/// function is a non-data descriptor and binds `owner` as `self`; a
/// staticmethod and every other callable stay unbound. `None` means "absent":
/// either the entry is `None` (CPython treats it as no hook) or a property,
/// which has no meaningful callable form here.
fn class_subscript_callable(owner: i64, entry: value::ClassEntry) -> Option<i64> {
    Some(match entry {
        value::ClassEntry::Method(kind, function) => match kind {
            hydro_ir::MethodKind::Staticmethod => function,
            // Normal functions are implicit classmethods for this protocol;
            // a declared classmethod binds the owner the same way.
            _ => value::partial_new(function, vec![owner]),
        },
        value::ClassEntry::Attr(item) => {
            if item == NONE {
                return None;
            }
            if let Some(state) = value::as_descriptor(item) {
                return Some(match state.kind {
                    value::DescriptorKind::Classmethod => {
                        value::partial_new(state.target, vec![owner])
                    }
                    value::DescriptorKind::Staticmethod => state.target,
                    _ => item,
                });
            }
            // Only a Python function binds (CPython's function `__get__`);
            // native/builtin callables are plain attributes.
            if value::as_function(item).is_some_and(|function| {
                matches!(
                    function.body,
                    value::FunctionBody::Wrapper { .. }
                        | value::FunctionBody::Host { .. }
                        | value::FunctionBody::ContextFunction { .. }
                        | value::FunctionBody::Exec { .. }
                )
            }) {
                return Some(value::partial_new(item, vec![owner]));
            }
            item
        }
    })
}

/// `C[index]` through the metaclass `__getitem__` slot.
///
/// CPython invokes `Py_TYPE(C)->tp_as_mapping->mp_subscript`, which exists
/// only when the metaclass defines `__getitem__`; it runs before
/// `__class_getitem__`. A class with the default `type` metaclass has no such
/// slot (and neither does `type`'s native class here). Returns the hook's
/// result, or `None` when no metaclass `__getitem__` applies.
fn metaclass_subscript(class: i64, index: i64) -> Option<i64> {
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        return None;
    }
    let entry = value::class_lookup(metaclass, "__getitem__")?;
    let callable = class_subscript_callable(class, entry)?;
    let roots = crate::heap::root_values(&[callable, index]);
    let result = crate::builtins::call(callable, 1, &index as *const i64);
    crate::heap::release_roots(roots);
    Some(result)
}

/// Outcome of the single-threaded exact-list store attempt shared by
/// [`local_list_set_status`] and [`local_exact_list_set`].
enum LocalListSetOutcome {
    /// The element was stored in place.
    Stored,
    /// The receiver qualified for the local exact path but the index was out
    /// of range; the caller raises the list-assignment error.
    OutOfRange,
    /// The receiver, index or heap mode does not qualify for the fast path.
    NotLocalExact,
}

/// Raises CPython's list-assignment error; cold so the hot status wrapper does
/// not inline the exception construction.
#[cold]
#[inline(never)]
fn list_assignment_index_error() -> i64 {
    exc::raise_with_message(INDEX_ERROR, "list assignment index out of range")
}

/// Attempts the local-mode exact-list store for an integer index.
///
/// `index` must be a tagged integer (`value::is_int`). Returns `Stored` after
/// writing the element, `OutOfRange` when the normalized index is outside the
/// list, and `NotLocalExact` when any fallback condition holds (shared mode,
/// non-heap/non-list object, malformed value).
#[inline(always)]
fn local_exact_list_attempt(obj: i64, index: i64, new_value: i64) -> LocalListSetOutcome {
    if crate::heap::shared_mode() {
        return LocalListSetOutcome::NotLocalExact;
    }
    let header = match unsafe { value::as_obj(obj) } {
        Some(header) if header.kind == value::KIND_LIST => header,
        _ => return LocalListSetOutcome::NotLocalExact,
    };
    let fast_len = header.fast_len;
    let fast_ptr = header.fast_ptr as *mut i64;
    match normalize_index(index >> 3, fast_len) {
        Some(pos) => {
            // SAFETY: `as_obj` verified the heap tag and non-zero address, and
            // the exact `KIND_LIST` check excludes list subclass instances
            // (which have `KIND_INSTANCE`). `fast_ptr`/`fast_len` are the
            // header's cached view of the `Vec<i64>` payload, refreshed by
            // `ContainerGuard` on every mutable payload borrow and by the
            // allocator on creation; tuples are immutable and strings are a
            // different kind. `normalize_index` only returns `Some` when
            // `fast_len > 0`, so `fast_ptr` addresses the live element buffer.
            // Local mode (`!shared_mode()`) has no concurrent marker or
            // collector thread, and no user code runs between reading the cache
            // and storing, so this exclusive write cannot alias another access.
            // Storing in place leaves length and capacity unchanged, so the
            // fast fields stay valid.
            unsafe { *fast_ptr.add(pos) = new_value };
            LocalListSetOutcome::Stored
        }
        None => LocalListSetOutcome::OutOfRange,
    }
}

/// Inlinable hot path for `list[index] = value` on an exact `KIND_LIST` in
/// local mode.
///
/// Returns `Some(NONE)` after an in-place store, or `Some(2)` after raising the
/// list-assignment `IndexError` for an out-of-range index (the internal
/// sentinel consumed by [`crate::abi::hydro_list_set`]). Returns `None` without
/// raising for every fallback condition (shared mode, non-immediate index,
/// list subclasses, non-list objects) so the caller runs the full path.
#[inline(always)]
pub(crate) fn local_list_set_status(obj: i64, index: i64, new_value: i64) -> Option<i64> {
    if !value::is_int(index) {
        return None;
    }
    match local_exact_list_attempt(obj, index, new_value) {
        LocalListSetOutcome::Stored => Some(NONE),
        LocalListSetOutcome::OutOfRange => {
            list_assignment_index_error();
            Some(2)
        }
        LocalListSetOutcome::NotLocalExact => None,
    }
}

/// In-place store into a plain exact list when the single-threaded local heap
/// needs neither a graph lock nor a write barrier.
///
/// Returns `None` for list subclasses, non-list objects, non-immediate
/// indices, shared mode, or malformed values so callers use their existing
/// guarded path. An out-of-range index raises the list-assignment error and
/// returns `Some` so callers do not fall through to a different diagnostic.
fn local_exact_list_set(obj: i64, index: i64, new_value: i64) -> Option<i64> {
    if !value::is_int(index) {
        return None;
    }
    local_exact_list_set_known_int(obj, index, new_value)
}

/// `local_exact_list_set` for a caller that already checked `value::is_int(index)`.
fn local_exact_list_set_known_int(obj: i64, index: i64, new_value: i64) -> Option<i64> {
    match local_exact_list_attempt(obj, index, new_value) {
        LocalListSetOutcome::Stored => Some(NONE),
        LocalListSetOutcome::OutOfRange => Some(list_assignment_index_error()),
        LocalListSetOutcome::NotLocalExact => None,
    }
}

/// `object[index] = value` for lists, dicts, bytearrays and writable views.
/// Always returns `None`; errors are reported through the pending exception.
pub(crate) fn subscript_set(obj: i64, index: i64, new_value: i64) -> i64 {
    if let Some(result) = local_exact_list_set(obj, index, new_value) {
        return result;
    }
    if value::as_instance(obj).is_some() {
        if let Some(result) =
            deque_syntax_index_error(obj, index, crate::modules::collections::DequeOp::SetItem)
        {
            return result;
        }
        let entry = value::as_instance(obj)
            .and_then(|state| value::class_lookup(state.class, "__setitem__"));
        if matches!(entry, Some(value::ClassEntry::Method(_, _))) {
            let args = [index, new_value];
            return crate::core::methods::call(
                obj,
                b"__setitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
        }
    }
    // A real `slice` object on a builtin mutable sequence is a slice
    // assignment (`xs[i:j] = values`); user classes receive the slice object
    // through their own `__setitem__` (handled inside [`slice_set`]).
    if let Some((start, stop, step)) = crate::builtins::slice_bounds(index) {
        return slice_set(obj, start, stop, step, new_value);
    }
    // Fast path for the hot `list[int] = value` shape: an immediate integer
    // index needs no `__index__` resolution, so it can go straight to the list
    // store without the bytearray/view/dict chain below.
    if value::is_int(index) {
        if let Some(mut items) = value::list_items_mut(obj) {
            return match normalize_index(index >> 3, items.len()) {
                Some(pos) => {
                    items[pos] = new_value;
                    crate::heap::write_barrier_edge(obj, new_value);
                    NONE
                }
                None => {
                    drop(items);
                    list_assignment_index_error()
                }
            };
        }
    }
    // Checked before `as_bytes`, which also accepts a `bytearray`.
    // `a[slice(...)] = value` (the explicit slice object path; syntax slices
    // reach the dedicated `hydro_slice_set`, but `a.__setitem__(slice(...),
    // value)` dispatches here).
    if let Some((start, stop, step)) = crate::builtins::slice_bounds(index) {
        return slice_set(obj, start, stop, step, new_value);
    }
    if value::as_bytearray(obj).is_some() {
        if crate::builtins::slice_bounds(index).is_some() && value::buffer_has_exports(obj) {
            return exc::raise_with_message(
                exc::BUFFER_ERROR,
                "Existing exports of data: object cannot be re-sized",
            );
        }
        // Resolve the index first, then the value: an `__index__` on either
        // side may clear or resize the receiver, and the bounds check must use
        // the length after that user code ran.
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "bytearray indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        if value::as_bigint(new_value).is_some() {
            return exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)");
        }
        let Some(value_index) = index_or_none(new_value) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(new_value)
            ));
        };
        let Some(byte) = u8::try_from(value_index).ok() else {
            return exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)");
        };
        let Some(length) = value::as_bytearray(obj).map(Vec::len) else {
            return type_error("bytearray assignment on a non-bytearray".to_string());
        };
        let position = match normalize_index(raw, length) {
            Some(position) => position,
            None => return exc::raise_with_message(INDEX_ERROR, "bytearray index out of range"),
        };
        // Re-borrow after the user code above.
        return match value::bytearray_bytes_mut(obj) {
            Some(bytes) => {
                bytes[position] = byte;
                NONE
            }
            None => type_error("bytearray assignment on a non-bytearray".to_string()),
        };
    }
    if let Some(view) = value::as_memoryview(obj) {
        if view.released {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        if let Some(items) = value::as_tuple(index) {
            if items.len() > 1
                && items
                    .iter()
                    .all(|item| crate::builtins::slice_bounds(*item).is_some())
            {
                return exc::raise_with_message(
                    crate::exc::NOT_IMPLEMENTED_ERROR,
                    "memoryview: multidimensional slicing is not implemented",
                );
            }
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error("memoryview: invalid indices for memoryview".to_string());
        };
        if value::as_memoryview(obj).is_some_and(|view| view.released) {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        let Some(position) = normalize_index(raw, view.len()) else {
            return exc::raise_with_message(INDEX_ERROR, value::MEMORYVIEW_OUT_OF_RANGE);
        };
        return match value::memoryview_set(view, position, new_value) {
            Ok(()) => NONE,
            Err(message) => memoryview_error(message),
        };
    }
    if value::as_list(obj).is_some() {
        if value::as_bigint(index).is_some() {
            return exc::raise_with_message(INDEX_ERROR, "list assignment index out of range");
        }
        // Resolve `__index__` before taking the graph lock: user code may
        // allocate or collect.
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "list indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        let Some(mut items) = value::list_items_mut(obj) else {
            return type_error("list assignment on a non-list".to_string());
        };
        return match normalize_index(raw, items.len()) {
            Some(pos) => {
                items[pos] = new_value;
                crate::heap::write_barrier_edge(obj, new_value);
                NONE
            }
            None => {
                drop(items);
                exc::raise_with_message(INDEX_ERROR, "list assignment index out of range")
            }
        };
    }
    if let Some(mut pairs) = value::dict_pairs_mut(obj) {
        if unhashable_name(index).is_some() {
            drop(pairs);
            return type_error(dict_key_unhashable_message(index));
        }
        let builtins = crate::modules::testinternalcapi::is_builtins_namespace(obj);
        dict_insert_barrier(obj, &mut pairs, index, new_value);
        if builtins {
            crate::modules::testinternalcapi::note_rare_builtin_dict();
        }
        return NONE;
    }
    if value::as_defaultdict(obj).is_some() {
        return crate::modules::collections::setitem(obj, index, new_value);
    }
    if value::as_instance(obj).is_some() {
        let entry = value::as_instance(obj)
            .and_then(|state| value::class_lookup(state.class, "__setitem__"));
        if entry.is_some() {
            let args = [index, new_value];
            return crate::core::methods::call(
                obj,
                b"__setitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
        }
    }
    type_error(format!(
        "'{}' object does not support item assignment",
        item_type_name(obj)
    ))
}

/// `del object[index]` for lists and dicts. Always returns `None`; errors are
/// reported through the pending exception.
///
/// A list index out of range raises `IndexError`, a missing dict key
/// `KeyError` (with the key's `repr`) and every other receiver `TypeError`.
pub(crate) fn delete_subscript(obj: i64, index: i64) -> i64 {
    if let Some((start, stop, step)) = crate::builtins::slice_bounds(index) {
        return delete_slice(obj, start, stop, step);
    }
    // Deleting a bytearray element shrinks the sequence; memoryview elements
    // are fixed-size slots, so deletion is rejected like Python does.
    if value::as_bytearray(obj).is_some() {
        if value::buffer_has_exports(obj) {
            return exc::raise_with_message(
                exc::BUFFER_ERROR,
                "Existing exports of data: object cannot be re-sized",
            );
        }
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "bytearray indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        let Some(position) = normalize_index(raw, value::as_bytearray(obj).map_or(0, Vec::len))
        else {
            return exc::raise_with_message(INDEX_ERROR, "bytearray index out of range");
        };
        return match value::bytearray_bytes_mut(obj) {
            Some(bytes) => {
                bytes.remove(position);
                NONE
            }
            None => type_error("bytearray deletion on a non-bytearray".to_string()),
        };
    }
    if crate::modules::array_mod::is_array(obj) {
        return crate::modules::array_mod::delete_item(obj, index);
    }
    if value::as_memoryview(obj).is_some() {
        return type_error("'memoryview' object does not support item deletion".to_string());
    }
    if value::as_list(obj).is_some() {
        let Some(raw) = index_or_none(index) else {
            if exc::pending() {
                return NONE;
            }
            return type_error(format!(
                "list indices must be integers or slices, not {}",
                value::type_name(index)
            ));
        };
        let Some(mut items) = value::list_items_mut(obj) else {
            return type_error("list deletion on a non-list".to_string());
        };
        return match normalize_index(raw, items.len()) {
            Some(pos) => {
                items.remove(pos);
                NONE
            }
            None => {
                drop(items);
                exc::raise_with_message(INDEX_ERROR, "list assignment index out of range")
            }
        };
    }
    if let Some(mut dict) = value::dict_pairs_mut(obj) {
        if unhashable_name(index).is_some() {
            drop(dict);
            return type_error(dict_key_unhashable_message(index));
        }
        let builtins = crate::modules::testinternalcapi::is_builtins_namespace(obj);
        return match dict.remove(index) {
            Some(_) => {
                if builtins {
                    crate::modules::testinternalcapi::note_rare_builtin_dict();
                }
                NONE
            }
            // Python's `KeyError` message is the repr of the missing key; the
            // payload also keeps the key object itself. The guard must be
            // released before the exception allocates.
            None => {
                drop(dict);
                exc::raise_key_error(index)
            }
        };
    }
    if value::as_defaultdict(obj).is_some() {
        return crate::modules::collections::delitem(obj, index);
    }
    if value::as_instance(obj).is_some() {
        if let Some(result) =
            deque_syntax_index_error(obj, index, crate::modules::collections::DequeOp::DelItem)
        {
            return result;
        }
        let entry = value::as_instance(obj)
            .and_then(|state| value::class_lookup(state.class, "__delitem__"));
        if entry.is_some() {
            let args = [index];
            return crate::core::methods::call(
                obj,
                b"__delitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
        }
    }
    type_error(format!(
        "'{}' object does not support item deletion",
        item_type_name(obj)
    ))
}

/// Maps a Python index (possibly negative) into `0..len`.
/// `PyNumber_Index`-style conversion used by subscripts and slice bounds.
///
/// Exact integers (and out-of-range big integers, which raise `OverflowError`)
/// pass through. Objects defining `__index__` run it, and a non-integer result
/// raises the protocol `TypeError`. `None` without a pending exception means
/// the value is not indexable at all, so the caller keeps its own wording
/// (`list indices must be integers or slices, not X`).
pub(crate) fn index_or_none(v: i64) -> Option<i64> {
    if let Some(n) = value::as_integer(v) {
        return Some(n);
    }
    // An int subclass instance is still a `PyLong` to `PyNumber_Index`: its
    // underlying value is used without consulting an overridden `__index__`.
    if let Some(payload) = value::scalar_payload(v) {
        if payload != v {
            if let Some(n) = value::as_integer(payload) {
                return Some(n);
            }
            if let Some(n) = value::as_bigint(payload) {
                return match i64::try_from(n) {
                    Ok(n) => Some(n),
                    Err(_) => {
                        exc::raise_with_message(
                            exc::OVERFLOW_ERROR,
                            "Python int too large to convert to C ssize_t",
                        );
                        None
                    }
                };
            }
        }
    }
    if let Some(n) = value::as_bigint(v) {
        return match i64::try_from(n) {
            Ok(n) => Some(n),
            Err(_) => {
                exc::raise_with_message(
                    exc::OVERFLOW_ERROR,
                    "Python int too large to convert to C ssize_t",
                );
                None
            }
        };
    }
    if value::as_instance(v).is_none() && value::as_class(v).is_none() {
        return None;
    }
    let result = crate::core::methods::call(
        v,
        b"__index__".as_ptr(),
        "__index__".len(),
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return None;
        }
        return None;
    }
    match value::as_integer(result) {
        Some(n) => Some(n),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "__index__ returned non-int (type {})",
                    value::type_name_of(result)
                ),
            );
            None
        }
    }
}

/// `PyNumber_Index` for a range index or slice bound, preserving the exact
/// value beyond `i64`.
///
/// `Ok(None)` means the value is not indexable, so the caller keeps its own
/// wording; `Err(())` means the `__index__` call raised and its exception is
/// pending. A range can hold up to `2^64 - 1` members, so an index of
/// `sys.maxsize + 1` must stay exact; integers beyond `i128` saturate far
/// outside every range length, which is the only distinction the caller needs.
fn range_index_value(v: i64) -> Result<Option<i128>, ()> {
    if let Some(n) = value::as_integer(v) {
        return Ok(Some(n as i128));
    }
    // A heap `BigInt` (including the payload of an `int` subclass) keeps its
    // exact value where it fits.
    if let Some(n) = value::as_bigint(v) {
        return Ok(Some(value::bigint_to_i128_saturating(n)));
    }
    if value::as_instance(v).is_none() && value::as_class(v).is_none() {
        return Ok(None);
    }
    let result = crate::core::methods::call(
        v,
        b"__index__".as_ptr(),
        "__index__".len(),
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return Ok(None);
        }
        return Err(());
    }
    if let Some(n) = value::as_integer(result) {
        return Ok(Some(n as i128));
    }
    if let Some(n) = value::as_bigint(result) {
        return Ok(Some(value::bigint_to_i128_saturating(n)));
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "__index__ returned non-int (type {})",
            value::type_name_of(result)
        ),
    );
    Err(())
}

/// `PyNumber_Index` with the exact arbitrary-precision result.
///
/// `Ok(None)` means the value is not indexable, so the caller keeps its own
/// wording; `Err(())` means the conversion raised and its exception is
/// pending. Exact `int`s (including `bool`, `int` subclasses and heap
/// `BigInt`s) are used directly; anything else must provide `__index__`
/// returning an exact integer.
pub(crate) fn index_bigint(v: i64) -> Result<Option<BigInt>, ()> {
    if let Some(n) = value::to_bigint(v) {
        return Ok(Some(n));
    }
    if value::as_instance(v).is_none() && value::as_class(v).is_none() {
        return Ok(None);
    }
    let result = crate::core::methods::call(
        v,
        b"__index__".as_ptr(),
        "__index__".len(),
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return Ok(None);
        }
        return Err(());
    }
    match value::to_bigint(result) {
        Some(n) => Ok(Some(n)),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "__index__ returned non-int (type {})",
                    value::type_name_of(result)
                ),
            );
            Err(())
        }
    }
}

/// `range[index]`, CPython's `range_subscript`.
///
/// The index may be any Python integer and is compared with the exact length;
/// the selected member is `start + index * step` computed exactly. The `i64`
/// bound triple keeps the allocation-free `i128` path, and the big payload
/// does the full arbitrary-precision arithmetic.
fn range_subscript(bounds: &value::RangeBounds, index: i64) -> i64 {
    if let Some((start, stop, step)) = bounds.small() {
        // An index of `sys.maxsize + 1` still selects a member of a longer
        // range. An integer too large for `i128` saturates far outside any
        // range length, which keeps the `IndexError` decision exact.
        let raw = match range_index_value(index) {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                return type_error(format!(
                    "range indices must be integers or slices, not {}",
                    value::type_name(index)
                ))
            }
            // The `__index__` call itself failed; its exception is pending.
            Err(()) => return NONE,
        };
        let length = value::range_length_u128(start, stop, step) as i128;
        let position = if raw < 0 {
            raw.checked_add(length)
        } else {
            Some(raw)
        };
        let Some(position) = position.filter(|position| *position >= 0 && *position < length)
        else {
            return exc::raise_with_message(INDEX_ERROR, "range object index out of range");
        };
        // A range element is `start + position * step`; `position < length`
        // bounds the product by the range's own span, so the `i128`
        // computation cannot overflow for `i64` bounds.
        let element = start as i128 + position * step as i128;
        return match i64::try_from(element) {
            Ok(element) => crate::ops::int_result(element),
            Err(_) => value::bigint_new(BigInt::from(element)),
        };
    }
    let raw = match index_bigint(index) {
        Ok(Some(raw)) => raw,
        Ok(None) => {
            return type_error(format!(
                "range indices must be integers or slices, not {}",
                value::type_name(index)
            ))
        }
        Err(()) => return NONE,
    };
    let length = bounds.length();
    let position = if raw.sign() == Sign::Minus {
        raw + &length
    } else {
        raw
    };
    if position.sign() == Sign::Minus || position >= length {
        return exc::raise_with_message(INDEX_ERROR, "range object index out of range");
    }
    value::bigint_new(bounds.item(&position))
}

/// `list[index]` for an operand the frontend proved is a `list`.
///
/// The typed path skips the receiver-kind chain of [`subscript`]; anything that
/// is not actually a list (a value whose static type was wrong) falls back to
/// the generic path and raises exactly the Python error CPython would.
pub(crate) fn list_get(obj: i64, index: i64) -> i64 {
    // A list subclass instance may override `__getitem__`; let the subscript
    // protocol dispatch before the inherited list payload is read directly.
    if value::as_instance(obj).is_some() {
        return subscript(obj, index);
    }
    if value::is_int(index) {
        if let Some(items) = value::as_list(obj) {
            return match normalize_index(index >> 3, items.len()) {
                Some(pos) => items[pos],
                None => exc::raise_with_message(INDEX_ERROR, "list index out of range"),
            };
        }
    }
    subscript(obj, index)
}

/// Whether every byte of `source` is zero, scanned in 16-byte blocks.
fn bytes_all_zero(source: &[u8]) -> bool {
    let mut index = 0usize;
    let mut seen = 0u64;
    let ptr = source.as_ptr();
    while index + 16 <= source.len() {
        // SAFETY: `index + 16 <= source.len()` and the unaligned reads stay
        // within the slice for both words.
        unsafe {
            seen |= std::ptr::read_unaligned(ptr.add(index) as *const u64);
            seen |= std::ptr::read_unaligned(ptr.add(index + 8) as *const u64);
        }
        index += 16;
    }
    while index + 8 <= source.len() {
        // SAFETY: `index + 8 <= source.len()`, as above.
        unsafe {
            seen |= std::ptr::read_unaligned(ptr.add(index) as *const u64);
        }
        index += 8;
    }
    while index < source.len() {
        // SAFETY: `index < source.len()`.
        seen |= u64::from(unsafe { *ptr.add(index) });
        index += 1;
    }
    seen == 0
}

#[cfg(target_arch = "x86_64")]
/// Clears every `stride`-th byte (stride 2 or 3) starting at `start`, for the
/// zero-source bytearray idiom; returns the number of positions handled.
///
/// # Safety
/// `dst` must point at the start of a writable allocation with at least
/// `start + (valid - 1) * stride + 1` bytes.
unsafe fn zero_small_stride(dst: *mut u8, start: usize, stride: usize, valid: usize) -> usize {
    use std::arch::x86_64::{__m128i, _mm_and_si128, _mm_loadu_si128, _mm_storeu_si128};
    if valid == 0 || stride == 0 {
        return 0;
    }
    let span = (valid - 1) * stride + 1;
    let blocks = span / 16;
    if blocks == 0 {
        return 0;
    }
    let mut masks = [[0xFFu8; 16]; 3];
    for (phase, mask) in masks.iter_mut().enumerate().take(stride) {
        let shift = (phase * 16) % stride;
        for (offset, byte) in mask.iter_mut().enumerate() {
            if (shift + offset).is_multiple_of(stride) {
                *byte = 0;
            }
        }
    }
    let base = unsafe { dst.add(start) };
    let apply = |ptr: *mut u8, mask: __m128i| {
        // SAFETY: the block lies fully inside the validated destination range.
        unsafe {
            let value = _mm_loadu_si128(ptr as *const __m128i);
            let kept = _mm_and_si128(value, mask);
            _mm_storeu_si128(ptr as *mut __m128i, kept);
        }
    };
    let mut block = 0usize;
    let mut ptr = base;
    if stride == 2 {
        let mask = unsafe { _mm_loadu_si128(masks[0].as_ptr() as *const __m128i) };
        while block + 4 <= blocks {
            apply(ptr, mask);
            apply(ptr.wrapping_add(16), mask);
            apply(ptr.wrapping_add(32), mask);
            apply(ptr.wrapping_add(48), mask);
            ptr = ptr.wrapping_add(64);
            block += 4;
        }
        while block < blocks {
            apply(ptr, mask);
            ptr = ptr.wrapping_add(16);
            block += 1;
        }
    } else {
        let m0 = unsafe { _mm_loadu_si128(masks[0].as_ptr() as *const __m128i) };
        let m1 = unsafe { _mm_loadu_si128(masks[1].as_ptr() as *const __m128i) };
        let m2 = unsafe { _mm_loadu_si128(masks[2].as_ptr() as *const __m128i) };
        while block + 3 <= blocks {
            apply(ptr, m0);
            apply(ptr.wrapping_add(16), m1);
            apply(ptr.wrapping_add(32), m2);
            ptr = ptr.wrapping_add(48);
            block += 3;
        }
        let mut phase = 0usize;
        while block < blocks {
            let mask = match phase {
                0 => m0,
                1 => m1,
                _ => m2,
            };
            apply(ptr, mask);
            ptr = ptr.wrapping_add(16);
            phase += 1;
            if phase == 3 {
                phase = 0;
            }
            block += 1;
        }
    }
    let full = blocks * 16;
    (full - 1) / stride + 1
}

/// `list[start:stop:step]` for an operand the frontend proved is a `list`.
///
/// The typed fast path handles an exact list whose bounds are immediate
/// integers or `None`; every other receiver (a list subclass, a custom
/// `__getitem__`, a lazy range, a string, ...) and every bound that needs
/// `__index__` or arbitrary-precision conversion falls back to [`slice`] so
/// the protocol, error precedence and messages are unchanged.
pub(crate) fn list_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    if value::as_instance(obj).is_none() {
        if let Some(items) = value::as_list(obj) {
            return match slice_sequence_values(items, start, stop, step) {
                Ok(values) => value::list_new(values),
                Err(err) => slice_error(err),
            };
        }
    }
    slice(obj, start, stop, step)
}

/// `tuple[start:stop:step]` for an operand the frontend proved is a `tuple`.
///
/// Mirrors [`list_slice`]: only exact tuples take the native payload path,
/// everything else falls back to [`slice`].
pub(crate) fn tuple_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    if value::as_instance(obj).is_none() {
        if let Some(items) = value::as_tuple(obj) {
            return match slice_sequence_values(items, start, stop, step) {
                Ok(values) => value::tuple_new(values),
                Err(err) => slice_error(err),
            };
        }
    }
    slice(obj, start, stop, step)
}

/// `tuple[index]` for an operand the frontend proved is a `tuple`.
///
/// An immediate integer index into an exact tuple reads the payload directly;
/// out-of-range indices and every other receiver fall back to [`subscript`]
/// so the exact error wording and `__getitem__`/`__index__` protocols stay
/// unchanged.
pub(crate) fn tuple_get(obj: i64, index: i64) -> i64 {
    if value::is_int(index) && value::as_instance(obj).is_none() {
        if let Some(items) = value::as_tuple(obj) {
            if let Some(pos) = normalize_index(index >> 3, items.len()) {
                return items[pos];
            }
        }
    }
    subscript(obj, index)
}

/// `list[index] = value` for a proved `list` operand.
pub(crate) fn list_set(obj: i64, index: i64, new_value: i64) -> i64 {
    // A list subclass instance owns a list payload but may override
    // `__setitem__`; dispatch through the subscript protocol before touching
    // the inherited payload directly.
    if value::as_instance(obj).is_some() {
        return subscript_set(obj, index, new_value);
    }
    if value::is_int(index) {
        if let Some(result) = local_exact_list_set_known_int(obj, index, new_value) {
            return result;
        }
        if let Some(mut items) = value::list_items_mut(obj) {
            return match normalize_index(index >> 3, items.len()) {
                Some(pos) => {
                    items[pos] = new_value;
                    crate::heap::write_barrier_edge(obj, new_value);
                    NONE
                }
                None => {
                    drop(items);
                    list_assignment_index_error()
                }
            };
        }
    }
    subscript_set(obj, index, new_value)
}

/// `str[index]` for a proved `str` operand. Returns the interned one-character
/// string (see `value::str_char_at`), so a text loop performs no allocation.
pub(crate) fn str_index(obj: i64, index: i64) -> i64 {
    if value::is_int(index) {
        if let Some(len) = value::str_len(obj) {
            return match normalize_index(index >> 3, len) {
                Some(pos) => match value::str_char_at(obj, pos) {
                    Some(ch) => ch,
                    None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
                },
                None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
            };
        }
    }
    subscript(obj, index)
}

#[inline]
pub(crate) fn normalize_index(index: i64, len: usize) -> Option<usize> {
    let len = len as i64;
    let index = if index < 0 {
        index.checked_add(len)?
    } else {
        index
    };
    if index < 0 || index >= len {
        None
    } else {
        Some(index as usize)
    }
}

fn type_error(message: String) -> i64 {
    exc::raise_with_message(TYPE_ERROR, &message)
}

/// Decodes a Python value as one byte (`0..=255`); `None` when it is not an
/// in-range integer.
pub(crate) fn byte_value(v: i64) -> Option<u8> {
    value::as_integer(v).and_then(|n| u8::try_from(n).ok())
}

/// Maps a `MemoryViewState` error message to the tagged Python exception.
///
/// A released view is a `ValueError`, a read-only write is a `TypeError`
/// ("cannot modify read-only memory") and an out-of-range index is an
/// `IndexError`, matching CPython.
pub(crate) fn memoryview_error(message: &'static str) -> i64 {
    if message == value::MEMORYVIEW_RELEASED {
        exc::raise_with_message(VALUE_ERROR, message)
    } else if message == value::MEMORYVIEW_OUT_OF_RANGE {
        exc::raise_with_message(INDEX_ERROR, message)
    } else {
        exc::raise_with_message(TYPE_ERROR, message)
    }
}

/// Length of a bytes-like exporter, `0` when it is not bytes-like.
fn as_bytes_len(buffer: i64) -> usize {
    value::as_bytes(buffer).map_or(0, |bytes| bytes.len())
}

// Slicing

/// Why a slice's bounds could not be decoded.
pub(crate) enum SliceError {
    /// A bound was neither an integer nor `None`.
    Type,
    /// `step == 0`.
    Step,
}

/// `object[start:stop:step]` for lists, strings, tuples, bytes-likes, ranges
/// and user instances.
///
/// `start`, `stop` and `step` are tagged values; [`NONE`] means the argument
/// was omitted. Python's `slice.indices` rules are reproduced exactly
/// (clamping and negative bounds); the result is always a new object. A range
/// slice is a new range (CPython returns a range, not a list). A user
/// instance goes through its `__getitem__` with a real `slice` object, so the
/// sequence protocol sees exactly what CPython passes.
pub(crate) fn slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    if let Some(bounds) = value::range_bounds(obj) {
        // A range stores arbitrary-precision bounds and its length can exceed
        // `usize`, so the range path uses exact `BigInt` arithmetic instead of
        // the `usize`-bounded generic slicing below.
        return range_slice(&bounds, start, stop, step);
    }
    if let Some(items) = value::as_list(obj) {
        return match slice_sequence_values(items, start, stop, step) {
            Ok(values) => value::list_new(values),
            Err(err) => slice_error(err),
        };
    }
    if let Some(items) = value::as_tuple(obj) {
        return match slice_sequence_values(items, start, stop, step) {
            Ok(values) => value::tuple_new(values),
            Err(err) => slice_error(err),
        };
    }
    if let Some(data) = value::as_str_data(obj) {
        let (start, stop, step) = match slice_indices(start, stop, step, data.char_len()) {
            Ok(bounds) => bounds,
            Err(err) => return slice_error(err),
        };
        if step != 1 && step != 0 && data.is_ascii() {
            return str_slice_ascii(data, start, stop, step);
        }
        return value::str_alloc(str_slice_text(data, start, stop, step));
    }
    // Checked before `as_bytes`, which also accepts a `bytearray`.
    if let Some(bytes) = value::as_bytearray(obj) {
        let (start, stop, step) = match slice_indices(start, stop, step, bytes.len()) {
            Ok(bounds) => bounds,
            Err(err) => return slice_error(err),
        };
        let mut out = Vec::new();
        for pos in slice_positions(start, stop, step) {
            out.push(bytes[pos]);
        }
        return value::bytearray_new(out);
    }
    if let Some(view) = value::as_memoryview(obj) {
        if view.released {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        let (start, stop, step) = match slice_indices(start, stop, step, view.len()) {
            Ok(bounds) => bounds,
            Err(err) => return slice_error(err),
        };
        let positions = slice_positions(start, stop, step);
        if positions.is_empty() {
            // No visible element, so the exact origin is unobservable; keep a
            // valid window instead of a negative offset.
            return value::memoryview_view(
                view.buffer,
                view.offset.min(as_bytes_len(view.buffer)),
                0,
                view.stride,
                view.format,
                Vec::new(),
                Some(view.readonly),
            );
        }
        let first = positions[0] as i128;
        let offset = view.offset as i128 + first * view.stride as i128;
        let stride = view.stride as i128 * step as i128;
        let Ok(offset) = usize::try_from(offset) else {
            return exc::raise_with_message(INDEX_ERROR, value::MEMORYVIEW_OUT_OF_RANGE);
        };
        let Ok(stride) = isize::try_from(stride) else {
            return exc::raise_with_message(INDEX_ERROR, value::MEMORYVIEW_OUT_OF_RANGE);
        };
        return value::memoryview_view(
            view.buffer,
            offset,
            positions.len(),
            stride,
            view.format,
            Vec::new(),
            Some(view.readonly),
        );
    }
    if let Some(bytes) = value::as_bytes(obj) {
        let (start, stop, step) = match slice_indices(start, stop, step, bytes.len()) {
            Ok(bounds) => bounds,
            Err(err) => return slice_error(err),
        };
        let mut out = Vec::new();
        for pos in slice_positions(start, stop, step) {
            out.push(bytes[pos]);
        }
        return value::bytes_new(out);
    }
    if let Some(result) = instance_slice_get(obj, start, stop, step) {
        return result;
    }
    if value::dict_data(obj).is_some() {
        // Python has no slice keys, and a `slice` is unhashable.
        return type_error(unhashable_message("slice"));
    }
    if let Some(tuple) = crate::modules::extension::ext_tuple(obj) {
        return with_root(tuple, || slice(tuple, start, stop, step));
    }
    type_error(format!(
        "'{}' object is not subscriptable",
        item_type_name(obj)
    ))
}

/// Strided slice of ASCII text allocated directly as an ASCII string object
/// (no metadata rescan). Bounds are the already-clamped `slice_indices`
/// output; `step` is nonzero.
fn str_slice_ascii(data: &value::StrData, start: i64, stop: i64, step: i64) -> i64 {
    let bytes = data.as_str().as_bytes();
    let len = bytes.len() as i64;
    let (first, last) = if step > 0 {
        (start.max(0), stop.min(len))
    } else {
        (start.min(len - 1), stop.max(-1))
    };
    let count = if step > 0 {
        if first >= last {
            0
        } else {
            (last - first - 1) / step + 1
        }
    } else if first <= last {
        0
    } else {
        (first - last - 1) / (-step) + 1
    };
    let count = count as usize;
    let mut out: Vec<u8> = Vec::with_capacity(count);
    if step > 0 {
        let source = &bytes[first as usize..];
        let step = step as usize;
        if step == 2 {
            out.extend(source.chunks(2).take(count).map(|pair| pair[0]));
        } else {
            out.extend(source.iter().step_by(step).take(count).copied());
        }
    } else {
        let mut index = first as usize;
        let step = (-step) as usize;
        for _ in 0..count {
            out.push(bytes[index]);
            index = index.wrapping_sub(step);
        }
    }
    // SAFETY: every byte comes from ASCII text.
    let text = unsafe { String::from_utf8_unchecked(out) };
    value::str_alloc_known_ascii(text)
}

/// Copies the characters of `start..stop` (with the already-clamped bounds and
/// step) out of a string payload.
///
/// Step 1 on ASCII text is a plain byte-range copy; non-ASCII text uses the
/// cached char→byte offset table, so a slice never rescans the whole string.
/// Step values other than 1 visit only their own positions.
fn str_slice_text(data: &value::StrData, start: i64, stop: i64, step: i64) -> String {
    if step == 1 {
        let start = start.max(0);
        let stop = stop.max(0);
        if start >= stop {
            return String::new();
        }
        if let Some(range) = data.char_range(start as usize, stop as usize) {
            return data.as_str()[range].to_owned();
        }
    }
    let mut out = String::new();
    let mut index = start;
    if step > 0 {
        while index < stop {
            if index < 0 {
                break;
            }
            let Some(ch) = data.char_at(index as usize) else {
                break;
            };
            out.push(ch);
            index = match index.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    } else {
        while index > stop {
            if index < 0 {
                break;
            }
            let Some(ch) = data.char_at(index as usize) else {
                break;
            };
            out.push(ch);
            index = match index.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    }
    out
}

/// Raises CPython's sequence-subscript `TypeError` when a non-integer index
/// reaches a deque whose class resolves `op` to the native method. Exact
/// deques and subclasses inheriting the native slot get the syntax wording;
/// overridden slots return `None` and keep their override path. Direct dunder
/// calls keep the descriptor's interpret-as-integer wording.
fn deque_syntax_index_error(
    obj: i64,
    index: i64,
    op: crate::modules::collections::DequeOp,
) -> Option<i64> {
    if value::as_integer(index).is_some() {
        return None;
    }
    if !crate::modules::collections::deque_syntax_slot_native(obj, op) {
        return None;
    }
    Some(type_error(format!(
        "sequence index must be integer, not '{}'",
        item_type_name(index)
    )))
}

/// [`deque_syntax_index_error`] for slice syntax, whose index is always a
/// `slice` object.
fn deque_slice_syntax_error(obj: i64, op: crate::modules::collections::DequeOp) -> Option<i64> {
    if !crate::modules::collections::deque_syntax_slot_native(obj, op) {
        return None;
    }
    Some(type_error(
        "sequence index must be integer, not 'slice'".to_string(),
    ))
}

/// `obj[start:stop:step]` for a user instance that defines `__getitem__`.
///
/// The protocol receives a real `slice` object carrying the three bounds, so a
/// class implementing the sequence protocol (or an extension wrapping an array
/// library) sees exactly what CPython passes. Returns `None` when `obj` is not
/// an instance with a `__getitem__` method, letting [`slice`] report its usual
/// error.
fn instance_slice_get(obj: i64, start: i64, stop: i64, step: i64) -> Option<i64> {
    if let Some(result) =
        deque_slice_syntax_error(obj, crate::modules::collections::DequeOp::GetItem)
    {
        return Some(result);
    }
    value::as_instance(obj).and_then(|state| value::class_lookup(state.class, "__getitem__"))?;
    // The slice object and the bounds must survive the user call, which may
    // allocate and collect.
    let bounds = crate::heap::root_values(&[start, stop, step]);
    let index = crate::core::builtins::slice_new(&[start, stop, step]);
    let roots = crate::heap::root_values(&[index]);
    let args = [index];
    let result =
        crate::core::methods::call(obj, b"__getitem__".as_ptr(), 11, args.len(), args.as_ptr());
    crate::heap::release_roots(roots);
    crate::heap::release_roots(bounds);
    Some(result)
}

/// `obj[start:stop:step] = value` for a user instance that defines
/// `__setitem__`. The call receives a real `slice` object, matching CPython's
/// item-assignment protocol. Returns `None` when `obj` is not an instance with
/// a `__setitem__` method so [`slice_set`] reports its usual error.
fn instance_slice_set(obj: i64, start: i64, stop: i64, step: i64, new_value: i64) -> Option<i64> {
    if let Some(result) =
        deque_slice_syntax_error(obj, crate::modules::collections::DequeOp::SetItem)
    {
        return Some(result);
    }
    value::as_instance(obj).and_then(|state| value::class_lookup(state.class, "__setitem__"))?;
    // The slice object, the bounds and the right-hand side must survive the
    // user call, which may allocate and collect.
    let bounds = crate::heap::root_values(&[start, stop, step, new_value]);
    let index = crate::core::builtins::slice_new(&[start, stop, step]);
    let roots = crate::heap::root_values(&[index]);
    let args = [index, new_value];
    let result =
        crate::core::methods::call(obj, b"__setitem__".as_ptr(), 11, args.len(), args.as_ptr());
    crate::heap::release_roots(roots);
    crate::heap::release_roots(bounds);
    Some(result)
}

/// `del obj[start:stop:step]` for a user instance that defines `__delitem__`.
///
/// CPython's slice deletion is `mp_ass_subscript` with a `slice` key, so the
/// class receives a real `slice` object through the same slot as
/// `del obj[1]`. Returns `None` when `obj` is not an instance with a
/// `__delitem__` method, letting [`delete_slice`] report its usual error.
fn instance_slice_delete(obj: i64, start: i64, stop: i64, step: i64) -> Option<i64> {
    if let Some(result) =
        deque_slice_syntax_error(obj, crate::modules::collections::DequeOp::DelItem)
    {
        return Some(result);
    }
    value::as_instance(obj).and_then(|state| value::class_lookup(state.class, "__delitem__"))?;
    // The slice object and its bounds must survive the user call, which may
    // allocate and collect.
    let bounds = crate::heap::root_values(&[start, stop, step]);
    let index = crate::core::builtins::slice_new(&[start, stop, step]);
    let roots = crate::heap::root_values(&[index]);
    let args = [index];
    let result =
        crate::core::methods::call(obj, b"__delitem__".as_ptr(), 11, args.len(), args.as_ptr());
    crate::heap::release_roots(roots);
    crate::heap::release_roots(bounds);
    Some(result)
}

/// The type name CPython uses in an item-protocol error: a user instance is
/// named by its class (`'AllTests' object ...`), everything else by its
/// builtin type (`'type'` for a class object, `'int'` for an integer).
fn item_type_name(v: i64) -> &'static str {
    value::instance_class_name(v).unwrap_or_else(|| value::type_name(v))
}

/// `object[start:stop:step] = value` for lists, `bytearray`, `memoryview` and
/// user instances.
///
/// `start`, `stop` and `step` are tagged values; [`NONE`] means the argument
/// was omitted. Bounds follow Python's `slice.indices` exactly. A `step` of 1
/// splices the materialised right-hand side into the list (any length); any
/// other step replaces the visited positions and requires exactly as many
/// values as there are positions, otherwise `ValueError`.
///
/// Strings, bytes and tuples are immutable (`TypeError`); a dict reports the
/// unhashable `slice` key like a slice read. A user instance goes through its
/// `__setitem__` with a real `slice` object. The right-hand side may be any
/// iterable and is materialised before the target is changed, so
/// `xs[:] = xs` works. Every inserted edge publishes a GC insertion barrier
/// while the list is locked. Returns `None`; errors are reported through the
/// pending exception.
pub(crate) fn slice_set(obj: i64, start: i64, stop: i64, step: i64, new_value: i64) -> i64 {
    if let Some(view) = value::as_memoryview(obj) {
        return memoryview_slice_set(view, start, stop, step, new_value);
    }
    if value::as_bytearray(obj).is_some() || value::as_memoryview(obj).is_some() {
        if value::buffer_has_exports(obj) {
            return exc::raise_with_message(
                exc::BUFFER_ERROR,
                "Existing exports of data: object cannot be re-sized",
            );
        }
        if let Err(err) = validate_slice_args(start, stop, step) {
            let _ = slice_error(err);
            return NONE;
        }
        // `bytes`/`bytearray`/buffer sources (the sieve idiom
        // `a[i*i::i] = bytes(n)`) are used directly; the generic path would
        // box every byte and walk the iterator protocol one element at a time.
        let bytes = match bytearray_slice_rhs_bytes(new_value, obj) {
            Some(bytes) => bytes,
            None => return NONE,
        };
        let Some(len) = value::as_bytearray(obj).map(|bytes| bytes.len()) else {
            return NONE;
        };
        let Ok((start, stop, step)) = slice_indices_for_len(start, stop, step, len) else {
            return NONE;
        };
        let Some(target) = value::bytearray_bytes_mut(obj) else {
            return NONE;
        };
        if step == 1 {
            let stop = stop.max(start);
            let low = (start as usize).min(target.len());
            let high = (stop as usize).min(target.len()).max(low);
            if bytes.len() == high - low {
                target[low..high].copy_from_slice(&bytes);
            } else {
                target.splice(low..high, bytes.iter().copied());
            }
            return NONE;
        }
        let count = slice_position_count(start, stop, step);
        if count != bytes.len() {
            let _ = exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "attempt to assign bytes of size {} to extended slice of size {}",
                    bytes.len(),
                    count
                ),
            );
            return NONE;
        }
        // Matching the position count means every position computed from the
        // clamped bounds is inside the target. Recompute how many leading
        // positions also fit the length observed under the mutable borrow, so
        // a defensive shrink still stops at the first out-of-range slot like
        // the previous `get_mut` loop did. The write loop then needs no
        // per-byte bounds check: `position` stays in `0..available` for every
        // written index (ascending for `step > 0`, descending for `step < 0`).
        let available = target.len();
        let valid = if step > 0 {
            if start < 0 || start as usize >= available {
                0
            } else {
                let fits = ((available - 1 - start as usize) / step as usize) + 1;
                count.min(fits)
            }
        } else if start < 0 || start as usize >= available {
            0
        } else {
            let stride = -(step as i128);
            let fits = (i128::from(start) / stride + 1).min(usize::MAX as i128) as usize;
            count.min(fits)
        };
        let source: &[u8] = &bytes;
        if valid > 0 {
            let dst = target.as_mut_ptr();
            let mut position = start;
            let mut index = 0usize;
            if bytes_all_zero(source) {
                // `bytes(count)` zero fills dominate the sieve idiom: skip
                // loading the source for every strided destination write.
                let delta = step as isize;
                #[cfg(target_arch = "x86_64")]
                if (step == 2 || step == 3) && valid > 0 {
                    // SAFETY: `start` and every selected stride position are
                    // within the validated target range (see `valid` above).
                    index = unsafe { zero_small_stride(dst, start as usize, step as usize, valid) };
                }
                if index < valid {
                    let offset = if step > 0 {
                        start as usize + index * step as usize
                    } else {
                        start as usize
                    };
                    let mut ptr = unsafe { dst.add(offset) };
                    while index + 4 <= valid {
                        // SAFETY: `ptr` starts at a validated destination index and
                        // each advance lands on the next validated index (see
                        // `valid` above); the final wrapping_offset is unused.
                        unsafe {
                            *ptr = 0;
                            ptr = ptr.wrapping_offset(delta);
                            *ptr = 0;
                            ptr = ptr.wrapping_offset(delta);
                            *ptr = 0;
                            ptr = ptr.wrapping_offset(delta);
                            *ptr = 0;
                            ptr = ptr.wrapping_offset(delta);
                        }
                        index += 4;
                    }
                    while index < valid {
                        // SAFETY: `ptr` is a validated destination index.
                        unsafe {
                            *ptr = 0;
                        }
                        ptr = ptr.wrapping_offset(delta);
                        index += 1;
                    }
                }
            } else {
                let src = source.as_ptr();
                // Four writes per iteration keep the loop tight without the old
                // per-byte `get_mut` bounds check. `wrapping_add` is safe because
                // every written position is proven in range and the final add is
                // never dereferenced.
                while index + 4 <= valid {
                    // SAFETY: `position` is a validated destination index for each
                    // of the four positions (see `valid` above), and `index + 3 <
                    // valid <= source.len()`.
                    unsafe {
                        *dst.add(position as usize) = *src.add(index);
                        position = position.wrapping_add(step);
                        *dst.add(position as usize) = *src.add(index + 1);
                        position = position.wrapping_add(step);
                        *dst.add(position as usize) = *src.add(index + 2);
                        position = position.wrapping_add(step);
                        *dst.add(position as usize) = *src.add(index + 3);
                        position = position.wrapping_add(step);
                    }
                    index += 4;
                }
                while index < valid {
                    // SAFETY: `position` is in range and `index < valid <=
                    // source.len()`, as above.
                    unsafe {
                        *dst.add(position as usize) = *src.add(index);
                    }
                    position = position.wrapping_add(step);
                    index += 1;
                }
            }
        }
        return NONE;
    }
    if let Some(result) = instance_slice_set(obj, start, stop, step, new_value) {
        return result;
    }
    if value::as_list(obj).is_none() {
        if value::dict_data(obj).is_some() || value::as_defaultdict(obj).is_some() {
            let _ = type_error(unhashable_message("slice"));
        } else {
            let _ = type_error(format!(
                "'{}' object does not support item assignment",
                value::type_name(obj)
            ));
        }
        return NONE;
    }
    // CPython validates the slice arguments (integers or `None`, `step != 0`)
    // before it materialises the right-hand side, but clamps the bounds only
    // afterwards: the right-hand side may run user code that mutates the
    // list. The index computations below therefore use the length observed
    // after the materialisation.
    if let Err(err) = validate_slice_args(start, stop, step) {
        let _ = slice_error(err);
        return NONE;
    }
    let Some(values) = slice_assignment_values(new_value) else {
        return NONE;
    };
    let Some(len) = value::as_list(obj).map(|items| items.len()) else {
        return NONE;
    };
    let Ok((start, stop, step)) = slice_indices(start, stop, step, len) else {
        return NONE;
    };

    let Some(mut items) = value::list_items_mut(obj) else {
        return NONE;
    };
    if step == 1 {
        // Python raises `stop` to `start`, so a "backwards" range such as
        // `xs[2:1] = [...]` inserts at index 2. Clamp again in case another
        // thread changed the list between the length read and the lock.
        let stop = stop.max(start);
        let length = items.len();
        let low = (start as usize).min(length);
        let high = (stop as usize).min(length).max(low);
        items.splice(low..high, values.iter().copied());
        for &value in &values {
            crate::heap::write_barrier_edge(obj, value);
        }
        return NONE;
    }
    let positions = slice_positions(start, stop, step);
    if positions.len() != values.len() {
        // Drop the graph lock before allocating the exception object.
        drop(items);
        let _ = exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "attempt to assign sequence of size {} to extended slice of size {}",
                values.len(),
                positions.len()
            ),
        );
        return NONE;
    }
    for (position, &value) in positions.into_iter().zip(values.iter()) {
        // Defensive: another thread may have shrunk the list despite the
        // documented user-lock requirement. Positions ascend (or descend)
        // monotonically, so stopping at the first out-of-range one is safe.
        if position >= items.len() {
            break;
        }
        items[position] = value;
        crate::heap::write_barrier_edge(obj, value);
    }
    NONE
}

/// `del object[start:stop:step]` for lists.
///
/// `start`, `stop` and `step` are tagged values; [`NONE`] means the argument
/// was omitted. Bounds follow Python's `slice.indices` exactly, so
/// `del xs[:]` clears the list and negative steps delete the visited
/// positions. Strings, bytes and tuples are immutable (`TypeError`); a dict
/// reports the unhashable `slice` key like a slice read. Every remaining
/// element keeps its object; dropped edges are reclaimed by the next
/// collection. Returns `None`; errors are reported through the pending
/// exception.
pub(crate) fn delete_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    // Deleting a bytearray slice shrinks the sequence; a view has fixed slots.
    if value::as_bytearray(obj).is_some() {
        if value::buffer_has_exports(obj) {
            return exc::raise_with_message(
                exc::BUFFER_ERROR,
                "Existing exports of data: object cannot be re-sized",
            );
        }
        if let Err(err) = validate_slice_args(start, stop, step) {
            let _ = slice_error(err);
            return NONE;
        }
        let Some(len) = value::as_bytearray(obj).map(|bytes| bytes.len()) else {
            return NONE;
        };
        let Ok((start, stop, step)) = slice_indices(start, stop, step, len) else {
            return NONE;
        };
        let Some(bytes) = value::bytearray_bytes_mut(obj) else {
            return NONE;
        };
        if step == 1 {
            let stop = stop.max(start);
            let low = (start as usize).min(bytes.len());
            let high = (stop as usize).min(bytes.len()).max(low);
            bytes.drain(low..high);
            return NONE;
        }
        let mut positions = slice_positions(start, stop, step);
        // Descending removal keeps the earlier positions valid.
        positions.sort_unstable_by(|a, b| b.cmp(a));
        for position in positions {
            if position < bytes.len() {
                bytes.remove(position);
            }
        }
        return NONE;
    }
    if let Some(view) = value::as_memoryview(obj) {
        if view.released {
            let _ = exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        } else {
            let _ = type_error("'memoryview' object does not support item deletion".to_string());
        }
        return NONE;
    }
    // `del obj[slice]` is `obj.__delitem__(slice)` for a user class, exactly
    // like the integer form in [`delete_subscript`] and the read/write slice
    // protocols in [`instance_slice_get`]/[`instance_slice_set`].
    if let Some(result) = instance_slice_delete(obj, start, stop, step) {
        return result;
    }
    if value::as_list(obj).is_none() {
        if value::dict_data(obj).is_some() || value::as_defaultdict(obj).is_some() {
            let _ = type_error(unhashable_message("slice"));
        } else {
            let _ = type_error(format!(
                "'{}' object does not support item deletion",
                item_type_name(obj)
            ));
        }
        return NONE;
    }
    if let Err(err) = validate_slice_args(start, stop, step) {
        let _ = slice_error(err);
        return NONE;
    }
    // Clamp against the length observed after any user code ran.
    let Some(len) = value::as_list(obj).map(|items| items.len()) else {
        return NONE;
    };
    let Ok((start, stop, step)) = slice_indices(start, stop, step, len) else {
        return NONE;
    };
    let Some(mut items) = value::list_items_mut(obj) else {
        return NONE;
    };
    if step == 1 {
        // In-range indices are monotonic; clamp again in case another thread
        // changed the list between the length read and the lock.
        let length = items.len();
        let low = (start.max(0) as usize).min(length);
        let high = (stop.max(0) as usize).min(length).max(low);
        items.drain(low..high);
        return NONE;
    }
    let positions = slice_positions(start, stop, step);
    let length = items.len();
    let mut dropped = vec![false; length];
    for position in positions {
        if position < length {
            dropped[position] = true;
        }
    }
    let mut position = 0usize;
    items.retain(|_| {
        let keep = !dropped[position];
        position += 1;
        keep
    });
    NONE
}

/// Validates the raw slice arguments like CPython's `PySlice_Unpack`: every
/// bound is an integer or `None`, and `step != 0`.
fn validate_slice_args(start: i64, stop: i64, step: i64) -> Result<(), SliceError> {
    // Immediate integers and `None` cannot invoke `__index__` or raise while
    // converting, so the fast path only has to reject a zero step.
    if let (Some(_), Some(_), Some(step)) = (
        immediate_slice_arg(start),
        immediate_slice_arg(stop),
        immediate_slice_arg(step),
    ) {
        return if step == Some(0) {
            Err(SliceError::Step)
        } else {
            Ok(())
        };
    }
    let _ = slice_bound(start).map_err(|()| SliceError::Type)?;
    let _ = slice_bound(stop).map_err(|()| SliceError::Type)?;
    match slice_bound(step).map_err(|()| SliceError::Type)? {
        None => Ok(()),
        Some(0) => Err(SliceError::Step),
        Some(_) => Ok(()),
    }
}

/// Whether a bytearray slice right-hand side is a numeric value or string.
///
/// CPython's `bytearray_ass_subscript` rejects those before it converts the
/// value through the bytearray constructor (`PyNumber_Check`/`PyUnicode_Check`).
fn bytearray_rhs_is_numeric_or_str(v: i64) -> bool {
    if value::as_str(v).is_some()
        || value::as_integer(v).is_some()
        || value::as_bigint(v).is_some()
        || value::as_float(v).is_some()
        || value::as_complex(v).is_some()
    {
        return true;
    }
    if value::scalar_payload(v)
        .is_some_and(|payload| payload != v && value::as_complex(payload).is_some())
    {
        return true;
    }
    value::as_instance(v).is_some_and(|state| {
        let class = state.class;
        value::class_lookup(class, "__index__").is_some()
            || value::class_lookup(class, "__int__").is_some()
            || value::class_lookup(class, "__float__").is_some()
    })
}

/// Type name used in bytearray conversion/element diagnostics
/// (`Py_TYPE(obj)->tp_name`: a class object reports its metaclass, `type`).
fn bytearray_rhs_type_name(v: i64) -> String {
    if value::as_class(v).is_some() || value::builtin_type_class(v).is_some() {
        "type".to_string()
    } else {
        value::type_name_of(v)
    }
}

/// Converts the right-hand side of a bytearray slice assignment to the bytes
/// written into the target, raising CPython's errors and preserving their
/// precedence (`slice_indices`/kind errors before the RHS conversion, element
/// errors after it).
fn bytearray_slice_rhs_bytes(new_value: i64, target: i64) -> Option<Cow<'static, [u8]>> {
    // `PyByteArray_Check` (exact or subclass) takes the direct-copy branch;
    // the value may alias the target, so snapshot it before mutating.
    if value::as_bytearray(new_value).is_some() {
        return Some(Cow::Owned(value::as_bytes(new_value)?.to_vec()));
    }
    if bytearray_rhs_is_numeric_or_str(new_value) {
        let _ = exc::raise_with_message(
            TYPE_ERROR,
            "can assign only bytes, buffers, or iterables of ints in range(0, 256)",
        );
        return None;
    }
    if let Some(bytes) = value::as_bytes(new_value) {
        // An exact immutable `bytes` object cannot share storage with a
        // bytearray target; borrow it instead of copying. A bytes subclass
        // may carry extra behavior and is snapshotted.
        if value::as_instance(new_value).is_none() && new_value != target {
            return Some(Cow::Borrowed(bytes));
        }
        return Some(Cow::Owned(bytes.to_vec()));
    }
    match crate::core::methods::bytes_like_bytes(new_value) {
        Ok(Some(bytes)) => return Some(Cow::Owned(bytes)),
        Err(_) => return None,
        Ok(None) => {}
    }
    let iterator = crate::iter::iter_of(new_value);
    if exc::pending() {
        // CPython's bytearray constructor replaces a `GetIter` TypeError with
        // its conversion message; other failures (including runtime errors
        // from user code) propagate.
        if exc::pending_tag() == i64::from(TYPE_ERROR) {
            exc::clear();
            let _ = type_error(format!(
                "cannot convert '{}' object to bytearray",
                bytearray_rhs_type_name(new_value)
            ));
        }
        return None;
    }
    let mut bytes = Vec::new();
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return None;
        }
        if status == 0 {
            break;
        }
        let n = if let Some(n) = value::as_integer(item) {
            n
        } else if value::as_bigint(item).is_some() {
            let _ = exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)");
            return None;
        } else {
            match crate::core::container::index_or_none(item) {
                Some(n) => n,
                None => {
                    if exc::pending() {
                        if exc::pending_tag() == i64::from(exc::OVERFLOW_ERROR)
                            && value::to_string(exc::pending_value())
                                == "Python int too large to convert to C ssize_t"
                        {
                            exc::clear();
                            let _ = exc::raise_with_message(
                                VALUE_ERROR,
                                "byte must be in range(0, 256)",
                            );
                        }
                        return None;
                    }
                    let _ = type_error(format!(
                        "'{}' object cannot be interpreted as an integer",
                        bytearray_rhs_type_name(item)
                    ));
                    return None;
                }
            }
        };
        let Ok(byte) = u8::try_from(n) else {
            let _ = exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)");
            return None;
        };
        bytes.push(byte);
    }
    Some(Cow::Owned(bytes))
}

/// Materialises the right-hand side of a list slice assignment into a
/// snapshot, so assigning a list to one of its own slices works. Lists and
/// tuples are copied directly; every other iterable (strings, bytes, dicts,
/// sets, ranges, iterators and generators) is consumed through the runtime
/// iterator. A non-iterable raises CPython's `TypeError` ("must assign
/// iterable to extended slice", also for a step of 1); `None` is returned with
/// a pending exception in that case.
fn slice_assignment_values(new_value: i64) -> Option<Vec<i64>> {
    if let Some(items) = value::as_list(new_value) {
        return Some(items.to_vec());
    }
    if let Some(items) = value::as_tuple(new_value) {
        return Some(items.to_vec());
    }
    let iterator = crate::iter::iter_of(new_value);
    if exc::pending() {
        // `iter()` reports its generic not-iterable error; slice assignment
        // keeps CPython's wording.
        exc::clear();
        let _ = type_error("must assign iterable to extended slice".to_string());
        return None;
    }
    // The fresh list keeps every element reachable while the iterator runs
    // user code (a generator may allocate or collect).
    let collected = value::list_new(Vec::new());
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return None;
        }
        if status == 0 {
            break;
        }
        if let Some(mut items) = value::list_items_mut(collected) {
            items.push(item);
            crate::heap::write_barrier_edge(collected, item);
        }
    }
    Some(
        value::as_list(collected)
            .map(|items| items.to_vec())
            .unwrap_or_default(),
    )
}

/// `memoryview[start:stop:step] = value`.
fn memoryview_slice_set(
    view: &value::MemoryViewState,
    start: i64,
    stop: i64,
    step: i64,
    new_value: i64,
) -> i64 {
    if view.released {
        let _ = exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        return NONE;
    }
    if let Err(err) = validate_slice_args(start, stop, step) {
        let _ = slice_error(err);
        return NONE;
    }
    let len = view.len();
    let Ok((start, stop, step)) = slice_indices(start, stop, step, len) else {
        return NONE;
    };
    let positions: Vec<usize> = if step == 1 {
        let stop = stop.max(start);
        (start as usize..(stop as usize).min(len)).collect()
    } else {
        slice_positions(start, stop, step)
    };
    let Some(values) = slice_assignment_values(new_value) else {
        return NONE;
    };
    if positions.len() != values.len() {
        let _ = exc::raise_with_message(
            VALUE_ERROR,
            "memoryview assignment: lvalue and rvalue have different structures",
        );
        return NONE;
    }
    for (&position, &item) in positions.iter().zip(values.iter()) {
        let result = if view.itemsize == 1 {
            let Some(byte) = byte_value(item) else {
                let _ = if value::as_integer(item).is_some() {
                    exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)")
                } else {
                    type_error(format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(item)
                    ))
                };
                return NONE;
            };
            value::memoryview_set_byte(view, position, byte)
        } else {
            value::memoryview_set(view, position, item)
        };
        if let Err(message) = result {
            let _ = if message == "memoryview: value out of range" {
                exc::raise_with_message(VALUE_ERROR, message)
            } else {
                memoryview_error(message)
            };
            return NONE;
        }
    }
    NONE
}

fn slice_error(err: SliceError) -> i64 {
    // A `__index__` method may have raised its own exception; that wins over
    // the generic slice diagnostic.
    if exc::pending() {
        return NONE;
    }
    match err {
        SliceError::Type => exc::raise_with_message(
            TYPE_ERROR,
            "slice indices must be integers or None or have an __index__ method",
        ),
        SliceError::Step => exc::raise_with_message(VALUE_ERROR, "slice step cannot be zero"),
    }
}

/// Decodes one slice argument: `Ok(None)` for omitted (`None`), `Ok(Some(n))`
/// for an integer (booleans included), `Err(())` for anything else.
///
/// The exact value is not needed: CPython's `PySlice_Unpack` converts through
/// `PyNumber_AsSsize_t(v, NULL)`, which clips a bound beyond `Py_ssize_t`
/// instead of raising, and a real sequence length is far below `i128`. A
/// `BigInt` (including an `int` subclass payload) therefore saturates here;
/// the range path keeps the exact value instead.
fn slice_bound(v: i64) -> Result<Option<i128>, ()> {
    if v == NONE {
        return Ok(None);
    }
    if let Some(n) = value::as_integer(v) {
        return Ok(Some(i128::from(n)));
    }
    if let Some(n) = value::as_bigint(v) {
        return Ok(Some(value::bigint_to_i128_saturating(n)));
    }
    match index_bigint(v) {
        Ok(Some(n)) => Ok(Some(value::bigint_to_i128_saturating(&n))),
        Ok(None) | Err(()) => Err(()),
    }
}

/// Decodes a slice argument without calling user code when it is `None` or an
/// immediate tagged integer. `None` outside means the generic `__index__` /
/// arbitrary-precision path must run.
#[inline]
fn immediate_slice_arg(v: i64) -> Option<Option<i64>> {
    if v == NONE {
        Some(None)
    } else if value::is_int(v) {
        Some(Some(v >> 3))
    } else {
        None
    }
}

/// `slice.indices(len)` for already-decoded immediate integers (or `None`).
/// Clamping matches `slice_indices` exactly: `len` fits `i64` for every real
/// sequence and the negative branch uses saturating addition like the i128
/// version.
#[inline]
fn immediate_slice_indices(
    start: Option<i64>,
    stop: Option<i64>,
    step: Option<i64>,
    len: i64,
) -> Result<(i64, i64, i64), SliceError> {
    let step = match step {
        None => 1,
        Some(0) => return Err(SliceError::Step),
        Some(step) => step,
    };
    let (lower, upper) = if step > 0 { (0, len) } else { (-1, len - 1) };
    let clamp = |value: i64| {
        if value < 0 {
            value.saturating_add(len).max(lower)
        } else {
            value.min(upper)
        }
    };
    let start = match start {
        None => {
            if step < 0 {
                upper
            } else {
                lower
            }
        }
        Some(value) => clamp(value),
    };
    let stop = match stop {
        None => {
            if step < 0 {
                lower
            } else {
                upper
            }
        }
        Some(value) => clamp(value),
    };
    Ok((start, stop, step))
}

/// Fast slice-bound resolution with a fallback to the generic conversion when
/// any bound is a bool, BigInt, int subclass, `__index__` object, or invalid
/// value.
#[inline]
fn slice_indices_for_len(
    start: i64,
    stop: i64,
    step: i64,
    len: usize,
) -> Result<(i64, i64, i64), SliceError> {
    if len <= i64::MAX as usize {
        if let (Some(start), Some(stop), Some(step)) = (
            immediate_slice_arg(start),
            immediate_slice_arg(stop),
            immediate_slice_arg(step),
        ) {
            return immediate_slice_indices(start, stop, step, len as i64);
        }
    }
    slice_indices(start, stop, step, len)
}

/// Copies the selected elements of a list/tuple payload into a fresh vector
/// with exact capacity. The caller owns the source object and keeps it rooted;
/// this function performs no runtime allocation until the final constructor
/// roots the produced elements (via `value::list_new`/`value::tuple_new`), so
/// no element can be collected while the copy is assembled.
fn slice_sequence_values(
    items: &[i64],
    start: i64,
    stop: i64,
    step: i64,
) -> Result<Vec<i64>, SliceError> {
    let (start, stop, step) = slice_indices_for_len(start, stop, step, items.len())?;
    if step == 1 {
        let low = (start.max(0) as usize).min(items.len());
        let high = (stop.max(0) as usize).min(items.len()).max(low);
        if low >= high {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(high - low);
        out.extend_from_slice(&items[low..high]);
        return Ok(out);
    }
    let count = slice_position_count(start, stop, step);
    let mut out = Vec::with_capacity(count);
    let mut position = start;
    if step > 0 {
        while position < stop {
            if position < 0 {
                break;
            }
            let index = position as usize;
            if index >= items.len() {
                break;
            }
            out.push(items[index]);
            position = match position.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    } else {
        while position > stop {
            if position < 0 {
                break;
            }
            let index = position as usize;
            if index >= items.len() {
                break;
            }
            out.push(items[index]);
            position = match position.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    }
    Ok(out)
}

/// `slice.indices(len)` (CPython `PySlice_GetIndicesEx`) as `(start, stop,
/// step)`.
fn slice_indices(
    start: i64,
    stop: i64,
    step: i64,
    len: usize,
) -> Result<(i64, i64, i64), SliceError> {
    let len = len as i128;
    // A real sequence is far shorter than `i128`, and CPython clips a bound
    // beyond `Py_ssize_t` instead of raising, so the saturated `i128` view
    // preserves the clamped result exactly (`[1, 2, 3][0:2**100]`).
    let step = match slice_bound(step).map_err(|()| SliceError::Type)? {
        None => 1,
        Some(0) => return Err(SliceError::Step),
        Some(step) => step,
    };
    let (lower, upper) = if step > 0 { (0, len) } else { (-1, len - 1) };

    let clamp = |value: i128| {
        if value < 0 {
            value.saturating_add(len).max(lower)
        } else {
            value.min(upper)
        }
    };

    let start = match slice_bound(start).map_err(|()| SliceError::Type)? {
        None => {
            if step < 0 {
                upper
            } else {
                lower
            }
        }
        Some(value) => clamp(value),
    };
    let stop = match slice_bound(stop).map_err(|()| SliceError::Type)? {
        None => {
            if step < 0 {
                lower
            } else {
                upper
            }
        }
        Some(value) => clamp(value),
    };
    // The clamped bounds lie in `-1..=len` and the step is saturated like
    // `PyNumber_AsSsize_t`, so every field fits the `i64` slicing arithmetic.
    let narrow = |n: i128| i64::try_from(n).unwrap_or(if n < 0 { i64::MIN } else { i64::MAX });
    Ok((narrow(start), narrow(stop), narrow(step)))
}

/// Indices visited by `for i in range(start, stop, step)` with Python's
/// exclusive stop. `start` and `stop` are already clamped into
/// `-1..=len`, so every yielded index is a valid element position.
/// Number of positions `slice_positions(start, stop, step)` would produce,
/// without building them.
fn slice_position_count(start: i64, stop: i64, step: i64) -> usize {
    if step > 0 {
        if start >= stop || start < 0 {
            return 0;
        }
        ((stop - start - 1) / step + 1) as usize
    } else if step < 0 {
        if start <= stop {
            return 0;
        }
        let step = -(step as i128);
        let span = (start as i128) - (stop as i128);
        ((span - 1) / step + 1) as usize
    } else {
        0
    }
}

fn slice_positions(start: i64, stop: i64, step: i64) -> Vec<usize> {
    let mut positions = Vec::with_capacity(slice_position_count(start, stop, step));
    let mut index = start;
    if step > 0 {
        while index < stop {
            if index < 0 {
                break;
            }
            positions.push(index as usize);
            index = match index.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    } else {
        while index > stop {
            if index < 0 {
                break;
            }
            positions.push(index as usize);
            index = match index.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    }
    positions
}

/// `range[start:stop:step]` as a new range.
///
/// Every element of the source range is `range_start + i * range_step`, so the
/// selected positions are re-based onto that arithmetic progression: the new
/// step is `range_step * step` and the new bounds are the source origin plus
/// the selected offsets. This is CPython's `compute_slice`, which makes
/// `range(10)[::-1]` equal `range(9, -1, -1)` and keeps an empty selection's
/// computed bounds (`range(0)[::-1]` -> `range(-1, -1, -1)`).
///
/// The source length and the slice bounds are arbitrary-precision integers, so
/// `range(2**100)[2**99:]` and `range(10)[:2**100]` re-base exactly; the result
/// is a range again, using the `i64` payload whenever the new bounds fit.
fn range_slice(
    bounds: &value::RangeBounds,
    slice_start: i64,
    slice_stop: i64,
    slice_step: i64,
) -> i64 {
    let step = match range_slice_bound(slice_step) {
        Ok(None) => BigInt::from(1),
        Ok(Some(step)) if step.sign() != Sign::NoSign => step,
        Ok(Some(_)) => return slice_error(SliceError::Step),
        Err(()) => return slice_error(SliceError::Type),
    };
    let start_arg = match range_slice_bound(slice_start) {
        Ok(bound) => bound,
        Err(()) => return slice_error(SliceError::Type),
    };
    let stop_arg = match range_slice_bound(slice_stop) {
        Ok(bound) => bound,
        Err(()) => return slice_error(SliceError::Type),
    };
    let length = bounds.length();
    let (start, stop, _) =
        slice_long_indices(&length, start_arg.as_ref(), stop_arg.as_ref(), &step);
    // CPython re-bases through the source origin, so even a full slice gets
    // the computed stop (`range(0, 10, 3)[:]` is `range(0, 12, 3)`); the
    // arbitrary-precision arithmetic keeps that exact.
    let source_step = bounds.step();
    let new_start = bounds.start() + &start * &source_step;
    let new_stop = bounds.start() + &stop * &source_step;
    let new_step = source_step * &step;
    value::range_new_bounds(value::RangeBounds::new(new_start, new_stop, new_step))
}

/// One range slice bound: `Ok(None)` for omitted/`None`, otherwise its exact
/// value. `Err(())` means it is not an index or `__index__` raised (a pending
/// exception is preserved by [`slice_error`]).
fn range_slice_bound(v: i64) -> Result<Option<BigInt>, ()> {
    if v == NONE {
        return Ok(None);
    }
    match index_bigint(v) {
        Ok(Some(n)) => Ok(Some(n)),
        Ok(None) | Err(()) => Err(()),
    }
}

/// `_PySlice_GetLongIndices`: the clamped `(start, stop, step)` of a slice
/// applied to a sequence of `length`, with exact arbitrary-precision
/// arithmetic.
///
/// `step` must be non-zero (the caller validates it). A `None` bound means the
/// omitted side: for a negative step the start defaults to `length - 1` and
/// the stop to `-1`; for a positive step to `0` and `length`. Any other bound
/// is clamped into those limits after a negative value is offset by `length`.
pub(crate) fn slice_long_indices(
    length: &BigInt,
    start: Option<&BigInt>,
    stop: Option<&BigInt>,
    step: &BigInt,
) -> (BigInt, BigInt, BigInt) {
    let negative = step.sign() == Sign::Minus;
    let lower = if negative {
        BigInt::from(-1)
    } else {
        BigInt::from(0)
    };
    let upper = if negative {
        length - BigInt::from(1)
    } else {
        length.clone()
    };
    let clamp = |bound: Option<&BigInt>, default: &BigInt| match bound {
        None => default.clone(),
        // `value` is a borrow; the borrowed-add keeps the arbitrary-precision
        // arithmetic without moving out of the shared reference.
        Some(value) if value.sign() == Sign::Minus => (value + length).max(lower.clone()),
        Some(value) => value.clone().min(upper.clone()),
    };
    let start = clamp(start, if negative { &upper } else { &lower });
    let stop = clamp(stop, if negative { &lower } else { &upper });
    (start, stop, step.clone())
}

/// CPython's `range_equals`: two ranges are equal when their exact lengths
/// agree, then (for a non-empty range) their starts, and (unless there is
/// exactly one member) their steps. `range(0, 5, 2) == range(0, 6, 2)` and
/// `range(5, 6) == range(5, 6, 2)` follow from this without materialising
/// either range; a big range and an `i64` range compare through the same key.
fn range_equals(left: &value::RangeBounds, right: &value::RangeBounds) -> bool {
    let left_len = left.length();
    let right_len = right.length();
    if left_len != right_len {
        return false;
    }
    if left_len.sign() == Sign::NoSign {
        return true;
    }
    if left.start() != right.start() {
        return false;
    }
    left_len == BigInt::from(1) || left.step() == right.step()
}

/// Python `==` for the value subset (numeric cross-type equality, string
/// contents, deep list equality, order-insensitive dict equality and the
/// `__eq__` of user-class instances).
pub(crate) fn equals(a: i64, b: i64) -> bool {
    equals_depth(a, b, 0)
}

/// Maximum nesting of user-`__eq__` dispatches in one comparison.
///
/// A Python-level `__eq__` re-enters [`equals`] with a fresh container depth,
/// so the recursion budget of [`equals_depth`] cannot bound it and the native
/// call stack would overflow; an unconverged comparison is reported as unequal
/// instead.
const MAX_EQ_DEPTH: usize = 32;

thread_local! {
    /// Nested user-`__eq__` dispatches in flight. A class that compares its
    /// operands recursively re-enters this path with a fresh `depth`, so the
    /// container limit cannot bound it and the native call stack would
    /// overflow. Treat an unconverged comparison as unequal, like
    /// [`MAX_EQ_DEPTH`].
    static INSTANCE_EQ_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `a == b` for user-class instances: `a.__eq__(b)`, then the reflected
/// `b.__eq__(a)`, exactly like a direct `==`. `None` means neither side
/// defines equality, so the caller keeps its identity fallback (which has
/// already failed at this point). A raised exception stays pending and the
/// comparison reports `false`.
fn instance_equality(a: i64, b: i64) -> Option<bool> {
    if value::as_instance(a).is_none() && value::as_instance(b).is_none() {
        return None;
    }
    if INSTANCE_EQ_DEPTH.with(|depth| depth.get()) >= MAX_EQ_DEPTH {
        // CPython runs out of C stack here and raises `RecursionError`; an
        // unconverged comparison must surface the same error instead of
        // silently reporting "unequal" (test_richcmp.test_recursion).
        if !exc::pending() {
            exc::raise_with_message(
                exc::RECURSION_ERROR,
                "maximum recursion depth exceeded in comparison",
            );
        }
        return Some(false);
    }
    INSTANCE_EQ_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let result = crate::ops::instance_comparison(crate::ops::OP_EQ, a, b);
    INSTANCE_EQ_DEPTH.with(|depth| depth.set(depth.get() - 1));
    match result {
        Some(result) if !exc::pending() => Some(value::truthy(result)),
        Some(_) => Some(false),
        None => None,
    }
}

fn equals_depth(a: i64, b: i64, depth: usize) -> bool {
    // CPython's `PyObject_RichCompareBool` starts every `==` with an identity
    // test: two references to the same object are equal even when the value is
    // not reflexive (`nan in [nan]` is True for the very same NaN object).
    // That shortcut is what container membership, dict lookup and structural
    // container equality use; the plain `==` operator has its own path in
    // `ops`.
    if a == b {
        return true;
    }
    let kind_a = heap_kind(a);
    let kind_b = heap_kind(b);
    // Both operands immediate (int/bool/None/Ellipsis): identity already
    // failed, so only the numeric cross-type pairs (int/bool) can be equal.
    if !value::is_heap(a) && !value::is_heap(b) {
        return match (value::num_of(a), value::num_of(b)) {
            (Some(x), Some(y)) => num_eq(x, y),
            _ => false,
        };
    }
    let a_reserved = kind_a == Some(value::KIND_INSTANCE) && value::instance_has_reserved_attrs(a);
    let b_reserved = kind_b == Some(value::KIND_INSTANCE) && value::instance_has_reserved_attrs(b);
    // A builtin type spelling (`bytes`) and the cached type class returned by
    // `type(b'')` denote one Python type object; container membership and
    // structural comparison use the same identity rule as `is`.
    if kind_a == Some(value::KIND_FUNCTION)
        || kind_a == Some(value::KIND_CLASS)
        || kind_b == Some(value::KIND_FUNCTION)
        || kind_b == Some(value::KIND_CLASS)
    {
        if let (Some(left), Some(right)) =
            (value::builtin_type_token(a), value::builtin_type_token(b))
        {
            return left == right;
        }
    }
    // Opaque extension handles own their equality: `tp_richcompare` when the
    // type implements one, identity otherwise.
    if kind_a == Some(value::KIND_EXT_OBJECT) || kind_b == Some(value::KIND_EXT_OBJECT) {
        return value::ext_object_equals(a, b);
    }
    // A builtin-subclass instance whose class overrides `__eq__` decides the
    // comparison itself. Its numeric payload would otherwise be unwrapped by
    // the exact-value fast path below, which bypasses the class slot: CPython
    // asks the subclass first (`C3(11) in list(range(10))` with
    // `class C3(int): __eq__ = lambda self, other: True` must be True). A
    // subclass that inherits `object.__eq__` keeps the payload comparison.
    if (kind_a == Some(value::KIND_INSTANCE) || kind_b == Some(value::KIND_INSTANCE))
        && (instance_overrides_eq(a) || instance_overrides_eq(b))
    {
        if let Some(equal) = instance_equality(a, b) {
            return equal;
        }
    }
    // Complex equality is value-based across complex, int and float values; a
    // subclass override already had its chance above. Non-numeric others are
    // unequal.
    if crate::builtins::is_complex_instance(a) || crate::builtins::is_complex_instance(b) {
        let equal = match (
            crate::builtins::complex_components(a),
            crate::builtins::complex_components(b),
        ) {
            (Some((ar, ai)), Some((br, bi))) => ar == br && ai == bi,
            _ => false,
        };
        return equal;
    }
    // Exact-integer view. A heap `BigInt` is still an integer: inside the
    // tagged range `as_integer` unwraps it into `num_of`, beyond `i64` only
    // `as_bigint` sees it. Plain values of other kinds skip the scalar-payload
    // probes entirely.
    let a_can_number = match kind_a {
        None => !value::is_heap(a),
        Some(value::KIND_FLOAT | value::KIND_BIGINT) => true,
        Some(value::KIND_INSTANCE) => a_reserved,
        _ => false,
    };
    let b_can_number = match kind_b {
        None => !value::is_heap(b),
        Some(value::KIND_FLOAT | value::KIND_BIGINT) => true,
        Some(value::KIND_INSTANCE) => b_reserved,
        _ => false,
    };
    let a_num = if a_can_number {
        if kind_a == Some(value::KIND_FLOAT) {
            value::as_float(a).map(Num::Float)
        } else {
            value::num_of(a)
        }
    } else {
        None
    };
    let b_num = if b_can_number {
        if kind_b == Some(value::KIND_FLOAT) {
            value::as_float(b).map(Num::Float)
        } else {
            value::num_of(b)
        }
    } else {
        None
    };
    let a_big = if a_can_number && kind_a != Some(value::KIND_FLOAT) {
        value::as_bigint(a)
    } else {
        None
    };
    let b_big = if b_can_number && kind_b != Some(value::KIND_FLOAT) {
        value::as_bigint(b)
    } else {
        None
    };
    match (
        a_num.is_some() || a_big.is_some(),
        b_num.is_some() || b_big.is_some(),
    ) {
        (true, true) => {
            if let (Some(x), Some(y)) = (a_num, b_num) {
                return num_eq(x, y);
            }
            // Integers too large for `num_of` or the tagged range: compare
            // exact values, and compare exactly against a float as well (no
            // lossy `f64` conversion).
            if let (Some(x), Some(y)) = (a_big, b_big) {
                return x == y;
            }
            if let Some(x) = a_big {
                return match value::as_float(b) {
                    Some(f) => value::bigint_cmp_f64(x, f) == Some(std::cmp::Ordering::Equal),
                    None => false,
                };
            }
            if let Some(y) = b_big {
                return match value::as_float(a) {
                    Some(f) => value::bigint_cmp_f64(y, f) == Some(std::cmp::Ordering::Equal),
                    None => false,
                };
            }
            // Both sides are numeric, but no exact pairing above applies
            // (an out-of-`i64` BigInt against an immediate integer).
            return false;
        }
        (true, false) | (false, true) => {
            // `complex` has no `Num` view, and a user class instance (which
            // includes `Decimal`/`Fraction`) has no numeric view at all; both
            // define equality through `__eq__`. Dispatch exactly like a
            // direct `==`: the builtin numeric side returns `NotImplemented`
            // and the reflected method decides. This must also cover a heap
            // `BigInt` (an integer beyond the tagged range), whose `__eq__`
            // pairing lives in the other operand.
            return instance_equality(a, b).unwrap_or(false);
        }
        (false, false) => {}
    }
    // Plain strings/bytes skip every scalar-instance probe; only reserved
    // instances (builtin subclasses) can carry a scalar payload.
    if (kind_a == Some(value::KIND_STR) || a_reserved)
        && (kind_b == Some(value::KIND_STR) || b_reserved)
    {
        if let (Some(s), Some(t)) = (value::as_str(a), value::as_str(b)) {
            return s == t;
        }
    }
    if (matches!(kind_a, Some(value::KIND_BYTES | value::KIND_BYTEARRAY)) || a_reserved)
        && (matches!(kind_b, Some(value::KIND_BYTES | value::KIND_BYTEARRAY)) || b_reserved)
    {
        if let (Some(s), Some(t)) = (value::as_bytes(a), value::as_bytes(b)) {
            return s == t;
        }
    }
    // Ranges compare as sequences without materialising their members
    // (CPython's `range_equals`): equal exact length, then the start of a
    // non-empty range, then the step unless the range has one member.
    if kind_a == Some(value::KIND_RANGE) && kind_b == Some(value::KIND_RANGE) {
        if let (Some(left), Some(right)) = (value::range_bounds(a), value::range_bounds(b)) {
            return range_equals(&left, &right);
        }
    }
    // `pathlib` values compare by their stored text, so paths nested in
    // tuples/lists/dicts follow the same equality rule as `==`.
    if (kind_a == Some(value::KIND_PATH) || a_reserved)
        && (kind_b == Some(value::KIND_PATH) || b_reserved)
    {
        if let (Some(s), Some(t)) = (value::as_path(a), value::as_path(b)) {
            return s.path() == t.path();
        }
    }
    // `memoryview` compares by format, shape and content; a view also compares
    // equal to the bytes it exposes. Objects of other kinds never reach the
    // memoryview/array probes.
    if kind_a == Some(value::KIND_MEMORYVIEW) || kind_b == Some(value::KIND_MEMORYVIEW) {
        if let (Some(x), Some(y)) = (value::as_memoryview(a), value::as_memoryview(b)) {
            if x.format != y.format || x.len() != y.len() {
                return false;
            }
            return match (value::memoryview_bytes(x), value::memoryview_bytes(y)) {
                (Ok(xs), Ok(ys)) => {
                    if x.format == '?' {
                        xs.iter().map(|&b| b != 0).eq(ys.iter().map(|&b| b != 0))
                    } else {
                        xs == ys
                    }
                }
                _ => false,
            };
        }
        if let Some(view) = value::as_memoryview(a) {
            if matches!(kind_b, Some(value::KIND_BYTES | value::KIND_BYTEARRAY)) || b_reserved {
                if let Some(bytes) = value::as_bytes(b) {
                    return value::memoryview_bytes(view)
                        .map(|seen| seen == bytes)
                        .unwrap_or(false);
                }
            }
            if matches!(
                kind_b,
                Some(value::KIND_INSTANCE) | Some(value::KIND_EXC_INSTANCE)
            ) && crate::modules::array_mod::is_array(b)
            {
                if let (Some((format, itemsize)), Some(snapshot)) = (
                    crate::modules::array_mod::buffer_format(b),
                    crate::modules::array_mod::buffer_snapshot(b),
                ) {
                    if view.format == format
                        && view.itemsize == itemsize
                        && view.len() == snapshot.len() / itemsize.max(1)
                    {
                        return value::memoryview_bytes(view)
                            .map(|seen| seen == snapshot)
                            .unwrap_or(false);
                    }
                    return false;
                }
            }
        }
        if let Some(view) = value::as_memoryview(b) {
            if matches!(kind_a, Some(value::KIND_BYTES | value::KIND_BYTEARRAY)) || a_reserved {
                if let Some(bytes) = value::as_bytes(a) {
                    return value::memoryview_bytes(view)
                        .map(|seen| seen == bytes)
                        .unwrap_or(false);
                }
            }
            if matches!(
                kind_a,
                Some(value::KIND_INSTANCE) | Some(value::KIND_EXC_INSTANCE)
            ) && crate::modules::array_mod::is_array(a)
            {
                if let (Some((format, itemsize)), Some(snapshot)) = (
                    crate::modules::array_mod::buffer_format(a),
                    crate::modules::array_mod::buffer_snapshot(a),
                ) {
                    if view.format == format
                        && view.itemsize == itemsize
                        && view.len() == snapshot.len() / itemsize.max(1)
                    {
                        return value::memoryview_bytes(view)
                            .map(|seen| seen == snapshot)
                            .unwrap_or(false);
                    }
                    return false;
                }
            }
        }
    }
    // `dict_keys`/`dict_items` compare as sets, including against each other
    // when their elements agree; `dict_values` has no content equality (only
    // the identity shortcut below).
    if kind_a == Some(value::KIND_DICT_VIEW) || kind_b == Some(value::KIND_DICT_VIEW) {
        if let (Some(x), Some(y)) = (value::as_dict_view(a), value::as_dict_view(b)) {
            if x.kind == value::DictViewKind::Values || y.kind == value::DictViewKind::Values {
                return false;
            }
            let (Some(xs), Some(ys)) = (dict_view_elements(x), dict_view_elements(y)) else {
                return false;
            };
            return set_like_equal(&xs, &ys);
        }
        if let Some(view) = value::as_dict_view(a) {
            if kind_b == Some(value::KIND_SET) || b_reserved {
                if let Some(data) = value::set_data(b) {
                    return match dict_view_elements(view) {
                        Some(elements) => {
                            if data.has_tombstones() {
                                let items: Vec<i64> = data.live_items().collect();
                                set_like_equal(&elements, &items)
                            } else {
                                set_like_equal(&elements, data.items())
                            }
                        }
                        None => false,
                    };
                }
            }
        }
        if let Some(view) = value::as_dict_view(b) {
            if kind_a == Some(value::KIND_SET) || a_reserved {
                if let Some(data) = value::set_data(a) {
                    return match dict_view_elements(view) {
                        Some(elements) => {
                            if data.has_tombstones() {
                                let items: Vec<i64> = data.live_items().collect();
                                set_like_equal(&items, &elements)
                            } else {
                                set_like_equal(data.items(), &elements)
                            }
                        }
                        None => false,
                    };
                }
            }
        }
    }
    if depth >= crate::modules::recursion_limit().min(128) {
        // CPython follows nested containers to its recursion limit and raises
        // `RecursionError` there; the native loop is charged the same budget so
        // a deeply nested (or cyclic, non-converging) comparison reports the
        // error instead of overflowing the native stack.
        if !exc::pending() {
            exc::raise_with_message(
                exc::RECURSION_ERROR,
                "maximum recursion depth exceeded in comparison",
            );
        }
        return false;
    }
    if (kind_a == Some(value::KIND_LIST) || a_reserved)
        && (kind_b == Some(value::KIND_LIST) || b_reserved)
        && value::as_list(a).is_some()
        && value::as_list(b).is_some()
    {
        // CPython checks unequal lengths up front for `==`/`!=`, so two
        // recursive lists with different sizes compare unequal without
        // descending into their cycles (`test_richcmp.test_recursion`).
        let left_len = value::as_list(a).map_or(0, <[i64]>::len);
        let right_len = value::as_list(b).map_or(0, <[i64]>::len);
        if left_len != right_len {
            return false;
        }
        // CPython's `list_richcompare` re-reads both live sizes each step; an
        // element `__eq__` may clear either operand, and the comparison then
        // succeeds if the loop ran past both (now shorter) lists
        // (`test_list.test_equal_operator_modifying_operand`).
        let mut index = 0usize;
        loop {
            let left_len = value::as_list(a).map_or(0, <[i64]>::len);
            let right_len = value::as_list(b).map_or(0, <[i64]>::len);
            if index >= left_len || index >= right_len {
                break;
            }
            let left = value::as_list(a)
                .and_then(|items| items.get(index))
                .copied();
            let right = value::as_list(b)
                .and_then(|items| items.get(index))
                .copied();
            let (Some(left), Some(right)) = (left, right) else {
                break;
            };
            // CPython's `list_richcompare_impl` skips identical items without
            // consulting `__eq__`.
            if left != right && !equals_depth(left, right, depth + 1) {
                if exc::pending() {
                    return false;
                }
                break;
            }
            index += 1;
        }
        let left_len = value::as_list(a).map_or(0, <[i64]>::len);
        let right_len = value::as_list(b).map_or(0, <[i64]>::len);
        if index >= left_len || index >= right_len {
            return left_len == right_len;
        }
        return false;
    }
    if (kind_a == Some(value::KIND_TUPLE) || a_reserved)
        && (kind_b == Some(value::KIND_TUPLE) || b_reserved)
    {
        if let (Some(xs), Some(ys)) = (value::as_tuple(a), value::as_tuple(b)) {
            return xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| equals_depth(*x, *y, depth + 1));
        }
    }
    if (kind_a == Some(value::KIND_SET) || a_reserved)
        && (kind_b == Some(value::KIND_SET) || b_reserved)
    {
        if let (Some(xs), Some(ys)) = (value::set_data(a), value::set_data(b)) {
            // Sets compare equal when they have the same size and every element
            // is present, regardless of insertion order.
            return xs.len() == ys.len()
                && xs
                    .live_items()
                    .all(|x| ys.live_items().any(|y| equals_depth(x, y, depth + 1)));
        }
    }
    // Plain dicts carry a hash index: compare through it so equality of two
    // large dicts is O(n), not one linear scan per key.
    if (kind_a == Some(value::KIND_DICT) || a_reserved)
        && (kind_b == Some(value::KIND_DICT) || b_reserved)
    {
        if let (Some(xs), Some(ys)) = (value::dict_data(a), value::dict_data(b)) {
            return xs.len() == ys.len()
                && xs.live_entries().all(|(key, val)| {
                    ys.find(key)
                        .map(|pos| equals_depth(val, ys.entries()[pos].1, depth + 1))
                        .unwrap_or(false)
                });
        }
    }
    // A mapping-like value (`defaultdict`, an OrderedDict, a native dict
    // subclass such as `http.cookies.Morsel`) compares by content like a dict,
    // including against a plain dict.
    let a_mapping = matches!(
        kind_a,
        Some(value::KIND_DICT) | Some(value::KIND_DEFAULTDICT)
    ) || a_reserved;
    let b_mapping = matches!(
        kind_b,
        Some(value::KIND_DICT) | Some(value::KIND_DEFAULTDICT)
    ) || b_reserved;
    if a_mapping && b_mapping {
        let left_pairs = value::mapping_pairs(a);
        let right_pairs = value::mapping_pairs(b);
        if let (Some(xs), Some(ys)) = (left_pairs, right_pairs) {
            return xs.len() == ys.len()
                && xs.iter().all(|(key, val)| {
                    dict_find(ys, *key)
                        .map(|pos| equals_depth(*val, ys[pos].1, depth + 1))
                        .unwrap_or(false)
                });
        }
    }
    // A user class owns its instances' equality (`pydantic` generates `==` on
    // the model class). Two distinct instances cannot be compared by content
    // here, so dispatch the same `__eq__` a direct `==` would; without one,
    // Python's identity fallback has already failed above.
    if kind_a == Some(value::KIND_INSTANCE) || kind_b == Some(value::KIND_INSTANCE) {
        if let Some(equal) = instance_equality(a, b) {
            return equal;
        }
    }
    // Bound methods have structural equality (receiver identity plus the
    // underlying callable), so dict/set membership agrees with `==` and with
    // the bound-method hash in [`key_hash`].
    if kind_a == Some(value::KIND_FUNCTION) && kind_b == Some(value::KIND_FUNCTION) {
        if let Some(equal) = crate::ops::bound_method_parts_equal(a, b) {
            return equal;
        }
    }
    false
}

/// Whether an instance's class supplies its own `__eq__` instead of the
/// generic `object.__eq__`.
///
/// Used by [`equals_depth`] to keep the exact numeric fast path from bypassing
/// an overridden slot on a builtin subclass instance.
fn instance_overrides_eq(v: i64) -> bool {
    let Some(instance) = value::as_instance(v) else {
        return false;
    };
    value::class_lookup_owner(instance.class, "__eq__")
        .is_some_and(|owner| owner != value::object_class())
}

fn num_eq(a: Num, b: Num) -> bool {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x == y,
        (Num::Float(x), Num::Float(y)) => x == y,
        (Num::Int(x), Num::Float(y)) => int_float_eq(x, y),
        (Num::Float(x), Num::Int(y)) => int_float_eq(y, x),
    }
}

/// Exact `int == float`; NaN and infinities never equal an integer.
fn int_float_eq(i: i64, f: f64) -> bool {
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if !(-TWO_POW_63..TWO_POW_63).contains(&f) || f.fract() != 0.0 {
        return false;
    }
    // `f` is integral and inside the i64 range, so the cast is exact.
    f as i64 == i
}

#[cfg(test)]
mod tests {
    #[test]
    fn slice_position_count_matches_the_materialised_positions() {
        for len in 0..12i64 {
            for step in [-5i64, -3, -2, -1, 1, 2, 3, 7] {
                for start in -1..=len {
                    for stop in -1..=len + 1 {
                        assert_eq!(
                            slice_position_count(start, stop, step),
                            slice_positions(start, stop, step).len(),
                            "start={start} stop={stop} step={step}"
                        );
                    }
                }
            }
        }
    }

    use super::*;
    use crate::exc::KEY_ERROR;
    use crate::value::{encode_int, TRUE};

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    #[test]
    fn str_entry_at_checks_the_key_again() {
        crate::exc::init();
        let dict = value::dict_new(vec![(string("a"), int(1)), (string("b"), int(2))]);
        let position = value::dict_data(dict)
            .and_then(|data| data.find_str("b"))
            .expect("present key");
        let entry =
            |name| value::dict_data(dict).and_then(|data| data.str_entry_at(position, name));
        assert_eq!(entry("b"), Some(int(2)));
        assert_eq!(entry("a"), None);
        dict_set(dict, string("b"), int(5));
        assert_eq!(entry("b"), Some(int(5)));
    }

    /// Equal elements of different types: CPython's intersection keeps those
    /// of the smaller operand and, on a tie, of the right one.
    #[test]
    fn set_intersection_keeps_the_element_cpython_keeps() {
        crate::exc::init();
        let float = value::float_new(3.0);
        for extra in [string("x"), tuple(&[int(1)])] {
            let left = value::set_new(vec![float, extra]);
            let right = value::set_new(vec![int(3), string("y")]);
            let both = set_operation(SetOp::And, left, right).expect("two sets");
            assert_eq!(value::as_set(both), Some(&[int(3)][..]));
            let larger = value::set_new(vec![int(3), string("y"), string("z")]);
            let both = set_operation(SetOp::And, left, larger).expect("two sets");
            assert_eq!(value::as_set(both), Some(&[float][..]));
        }
    }

    fn list(items: &[i64]) -> i64 {
        value::list_new(items.to_vec())
    }

    fn tuple(items: &[i64]) -> i64 {
        value::tuple_new(items.to_vec())
    }

    #[test]
    fn list_literal_and_length() {
        exc::init();
        let items = [int(1), string("a")];
        let v = list_new(items.len(), items.as_ptr());
        assert_eq!(value::as_list(v), Some(&items[..]));
        assert_eq!(value::as_integer(crate::builtins::len(v)), Some(2));
        assert!(value::truthy(v));
        assert!(!value::truthy(list_new(0, std::ptr::null())));
        assert!(!exc::pending());
    }

    #[test]
    fn dict_literal_dedupes_keeping_first_position() {
        exc::init();
        let keys = [string("a"), int(2), string("a")];
        let values = [int(1), int(3), int(4)];
        let v = dict_new(keys.len(), keys.as_ptr(), values.as_ptr());
        let pairs = value::as_dict(v).expect("dict");
        assert_eq!(pairs.len(), 2);
        assert!(equals(pairs[0].0, string("a")));
        assert_eq!(pairs[0].1, int(4));
        assert_eq!(pairs[1], (int(2), int(3)));
        assert_eq!(value::as_integer(crate::builtins::len(v)), Some(2));
        assert!(!exc::pending());
    }

    #[test]
    fn dict_rejects_unhashable_keys() {
        exc::init();
        let keys = [list(&[int(1)])];
        let values = [int(1)];
        assert_eq!(dict_new(1, keys.as_ptr(), values.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );
    }

    #[test]
    fn list_indexing_wraps_and_reports_bounds() {
        exc::init();
        let v = list(&[int(10), int(20), int(30)]);
        assert_eq!(subscript(v, int(0)), int(10));
        assert_eq!(subscript(v, int(-1)), int(30));
        assert_eq!(subscript(v, int(-3)), int(10));
        assert_eq!(subscript(v, value::TRUE), int(20));

        assert_eq!(subscript(v, int(3)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list index out of range"
        );

        exc::init();
        assert_eq!(subscript(v, string("x")), NONE);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list indices must be integers or slices, not str"
        );
    }

    #[test]
    fn string_indexing_counts_scalars() {
        exc::init();
        let s = string("héllo");
        assert_eq!(value::as_str(subscript(s, int(1))), Some("é"));
        assert_eq!(value::as_str(subscript(s, int(-1))), Some("o"));
        assert_eq!(subscript(s, int(5)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "string index out of range"
        );

        exc::init();
        subscript(s, value::float_new(1.0));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "string indices must be integers, not float"
        );
    }

    #[test]
    fn dict_get_and_key_error_repr() {
        exc::init();
        let keys = [string("a"), int(1)];
        let values = [int(1), int(2)];
        let d = dict_new(2, keys.as_ptr(), values.as_ptr());
        assert_eq!(subscript(d, string("a")), int(1));
        assert_eq!(subscript(d, int(1)), int(2));

        assert_eq!(subscript(d, string("missing")), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "'missing'");

        exc::init();
        assert_eq!(subscript(d, list(&[])), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );
    }

    #[test]
    fn dict_key_error_args_keep_the_key_object() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        // The message stays the key's repr, but `args[0]` is the key itself.
        let key = tuple(&[int(1)]);
        let start = crate::heap::root_values(&[key]);
        assert_eq!(subscript(d, key), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        let exception = exc::pending_value();
        assert_eq!(value::to_string(exception), "(1,)");
        let args = value::as_tuple(exc::exception_attr(exception, "args").expect("args"))
            .expect("args tuple");
        assert_eq!(args.len(), 1);
        assert_eq!(args[0], key);
        exc::clear();

        // The same rule holds for `del d[key]`.
        let keys = [string("a")];
        let values = [int(1)];
        let filled = dict_new(1, keys.as_ptr(), values.as_ptr());
        assert_eq!(delete_subscript(filled, key), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        let exception = exc::pending_value();
        assert_eq!(value::to_string(exception), "(1,)");
        let args = value::as_tuple(exc::exception_attr(exception, "args").expect("args"))
            .expect("args tuple");
        assert_eq!(args.len(), 1);
        assert_eq!(args[0], key);
        crate::heap::release_roots(start);
        exc::clear();
    }

    #[test]
    fn deep_container_comparison_raises_recursion_error() {
        exc::init();
        let marker = crate::heap::root_values(&[]);
        let mut left = value::list_new(Vec::new());
        let mut right = value::list_new(Vec::new());
        // Far past the default limit: CPython reports `RecursionError` here.
        for _ in 0..1500 {
            left = value::list_new(vec![left]);
            right = value::list_new(vec![right]);
            crate::heap::push_scoped_root(left);
            crate::heap::push_scoped_root(right);
        }
        assert!(!equals(left, right));
        crate::heap::release_roots(marker);
        assert!(exc::pending());
        assert_eq!(exc::pending_tag(), crate::exc::RECURSION_ERROR as i64);
    }

    #[test]
    fn shallow_equality_and_cyclic_identity_are_unchanged() {
        exc::init();
        assert!(equals(
            list(&[int(1), string("a")]),
            list(&[int(1), string("a")])
        ));
        assert!(!equals(list(&[int(1)]), list(&[int(2)])));
        assert!(!exc::pending());

        // A self-referential container compares equal to itself through the
        // identity shortcut, before the recursion budget is charged.
        let marker = crate::heap::root_values(&[]);
        let cyclic = value::list_new(Vec::new());
        crate::heap::push_scoped_root(cyclic);
        if let Some(mut items) = value::list_items_mut(cyclic) {
            items.push(cyclic);
            crate::heap::write_barrier_edge(cyclic, cyclic);
        }
        assert!(equals(cyclic, cyclic));
        crate::heap::release_roots(marker);
        assert!(!exc::pending());
    }

    #[test]
    fn local_exact_list_set_keeps_header_fast_view_valid() {
        exc::init();
        let v = list(&[int(1), int(2), int(3)]);
        for (index, value) in [(0, 10), (-1, 20), (1, 30), (-2, 40), (2, 50)] {
            assert_eq!(list_set(v, int(index), int(value)), NONE);
            let header = unsafe { value::as_obj(v) }.unwrap();
            let items = unsafe { &*(header.data as *const Vec<i64>) };
            assert_eq!(header.fast_len, items.len());
            assert_eq!(header.fast_ptr as *const i64, items.as_ptr());
        }
        assert_eq!(value::as_list(v), Some(&[int(10), int(40), int(50)][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn local_exact_list_set_updates_and_raises_portably() {
        exc::init();
        let v = list(&[int(1), int(2)]);
        assert_eq!(list_set(v, int(-1), int(9)), NONE);
        assert_eq!(value::as_list(v), Some(&[int(1), int(9)][..]));
        assert_eq!(subscript_set(v, int(0), int(8)), NONE);
        assert_eq!(value::as_list(v), Some(&[int(8), int(9)][..]));
        assert!(!exc::pending());

        assert_eq!(list_set(v, int(2), int(0)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list assignment index out of range"
        );

        exc::init();
        assert_eq!(subscript_set(v, int(-3), int(0)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list assignment index out of range"
        );

        // A list subclass still mutates its owned payload through `list_set`
        // and dispatches its own `__setitem__` through `subscript_set`.
        exc::init();
        let subclass = value::class_new("L".to_string(), value::native_class("list"), Vec::new());
        let instance = value::instance_new(subclass);
        value::instance_set_container_payload(instance, list(&[int(1), int(2)]));
        assert_eq!(list_set(instance, int(-1), int(7)), NONE);
        assert_eq!(value::as_list(instance), Some(&[int(1), int(7)][..]));
        assert_eq!(value::type_class(instance), subclass);
        assert!(!exc::pending());

        extern "C" fn ignore_setitem(_argv: *const i64) -> i64 {
            NONE
        }
        let overriding = value::class_new(
            "M".to_string(),
            value::native_class("list"),
            vec![(
                "__setitem__".to_string(),
                value::function_new(
                    ignore_setitem as *const () as usize,
                    3,
                    "__setitem__".to_string(),
                ),
            )],
        );
        let overridden = value::instance_new(overriding);
        value::instance_set_container_payload(overridden, list(&[int(1), int(2)]));
        assert_eq!(subscript_set(overridden, int(0), int(99)), NONE);
        assert_eq!(value::as_list(overridden), Some(&[int(1), int(2)][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn subscript_set_updates_and_inserts() {
        exc::init();
        let v = list(&[int(1), int(2)]);
        assert_eq!(subscript_set(v, int(-1), int(9)), NONE);
        assert_eq!(value::as_list(v), Some(&[int(1), int(9)][..]));
        assert!(!exc::pending());

        subscript_set(v, int(2), int(0));
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list assignment index out of range"
        );

        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        assert_eq!(subscript_set(d, string("k"), int(5)), NONE);
        assert_eq!(subscript(d, string("k")), int(5));
        assert_eq!(subscript_set(d, string("k"), int(6)), NONE);
        assert_eq!(subscript(d, string("k")), int(6));
        assert!(!exc::pending());

        subscript_set(d, list(&[]), int(1));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );
    }

    #[test]
    fn assignment_rejects_non_containers() {
        exc::init();
        assert_eq!(subscript_set(string("abc"), int(0), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'str' object does not support item assignment"
        );

        exc::init();
        assert_eq!(subscript(int(1), int(0)), NONE);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'int' object is not subscriptable"
        );
    }

    #[test]
    fn structural_equality() {
        exc::init();
        assert!(equals(
            list(&[int(1), string("a")]),
            list(&[int(1), string("a")])
        ));
        assert!(!equals(list(&[int(1)]), list(&[int(1), int(2)])));
        assert!(equals(list(&[list(&[int(1)])]), list(&[list(&[int(1)])])));

        let k1 = [string("a"), string("b")];
        let v1 = [int(1), int(2)];
        let d1 = dict_new(2, k1.as_ptr(), v1.as_ptr());
        let k2 = [string("b"), string("a")];
        let v2 = [int(2), int(1)];
        let d2 = dict_new(2, k2.as_ptr(), v2.as_ptr());
        assert!(equals(d1, d2));

        let k3 = [string("b"), string("a")];
        let v3 = [int(2), int(3)];
        let d3 = dict_new(2, k3.as_ptr(), v3.as_ptr());
        assert!(!equals(d1, d3));
        assert!(!equals(d1, list(&[])));
        assert!(!equals(list(&[]), d1));

        // Numeric cross-type equality inside containers.
        assert!(equals(list(&[value::float_new(1.0)]), list(&[int(1)])));
        assert!(!equals(
            list(&[value::float_new(f64::NAN)]),
            list(&[value::float_new(f64::NAN)])
        ));
        assert!(!exc::pending());
    }

    #[test]
    fn tuple_literal_and_indexing() {
        exc::init();
        let items = [int(1), string("a"), int(3)];
        let t = tuple_new(items.len(), items.as_ptr());
        assert_eq!(value::as_tuple(t), Some(&items[..]));
        assert_eq!(value::type_name(t), "tuple");
        assert_eq!(value::to_string(t), "(1, 'a', 3)");
        assert!(!exc::pending());
        assert_eq!(value::to_string(tuple_new(0, std::ptr::null())), "()");

        assert_eq!(subscript(t, int(0)), int(1));
        assert_eq!(subscript(t, int(-1)), int(3));
        assert!(equals(subscript(t, value::TRUE), string("a")));

        exc::init();
        assert_eq!(subscript(t, int(3)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "tuple index out of range"
        );

        exc::init();
        subscript(t, string("x"));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "tuple indices must be integers or slices, not str"
        );
    }

    #[test]
    fn tuple_slice_and_immutability() {
        exc::init();
        let t = tuple(&[int(1), int(2), int(3)]);
        let reversed = slice(t, NONE, NONE, int(-1));
        assert_eq!(value::to_string(reversed), "(3, 2, 1)");
        assert_eq!(value::to_string(slice(t, int(1), NONE, NONE)), "(2, 3)");
        assert_eq!(value::to_string(slice(t, int(9), NONE, NONE)), "()");
        // Slices are fresh tuples.
        assert_ne!(t, reversed);
        assert!(!exc::pending());

        subscript_set(t, int(0), int(9));
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'tuple' object does not support item assignment"
        );
    }

    #[test]
    fn range_indexing_follows_the_progression() {
        exc::init();
        let ascending = value::range_new(0, 10, 1);
        assert_eq!(subscript(ascending, int(0)), int(0));
        assert_eq!(subscript(ascending, int(-1)), int(9));
        assert_eq!(subscript(ascending, value::TRUE), int(1));

        let stepped = value::range_new(3, 10, 2);
        assert_eq!(subscript(stepped, int(0)), int(3));
        assert_eq!(subscript(stepped, int(3)), int(9));
        assert_eq!(subscript(stepped, int(-4)), int(3));

        let descending = value::range_new(5, 0, -2);
        assert_eq!(subscript(descending, int(0)), int(5));
        assert_eq!(subscript(descending, int(-1)), int(1));
        assert!(!exc::pending());

        assert_eq!(subscript(ascending, int(10)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "range object index out of range"
        );

        exc::init();
        assert_eq!(subscript(ascending, int(-11)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);

        // An integer beyond `i64` is past the end of every range.
        let huge =
            value::bigint_new(num_bigint::BigInt::from(i64::MAX) + num_bigint::BigInt::from(1));
        exc::init();
        assert_eq!(subscript(ascending, huge), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "range object index out of range"
        );

        exc::init();
        assert_eq!(subscript(value::range_new(0, 0, 1), int(0)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);

        exc::init();
        assert_eq!(subscript(stepped, string("x")), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "range indices must be integers or slices, not str"
        );
    }

    #[test]
    fn range_slices_return_ranges() {
        exc::init();
        let r = value::range_new(0, 10, 1);
        assert_eq!(
            value::as_range(slice(r, NONE, NONE, NONE)),
            Some((0, 10, 1))
        );
        assert_eq!(
            value::as_range(slice(r, int(2), int(8), int(2))),
            Some((2, 8, 2))
        );
        assert_eq!(
            value::as_range(slice(r, NONE, NONE, int(-1))),
            Some((9, -1, -1))
        );
        assert_eq!(
            value::as_range(slice(r, int(5), int(1), NONE)),
            Some((5, 1, 1))
        );
        assert_eq!(
            value::as_range(slice(r, int(100), int(200), NONE)),
            Some((10, 10, 1))
        );
        assert!(!exc::pending());

        // A slice re-bases the source progression: element `i` stays
        // `start + i * step`, so a stepped range scales the slice step.
        let stepped = value::range_new(1, 10, 3);
        assert_eq!(
            value::as_range(slice(stepped, NONE, NONE, int(-1))),
            Some((7, -2, -3))
        );
        assert_eq!(
            value::as_range(slice(stepped, int(1), NONE, NONE)),
            Some((4, 10, 3))
        );

        // Empty sources keep CPython's computed bounds.
        let empty = value::range_new(0, 0, 1);
        assert_eq!(
            value::as_range(slice(empty, NONE, NONE, int(-1))),
            Some((-1, -1, -1))
        );
        assert_eq!(
            value::as_range(slice(empty, NONE, NONE, int(2))),
            Some((0, 0, 2))
        );

        // Slices are fresh range values.
        assert_ne!(slice(r, NONE, NONE, NONE), r);

        exc::init();
        assert_eq!(slice(r, NONE, NONE, int(0)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "slice step cannot be zero"
        );

        exc::init();
        assert_eq!(slice(r, string("a"), NONE, NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn unpack_checks_exact_length() {
        exc::init();
        let t = tuple(&[int(1), int(2)]);
        assert_eq!(unpack(t, 2), NONE);
        assert!(!exc::pending());
        assert_eq!(unpack(list(&[int(1)]), 1), NONE);
        assert!(!exc::pending());

        assert_eq!(unpack(t, 1), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "too many values to unpack (expected 1)"
        );

        exc::init();
        assert_eq!(unpack(t, 3), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "not enough values to unpack (expected 3, got 2)"
        );

        exc::init();
        assert_eq!(unpack(int(5), 1), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot unpack non-iterable int object"
        );
    }

    #[test]
    fn tuple_hashability_is_recursive() {
        exc::init();
        assert_eq!(unhashable_name(tuple(&[int(1), string("a")])), None);
        assert_eq!(
            unhashable_name(tuple(&[tuple(&[list(&[int(1)])])])),
            Some("list")
        );
        assert_eq!(
            unhashable_name(tuple(&[dict_new(0, std::ptr::null(), std::ptr::null())])),
            Some("dict")
        );
        assert_eq!(unhashable_name(set_from(list(&[int(1)]))), Some("set"));

        let keys = [tuple(&[int(1), int(2)])];
        let values = [int(7)];
        let d = dict_new(1, keys.as_ptr(), values.as_ptr());
        assert!(!exc::pending());
        assert_eq!(subscript(d, tuple(&[int(1), int(2)])), int(7));
        assert!(!exc::pending());

        exc::init();
        let bad = [tuple(&[int(1), list(&[int(2)])])];
        let values = [int(1)];
        assert_eq!(dict_new(1, bad.as_ptr(), values.as_ptr()), NONE);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'tuple' as a dict key (unhashable type: 'list')"
        );
    }

    #[test]
    fn tuple_structural_equality() {
        exc::init();
        assert!(equals(
            tuple(&[int(1), string("a")]),
            tuple(&[int(1), string("a")])
        ));
        assert!(!equals(tuple(&[int(1)]), tuple(&[int(1), int(2)])));
        assert!(equals(
            tuple(&[tuple(&[int(1)])]),
            tuple(&[tuple(&[int(1)])])
        ));
        // Tuples never equal lists.
        assert!(!equals(tuple(&[int(1)]), list(&[int(1)])));
        assert!(!exc::pending());
    }

    #[test]
    fn type_names_for_containers() {
        assert_eq!(value::type_name(list(&[])), "list");
        assert_eq!(
            value::type_name(dict_new(0, std::ptr::null(), std::ptr::null())),
            "dict"
        );
        assert_eq!(value::type_name(value::iter_new(int(1))), "iterator");
    }

    #[test]
    fn set_literal_dedupes_and_preserves_order() {
        exc::init();
        let items = [int(1), int(2), int(2), int(3), int(1)];
        let v = set_new(items.len(), items.as_ptr());
        assert_eq!(
            value::as_set(v),
            Some(&[int(1), int(2), int(3)][..]),
            "first occurrence wins"
        );
        assert_eq!(value::as_integer(crate::builtins::len(v)), Some(3));
        assert!(!exc::pending());

        // Strings compare by value, too.
        let repeated = [string("a"), string("b"), string("a")];
        let v = set_new(repeated.len(), repeated.as_ptr());
        assert_eq!(value::as_set(v), Some(&[repeated[0], repeated[1]][..]));
    }

    #[test]
    fn set_rejects_unhashable_elements() {
        exc::init();
        let bad = [list(&[int(1)])];
        assert_eq!(set_new(1, bad.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );

        exc::init();
        let nested = [tuple(&[int(1), list(&[int(2)])])];
        assert_eq!(set_new(1, nested.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'tuple' as a set element (unhashable type: 'list')"
        );

        exc::init();
        let inner = set_new(0, std::ptr::null());
        let with_set = [inner];
        assert_eq!(set_new(1, with_set.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'set' as a set element (unhashable type: 'set')"
        );
    }

    #[test]
    fn set_from_sequences_strings_and_dicts() {
        exc::init();
        let source = list(&[int(1), int(2), int(2), int(3)]);
        let s = set_from(source);
        let s_items = value::as_set(s).expect("set");
        assert_eq!(s_items, &[int(1), int(2), int(3)]);
        // Copy semantics: mutating the source must not affect the set.
        if let Some(mut items) = value::list_items_mut(source) {
            items[0] = int(9);
        }
        assert_eq!(value::as_set(s), Some(s_items));

        let text = string("aabb");
        let chars = set_from(text);
        let chars = value::as_set(chars).expect("set");
        assert_eq!(chars.len(), 2);
        assert_eq!(value::as_str(chars[0]), Some("a"));
        assert_eq!(value::as_str(chars[1]), Some("b"));

        let keys = [string("k"), int(1)];
        let values = [int(7), int(8)];
        let d = dict_new(2, keys.as_ptr(), values.as_ptr());
        let from_dict = set_from(d);
        let from_dict = value::as_set(from_dict).expect("set");
        assert_eq!(from_dict.len(), 2);
        assert!(set_contains(from_dict, keys[0]));
        assert!(set_contains(from_dict, int(1)));

        // Copy semantics for a set input.
        let original = set_from(list(&[int(1), int(2)]));
        let copied = set_from(original);
        assert_ne!(original, copied);
        assert_eq!(value::as_set(copied), value::as_set(original));
        assert!(!exc::pending());
    }

    #[test]
    fn set_from_consumes_ranges_and_iterators() {
        exc::init();
        // Every element of the range, in iteration order.
        let from_range = set_from(value::range_new(0, 6, 2));
        assert_eq!(
            value::as_set(from_range),
            Some(&[int(0), int(2), int(4)][..])
        );

        // An iterator is consumed, not copied: a second `set()` is empty.
        let iterator = crate::iter::iter_of(list(&[int(3), int(1), int(3)]));
        let from_iterator = set_from(iterator);
        assert_eq!(value::as_set(from_iterator), Some(&[int(3), int(1)][..]));
        assert_eq!(
            value::as_set(set_from(iterator)).map(|items| items.len()),
            Some(0)
        );
        assert!(!exc::pending());

        // Unhashable elements are reported while the iterator is consumed.
        let mixed = crate::iter::iter_of(list(&[int(1), list(&[int(2)])]));
        assert_eq!(set_from(mixed), NONE);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );
    }

    #[test]
    fn set_from_non_iterable_errors() {
        exc::init();
        assert_eq!(set_from(int(3)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'int' object is not iterable"
        );

        exc::init();
        assert_eq!(set_from(NONE), NONE);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'NoneType' object is not iterable"
        );
    }

    #[test]
    fn set_from_keeps_first_occurrence_order_and_length() {
        exc::init();
        // Repeated elements keep the position of their first occurrence.
        let repeated = list(&[int(4), int(2), int(4), int(7), int(2), int(4)]);
        let from_list = set_from(repeated);
        assert_eq!(
            value::as_set(from_list),
            Some(&[int(4), int(2), int(7)][..])
        );

        // A range yields every distinct element once, in range order.
        let from_range = set_from(value::range_new(5, 12, 3));
        assert_eq!(
            value::as_set(from_range),
            Some(&[int(5), int(8), int(11)][..])
        );
        assert!(!exc::pending());
    }

    #[test]
    fn set_constructor_handles_thousands_of_elements() {
        exc::init();
        // 5000 candidate items with repeats collapsing to 2000. The indexed
        // builder keeps this near-linear (a linear scan per insert would not
        // finish in a reasonable time).
        let items: Vec<i64> = (0..5000i64).map(|i| int(i % 2000)).collect();
        let built = set_new(items.len(), items.as_ptr());
        let set_items = value::as_set(built).expect("set");
        assert_eq!(set_items.len(), 2000);
        assert_eq!(set_items[0], int(0));
        assert_eq!(set_items[1], int(1));
        assert_eq!(set_items[1999], int(1999));

        // `set(range(5000))` keeps all 5000 distinct elements.
        let from_range = set_from(value::range_new(0, 5000, 1));
        assert_eq!(
            value::as_set(from_range).map(|items| items.len()),
            Some(5000)
        );
        assert!(!exc::pending());
    }

    #[test]
    fn set_constructor_collapses_equal_values_in_a_hash_bucket() {
        exc::init();
        // `1 == True` and `key_hash(1) == key_hash(True)`: the indexed builder
        // must still consult `equals` inside the bucket.
        let with_true = [int(1), value::bool_value(true)];
        let built = set_new(with_true.len(), with_true.as_ptr());
        assert_eq!(value::as_set(built), Some(&[int(1)][..]));

        // `1 == 1.0` shares the numeric hash bucket as well.
        let with_float = [int(1), value::float_new(1.0)];
        let built = set_new(with_float.len(), with_float.as_ptr());
        assert_eq!(value::as_set(built), Some(&[int(1)][..]));

        // Distinct values that merely collide keep both elements.
        let distinct = [
            int(1),
            int(2),
            value::float_new(1.0),
            value::bool_value(true),
        ];
        let built = set_new(distinct.len(), distinct.as_ptr());
        assert_eq!(value::as_set(built), Some(&[int(1), int(2)][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn set_equality_is_order_insensitive() {
        exc::init();
        let a = set_from(list(&[int(1), int(2), int(3)]));
        let b = set_from(list(&[int(3), int(1), int(2)]));
        let c = set_from(list(&[int(1), int(2)]));
        assert!(equals(a, b));
        assert!(!equals(a, c));
        assert!(!equals(a, list(&[int(1), int(2), int(3)])));
        assert!(equals(a, a));
        // Elements compare with Python equality (`1 == True`).
        let with_true = set_from(list(&[value::TRUE]));
        let with_one = set_from(list(&[int(1)]));
        assert!(equals(with_true, with_one));
    }

    #[test]
    fn set_find_freezes_mutable_set_operands() {
        exc::init();
        // A set holding a frozenset member: a mutable set with the same
        // elements is a valid lookup operand (`set(range(3)) in {frozenset(...)}`).
        let frozen = value::frozenset_new(vec![int(1), int(2)]);
        let start = crate::heap::root_values(&[frozen]);
        let items = [frozen];
        let probe = value::set_new(vec![int(2), int(1)]);
        let start_probe = crate::heap::root_values(&[probe]);
        assert_eq!(set_find(&items, probe), Some(0));
        assert!(set_contains(&items, probe));

        let missing = value::set_new(vec![int(3)]);
        crate::heap::root_values(&[missing]);
        assert_eq!(set_find(&items, missing), None);
        assert!(!set_contains(&items, missing));
        assert!(!exc::pending());
        crate::heap::release_roots(start_probe);
        crate::heap::release_roots(start);
    }

    #[test]
    fn set_lookup_accepts_mutable_sets_but_rejects_other_unhashables() {
        exc::init();
        // A mutable set is only rejected by insertion/hashing; a membership
        // lookup freezes it instead (`set() in {1}` is `False`).
        let mutable = value::set_new(vec![int(1)]);
        assert_eq!(set_lookup_error(mutable), None);
        assert!(!exc::pending());

        let bad = list(&[int(1)]);
        assert_eq!(set_lookup_error(bad), Some(NONE));
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );
        exc::clear();

        let nested = tuple(&[list(&[int(2)])]);
        assert_eq!(set_lookup_error(nested), Some(NONE));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'tuple' as a set element (unhashable type: 'list')"
        );
        exc::clear();
    }

    #[test]
    fn list_append_helper_pushes_onto_lists() {
        exc::init();
        let xs = list(&[int(1)]);
        assert_eq!(list_append(xs, int(2)), NONE);
        assert_eq!(list_append(xs, string("a")), NONE);
        let items = value::as_list(xs).expect("list");
        assert_eq!(items.len(), 3);
        assert_eq!(&items[..2], &[int(1), int(2)][..]);
        assert_eq!(value::as_str(items[2]), Some("a"));
        assert!(!exc::pending());

        exc::init();
        assert_eq!(list_append(tuple(&[]), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "descriptor 'append' for 'list' objects doesn't apply to a 'tuple' object"
        );

        exc::init();
        assert_eq!(list_append(int(1), int(2)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn set_add_helper_inserts_once_and_checks_hashability() {
        exc::init();
        let s = set_new(0, std::ptr::null());
        assert_eq!(set_add(s, int(1)), NONE);
        assert_eq!(set_add(s, int(2)), NONE);
        assert_eq!(set_add(s, int(1)), NONE, "duplicates are ignored");
        assert_eq!(set_add(s, value::TRUE), NONE, "1 == True is a duplicate");
        assert_eq!(value::as_set(s), Some(&[int(1), int(2)][..]));
        assert!(!exc::pending());

        exc::init();
        assert_eq!(set_add(s, list(&[int(1)])), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );

        exc::init();
        assert_eq!(set_add(list(&[]), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "descriptor 'add' for 'set' objects doesn't apply to a 'list' object"
        );
    }

    #[test]
    fn dict_set_helper_updates_first_position_last_value() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        assert_eq!(dict_set(d, string("a"), int(1)), NONE);
        assert_eq!(dict_set(d, string("b"), int(2)), NONE);
        assert_eq!(dict_set(d, string("a"), int(3)), NONE);
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 2);
        assert!(equals(pairs[0].0, string("a")));
        assert_eq!(pairs[0].1, int(3));
        assert!(equals(pairs[1].0, string("b")));
        assert_eq!(pairs[1].1, int(2));
        assert!(!exc::pending());

        exc::init();
        assert_eq!(dict_set(d, list(&[]), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );
        assert_eq!(value::as_dict(d).map(|p| p.len()), Some(2));

        exc::init();
        assert_eq!(dict_set(list(&[]), int(1), int(2)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'list' object does not support item assignment"
        );
    }

    fn invoke(obj: i64, method: &str, args: &[i64]) -> i64 {
        crate::methods::call(
            obj,
            method.as_ptr(),
            method.len(),
            args.len(),
            args.as_ptr(),
        )
    }

    #[test]
    fn dict_index_handles_ten_thousand_int_keys() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        for i in 0..10_000i64 {
            assert_eq!(dict_set(d, int(i), int(i * 2)), NONE);
        }
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 10_000);
        assert_eq!(pairs[0], (int(0), int(0)));
        assert_eq!(pairs[9_999], (int(9_999), int(19_998)));

        // Hash-bucket lookups find every key directly (correctness, not
        // timing): first, middle, last and a few in between.
        for i in [0i64, 1, 2_500, 4_999, 9_998, 9_999] {
            assert_eq!(subscript(d, int(i)), int(i * 2));
            assert_eq!(invoke(d, "get", &[int(i)]), int(i * 2));
        }
        assert!(!exc::pending());
    }

    #[test]
    fn dict_overwrite_keeps_position_and_numeric_keys_collide() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        dict_set(d, int(1), int(10));
        dict_set(d, string("k"), int(20));
        dict_set(d, int(1), int(30));
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], (int(1), int(30)), "first position, last value");
        assert!(equals(pairs[1].0, string("k")));

        // 1 == 1.0 == True in Python: one entry, key object unchanged.
        assert_eq!(dict_set(d, value::float_new(1.0), int(40)), NONE);
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], (int(1), int(40)));
        assert_eq!(dict_set(d, value::TRUE, int(50)), NONE);
        assert_eq!(value::as_dict(d).expect("dict")[0], (int(1), int(50)));
        assert_eq!(subscript(d, value::float_new(1.0)), int(50));
        assert_eq!(subscript(d, value::TRUE), int(50));
        assert_eq!(invoke(d, "get", &[value::TRUE]), int(50));

        // -0.0 and 0.0 share a bucket and compare equal.
        let zero = dict_new(0, std::ptr::null(), std::ptr::null());
        dict_set(zero, value::float_new(0.0), int(1));
        dict_set(zero, value::float_new(-0.0), int(2));
        assert_eq!(value::as_dict(zero).map(|p| p.len()), Some(1));
        assert_eq!(subscript(zero, int(0)), int(2));
        assert!(!exc::pending());
    }

    #[test]
    fn dict_hashes_string_bytes_and_tuple_keys() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        dict_set(d, string("a"), int(1));
        // A distinct string object with equal content overwrites in place.
        dict_set(d, string("a"), int(2));
        dict_set(d, value::bytes_new(vec![b'a']), int(3));
        dict_set(d, tuple(&[int(1), string("x")]), int(4));
        assert_eq!(value::as_dict(d).map(|p| p.len()), Some(3));
        assert_eq!(subscript(d, string("a")), int(2));
        assert_eq!(subscript(d, value::bytes_new(vec![b'a'])), int(3));
        assert_eq!(subscript(d, tuple(&[int(1), string("x")])), int(4));
        assert!(!exc::pending());

        // A structurally different tuple is missing, and the message is the
        // key's repr.
        assert_eq!(subscript(d, tuple(&[int(1), int(1)])), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "(1, 1)");
        crate::exc::clear();

        // NaN never equals itself, so a stored NaN key is never found.
        let nan = value::float_new(f64::NAN);
        let n = dict_new(0, std::ptr::null(), std::ptr::null());
        dict_set(n, nan, int(9));
        assert_eq!(value::as_dict(n).map(|p| p.len()), Some(1));
        assert_eq!(subscript(n, value::float_new(f64::NAN)), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn dict_constructor_index_dedupes_duplicates() {
        exc::init();
        let d = value::dict_new(vec![
            (int(1), int(1)),
            (string("a"), int(2)),
            (value::float_new(1.0), int(3)),
        ]);
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], (int(1), int(3)));
        assert!(equals(pairs[1].0, string("a")));
        assert_eq!(subscript(d, value::TRUE), int(3));
        assert!(!exc::pending());
    }

    #[test]
    fn dict_pop_clear_and_update_keep_index_consistent() {
        exc::init();
        let d = dict_new(0, std::ptr::null(), std::ptr::null());
        for i in 0..64i64 {
            dict_set(d, int(i), int(i));
        }

        assert_eq!(invoke(d, "pop", &[int(10)]), int(10));
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 63);
        assert_eq!(
            pairs[10],
            (int(11), int(11)),
            "live entries keep insertion order without the removed key"
        );
        assert_eq!(pairs[62], (int(63), int(63)));
        assert_eq!(pairs[0], (int(0), int(0)));
        assert!(!exc::pending());

        // The removed key is gone (KeyError) while the remaining live keys are
        // still reachable through the index.
        assert_eq!(subscript(d, int(10)), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "10");
        crate::exc::clear();
        assert_eq!(subscript(d, int(11)), int(11));
        assert_eq!(subscript(d, int(63)), int(63));

        // Re-inserting appends at the end.
        dict_set(d, int(10), int(100));
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 64);
        assert_eq!(pairs[63], (int(10), int(100)));

        // update overwrites in place and appends new keys.
        let source = dict_new(0, std::ptr::null(), std::ptr::null());
        dict_set(source, int(5), int(55));
        dict_set(source, int(999), int(9999));
        invoke(d, "update", &[source]);
        let pairs = value::as_dict(d).expect("dict");
        assert_eq!(pairs.len(), 65);
        assert_eq!(pairs[5], (int(5), int(55)));
        assert_eq!(pairs[64], (int(999), int(9999)));
        assert_eq!(subscript(d, int(5)), int(55));
        assert_eq!(subscript(d, int(999)), int(9999));
        assert!(!exc::pending());

        invoke(d, "clear", &[]);
        assert_eq!(value::as_dict(d).map(|p| p.len()), Some(0));
        assert_eq!(subscript(d, int(5)), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        crate::exc::clear();

        // The index is consistent again after a clear.
        dict_set(d, int(5), int(50));
        assert_eq!(value::as_dict(d).map(|p| p.len()), Some(1));
        assert_eq!(subscript(d, int(5)), int(50));
        assert!(!exc::pending());
    }

    #[test]
    fn delete_subscript_removes_list_items_and_dict_keys() {
        exc::init();
        let xs = list(&[int(1), int(2), int(3)]);
        assert_eq!(delete_subscript(xs, int(1)), NONE);
        assert_eq!(value::as_list(xs), Some(&[int(1), int(3)][..]));
        assert_eq!(delete_subscript(xs, int(-1)), NONE);
        assert_eq!(value::as_list(xs), Some(&[int(1)][..]));
        assert!(!exc::pending());

        assert_eq!(delete_subscript(xs, int(5)), NONE);
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "list assignment index out of range"
        );
        exc::clear();

        let keys = [string("a"), string("b")];
        let values = [int(1), int(2)];
        let d = dict_new(keys.len(), keys.as_ptr(), values.as_ptr());
        assert_eq!(delete_subscript(d, string("a")), NONE);
        assert_eq!(value::as_dict(d).map(|pairs| pairs.len()), Some(1));
        assert_eq!(subscript(d, string("b")), int(2));
        assert!(!exc::pending());

        assert_eq!(delete_subscript(d, string("a")), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "'a'");
        exc::clear();

        // Immutable receivers reject deletion.
        assert_eq!(delete_subscript(string("ab"), int(0)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'str' object does not support item deletion"
        );
    }

    #[test]
    fn delete_slice_clears_and_removes_selected_positions() {
        exc::init();
        let cleared = list(&[int(1), int(2), int(3)]);
        assert_eq!(delete_slice(cleared, NONE, NONE, NONE), NONE);
        assert_eq!(value::as_list(cleared), Some(&[][..]));
        assert!(!exc::pending());

        let plain = list(&[int(1), int(2), int(3), int(4), int(5)]);
        assert_eq!(delete_slice(plain, int(1), int(3), NONE), NONE);
        assert_eq!(value::as_list(plain), Some(&[int(1), int(4), int(5)][..]));

        let stepped = list(&[int(1), int(2), int(3), int(4), int(5)]);
        assert_eq!(delete_slice(stepped, int(0), int(5), int(2)), NONE);
        assert_eq!(value::as_list(stepped), Some(&[int(2), int(4)][..]));

        let backwards = list(&[int(1), int(2), int(3), int(4)]);
        assert_eq!(delete_slice(backwards, NONE, NONE, int(-1)), NONE);
        assert_eq!(value::as_list(backwards), Some(&[][..]));

        assert_eq!(delete_slice(tuple(&[int(1)]), NONE, NONE, NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'tuple' object does not support item deletion"
        );
        exc::clear();

        let zero = list(&[int(1)]);
        assert_eq!(delete_slice(zero, NONE, NONE, int(0)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "slice step cannot be zero"
        );
        assert_eq!(value::as_list(zero), Some(&[int(1)][..]));
    }

    /// `del instance[1]` and `del instance[:42]` dispatch `__delitem__` with
    /// the key CPython passes (an integer or a real `slice`).
    #[test]
    fn delete_dispatches_delitem_on_instances() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        use std::sync::atomic::{AtomicI64, Ordering};
        static DELETED_KEY: AtomicI64 = AtomicI64::new(0);
        extern "C" fn capture_delitem(argv: *const i64) -> i64 {
            // SAFETY: the binder passes `(self, key)` for a 2-arity method.
            let key = unsafe { *argv.add(1) };
            DELETED_KEY.store(key, Ordering::Relaxed);
            NONE
        }
        let class = value::class_new(
            "Deleter".to_string(),
            NONE,
            vec![(
                "__delitem__".to_string(),
                value::function_new(
                    capture_delitem as *const () as usize,
                    2,
                    "__delitem__".to_string(),
                ),
            )],
        );
        let instance = value::instance_new(class);

        assert_eq!(delete_subscript(instance, int(1)), NONE);
        assert!(!exc::pending());
        assert_eq!(
            value::as_integer(DELETED_KEY.load(Ordering::Relaxed)),
            Some(1)
        );

        assert_eq!(delete_slice(instance, NONE, int(42), NONE), NONE);
        assert!(!exc::pending());
        let key = DELETED_KEY.load(Ordering::Relaxed);
        assert_eq!(
            crate::builtins::slice_bounds(key),
            Some((NONE, int(42), NONE))
        );

        // A class without `__delitem__` is named in the TypeError, exactly as
        // CPython reports it.
        let plain = value::instance_new(value::class_new("Plain".to_string(), NONE, Vec::new()));
        assert_eq!(delete_slice(plain, NONE, NONE, NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'Plain' object does not support item deletion"
        );
    }

    /// A native scalar subclass instance hashes and compares as the wrapped
    /// builtin value, so it can key a dict next to the plain value.
    #[test]
    fn scalar_subclass_keys_hash_and_compare_as_the_builtin() {
        crate::exc::init();
        let int_class = value::native_class("int");
        let class = value::class_new_multi(
            "N".to_string(),
            vec![int_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let instance = value::instance_new(class);
        value::instance_set_scalar_payload(instance, int(3));
        assert!(equals(instance, int(3)));
        assert!(equals(int(3), instance));
        assert_eq!(key_hash(instance), key_hash(int(3)));

        let str_class = value::native_class("str");
        let sclass = value::class_new_multi(
            "S".to_string(),
            vec![str_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let text = value::instance_new(sclass);
        value::instance_set_scalar_payload(text, string("a"));
        assert!(equals(text, string("a")));
        assert!(equals(string("a"), text));
        assert_eq!(key_hash(text), key_hash(string("a")));
    }

    /// A user class's `__eq__` (how `pydantic` compares models) decides
    /// equality for its instances even when they sit inside containers, where
    /// no structural rule can tell two distinct instances apart.
    #[test]
    fn user_class_eq_dispatches_inside_containers() {
        extern "C" fn eq_by_marker(argv: *const i64) -> i64 {
            fn marker(v: i64) -> Option<i64> {
                value::instance_attr(v, "marker").and_then(value::as_integer)
            }
            // SAFETY: the method ABI passes the receiver and the other operand.
            let (left, right) = unsafe { (*argv, *argv.add(1)) };
            value::bool_value(marker(left) == marker(right))
        }

        crate::exc::init();
        let eq = value::function_new(eq_by_marker as *const () as usize, 2, "__eq__".to_string());
        let class = value::class_new("Model".to_string(), NONE, vec![("__eq__".to_string(), eq)]);
        let model = |marker: i64| {
            let instance = value::instance_new(class);
            value::instance_setattr(instance, "marker".to_string(), int(marker));
            instance
        };
        let (left, same, other) = (model(1), model(1), model(2));

        // Direct and nested comparisons run the class's `__eq__`.
        assert!(equals(left, same));
        assert!(equals(tuple(&[left]), tuple(&[same])));
        assert!(equals(list(&[left]), list(&[same])));
        assert!(equals(tuple(&[list(&[left])]), tuple(&[list(&[same])])));
        assert!(equals(tuple(&[left, int(3)]), tuple(&[same, int(3)])));
        assert!(!crate::exc::pending());

        // Different field values stay unequal in every position.
        assert!(!equals(left, other));
        assert!(!equals(tuple(&[left]), tuple(&[other])));
        assert!(!equals(list(&[left, same]), list(&[left, other])));
        assert!(!equals(tuple(&[list(&[other])]), tuple(&[list(&[left])])));
        assert!(!crate::exc::pending());

        // Identity still short-circuits, and a class without `__eq__` keeps
        // the identity fallback.
        assert!(equals(left, left));
        let bare = value::class_new("Bare".to_string(), NONE, Vec::new());
        assert!(!equals(
            value::instance_new(bare),
            value::instance_new(bare)
        ));
        assert!(!crate::exc::pending());
    }

    /// `complex` has no `Num` view, so nested equality must consult its
    /// `__eq__` instead of bailing out as a numeric mismatch
    /// (test_compare's `2 in [2.0, 2, 2+0j]` family).
    #[test]
    fn complex_compares_numerically_inside_containers() {
        exc::init();
        let complex_two = crate::builtins::build_complex(2.0, 0.0);
        assert!(equals(int(2), complex_two));
        assert!(equals(complex_two, int(2)));
        assert!(equals(value::float_new(2.0), complex_two));
        assert!(equals(list(&[int(2)]), list(&[complex_two])));
        assert!(equals(tuple(&[int(2)]), tuple(&[complex_two])));
        assert!(!equals(list(&[int(3)]), list(&[complex_two])));
        assert!(!crate::exc::pending());
    }

    /// A heap `BigInt` — an `int` beyond the tagged range — is numeric on one
    /// side of a comparison, but the other operand's `__eq__` still decides
    /// the pairing. `int.__eq__` declines, so the reflected method runs, like
    /// `Decimal(2**60) == 2**60` in `test_numeric_tower`. Before the fix the
    /// BigInt-vs-float arms returned `false` without consulting the instance.
    #[test]
    fn user_class_eq_dispatches_against_heap_bigints() {
        extern "C" fn eq_int_attribute(argv: *const i64) -> i64 {
            // SAFETY: the method ABI passes the receiver and the other operand.
            let (left, right) = unsafe { (*argv, *argv.add(1)) };
            let Some(stored) = value::instance_attr(left, "value") else {
                return value::NOT_IMPLEMENTED;
            };
            // Exact comparison, the way `Decimal.__eq__` handles an `int`;
            // `to_bigint` covers tagged values and arbitrary-precision ones.
            value::bool_value(
                value::to_bigint(stored)
                    .is_some_and(|number| value::to_bigint(right) == Some(number)),
            )
        }

        crate::exc::init();
        let eq = value::function_new(
            eq_int_attribute as *const () as usize,
            2,
            "__eq__".to_string(),
        );
        let class = value::class_new("Big".to_string(), NONE, vec![("__eq__".to_string(), eq)]);
        let holder_of = |big: i64| {
            let holder = value::instance_new(class);
            value::instance_setattr(holder, "value".to_string(), big);
            holder
        };

        // 2**60 is one past the tagged-immediate range (`MAX_INT == 2**60 - 1`)
        // and still fits `i64`; 2**70 is arbitrary precision.
        for shift in [60usize, 70] {
            let big = value::bigint_new(num_bigint::BigInt::from(1) << shift);
            assert!(value::is_bigint(big));
            let holder = holder_of(big);

            // Both operand orders, direct and nested.
            assert!(equals(big, holder));
            assert!(equals(holder, big));
            assert!(equals(tuple(&[big]), tuple(&[holder])));
            assert!(equals(tuple(&[holder]), tuple(&[big])));
            assert!(equals(list(&[big]), list(&[holder])));

            // A different integer must not match through the same path.
            let larger = value::bigint_new(num_bigint::BigInt::from(1) << (shift + 1));
            assert!(!equals(larger, holder));
            assert!(!equals(tuple(&[larger]), tuple(&[holder])));
        }
        assert!(!crate::exc::pending());
    }

    #[test]
    fn range_equality_and_hash_follow_the_canonical_key() {
        crate::exc::init();
        // CPython's `range_equals`/`range_hash`: (length, start, step) with
        // start ignored for an empty range and step ignored for one member.
        let equal_pairs = [
            (value::range_new(0, 0, 1), value::range_new(0, -1, 1)),
            (value::range_new(1, 1, 3), value::range_new(0, 0, 1)),
            (value::range_new(5, 6, 1), value::range_new(5, 7, 2)),
            (value::range_new(0, 5, 2), value::range_new(0, 6, 2)),
        ];
        for (left, right) in equal_pairs {
            assert!(equals(left, right));
            assert!(equals(right, left));
            assert_eq!(key_hash(left), key_hash(right));
        }
        assert!(!equals(
            value::range_new(0, 4, 2),
            value::range_new(0, 5, 2)
        ));
        assert!(!equals(
            value::range_new(0, 2, 1),
            value::range_new(0, 3, 1)
        ));
        // A range never equals another container type, even the same members.
        assert!(!equals(
            value::range_new(0, 2, 1),
            value::tuple_new(vec![int(0), int(1)])
        ));
        assert!(!equals(
            value::tuple_new(vec![int(0), int(1)]),
            value::range_new(0, 2, 1)
        ));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn range_subscript_accepts_indices_beyond_i64() {
        crate::exc::init();
        // `range(-sys.maxsize, sys.maxsize)` has 2**64 - 2 members: index
        // `2**63 + 1` is inside it but does not fit `i64`.
        let range = value::range_new(-i64::MAX, i64::MAX, 1);
        let index = value::bigint_new(num_bigint::BigInt::from((1u64 << 63) + 1));
        let item = subscript(range, index);
        assert_eq!(value::as_integer(item), Some(2));
        assert!(!crate::exc::pending());

        // Past either end raises `IndexError`, like CPython.
        let too_far = value::bigint_new(num_bigint::BigInt::from(1u64 << 63) << 1usize);
        let _ = subscript(range, too_far);
        assert_eq!(crate::exc::pending_tag(), i64::from(INDEX_ERROR));
        crate::exc::clear();
        let too_negative = value::bigint_new(-(num_bigint::BigInt::from(1u64 << 63) << 1usize));
        let _ = subscript(range, too_negative);
        assert_eq!(crate::exc::pending_tag(), i64::from(INDEX_ERROR));
        crate::exc::clear();

        // A non-integer index keeps the range wording.
        let _ = subscript(range, value::float_new(1.0));
        assert_eq!(crate::exc::pending_tag(), i64::from(TYPE_ERROR));
        crate::exc::clear();
    }

    #[test]
    fn range_slice_clamps_huge_bounds() {
        crate::exc::init();
        let range = value::range_new(0, 10, 1);
        let huge = value::bigint_new(num_bigint::BigInt::from(1) << 100usize);
        // `range(10)[2**100:]` is `range(10, 10)`, not an `OverflowError`.
        assert_eq!(
            value::as_range(slice(range, huge, NONE, NONE)),
            Some((10, 10, 1))
        );
        let negative = value::bigint_new(-(num_bigint::BigInt::from(1) << 100usize));
        assert_eq!(
            value::as_range(slice(range, NONE, negative, NONE)),
            Some((0, 0, 1))
        );
        // A huge index selects like CPython's clamped start.
        let index = value::bigint_new(num_bigint::BigInt::from((1u64 << 63) + 1));
        assert_eq!(
            value::as_range(slice(range, index, NONE, NONE)),
            Some((10, 10, 1))
        );
        assert!(!crate::exc::pending());
    }

    #[test]
    fn big_range_subscript_and_slices_are_exact() {
        exc::init();
        // A huge-length range starting at 0: the indices below are positions
        // beyond `i64`, and each selected member equals its position.
        let base = num_bigint::BigInt::from(1) << 100usize;
        let stop = &base + num_bigint::BigInt::from(10);
        let range = crate::builtins::range_new(int(0), value::bigint_new(stop.clone()), int(1));
        assert!(!exc::pending());

        // A big index selects the exact member.
        let member = subscript(
            range,
            value::bigint_new(&base + num_bigint::BigInt::from(3)),
        );
        assert_eq!(
            value::as_bigint(member),
            Some(&(&base + num_bigint::BigInt::from(3)))
        );
        // Negative indices resolve against the exact length.
        let last = subscript(range, int(-1));
        assert_eq!(
            value::as_bigint(last),
            Some(&(&base + num_bigint::BigInt::from(9)))
        );
        // The end of the range is exclusive, like CPython.
        exc::init();
        let _ = subscript(range, value::bigint_new(stop.clone()));
        assert_eq!(exc::pending_tag(), INDEX_ERROR as i64);
        exc::clear();

        // A slice re-bases onto the same progression with exact bounds.
        let two = value::bigint_new(&base + num_bigint::BigInt::from(2));
        let four = value::bigint_new(&base + num_bigint::BigInt::from(4));
        let sliced = slice(range, two, four, NONE);
        let bounds = value::range_bounds(sliced).expect("range payload");
        assert_eq!(bounds.start(), &base + num_bigint::BigInt::from(2));
        assert_eq!(bounds.stop(), &base + num_bigint::BigInt::from(4));
        assert_eq!(bounds.step(), num_bigint::BigInt::from(1));
        assert!(!exc::pending());
    }

    #[test]
    fn range_len_raises_when_the_length_exceeds_ssize_t() {
        crate::exc::init();
        // `range(-sys.maxsize, sys.maxsize)` has 2**64 - 2 members.
        let overflowing = value::range_new(-i64::MAX, i64::MAX, 1);
        let _ = crate::builtins::len(overflowing);
        assert_eq!(
            crate::exc::pending_tag(),
            i64::from(crate::exc::OVERFLOW_ERROR)
        );
        crate::exc::clear();
        // A length of exactly `sys.maxsize` still fits.
        let fits = value::range_new(-i64::MAX, i64::MAX, 2);
        assert_eq!(
            value::as_integer(crate::builtins::len(fits)),
            Some(i64::MAX)
        );
        assert!(!crate::exc::pending());
    }

    /// A `complex` value hashes numerically, not through the cached class's
    /// implicit `__hash__ = None` (test_richcmp's `d[1+0j]`), and a real
    /// complex value shares the int/float bucket with its real part.
    #[test]
    fn complex_keys_hash_numerically_and_match_real_numeric_keys() {
        exc::init();
        let real = crate::builtins::build_complex(3.0, 0.0);
        assert_eq!(key_hash(real), key_hash(int(3)));
        assert_eq!(key_hash(real), key_hash(value::float_new(3.0)));
        let one_real = crate::builtins::build_complex(1.0, 0.0);
        assert_eq!(key_hash(one_real), key_hash(TRUE));

        // A nonzero imaginary part lives in the complex domain, and two equal
        // complex values share a bucket.
        let complex = crate::builtins::build_complex(1.0, 2.0);
        let same = crate::builtins::build_complex(1.0, 2.0);
        assert_eq!(key_hash(complex), key_hash(same));
        assert_ne!(key_hash(complex), key_hash(int(1)));

        // Dict lookup through `equals` must find the numeric key and never
        // raise `TypeError: unhashable type: 'complex'`.
        let dict = value::dict_new(vec![(int(1), string("one"))]);
        let pairs = value::as_dict(dict).expect("dict pairs");
        assert_eq!(
            dict_find(pairs, crate::builtins::build_complex(1.0, 0.0)),
            Some(0)
        );
        assert!(!exc::pending());
        assert!(set_contains(&[real], int(3)));
        assert!(!exc::pending());
    }

    /// A dict view's set operation returns a mutable `set`; a `frozenset`
    /// result needs both operands to be frozensets (test_dictviews'
    /// `frozenset(d) & d.keys()`).
    #[test]
    fn dict_view_set_operations_return_sets() {
        exc::init();
        let dict = value::dict_new(vec![(string("d"), int(4))]);
        let view = value::dict_view_new(dict, value::DictViewKind::Keys);
        let items = value::frozenset_from_set(value::set_new(vec![string("d"), string("e")]));
        let result = set_operation(SetOp::And, view, items).expect("set-like");
        assert!(
            !value::is_frozen_set(result),
            "view & frozenset must be a set"
        );
        let elements = value::as_set(result).expect("set payload");
        assert_eq!(elements.len(), 1);
        assert!(equals(elements[0], string("d")), "{elements:?}");

        // `d.keys() - {'b'}` (test_dictviews): the subtraction yields a
        // mutable set holding the remaining key, not a frozenset.
        let result = set_operation(SetOp::Sub, view, items).expect("set-like");
        assert!(
            !value::is_frozen_set(result),
            "view - frozenset must be a set"
        );
        let elements = value::as_set(result).expect("set payload");
        assert!(elements.is_empty(), "{elements:?}");

        let result = set_operation(SetOp::And, items, view).expect("set-like");
        assert!(
            !value::is_frozen_set(result),
            "frozenset & view must be a set"
        );
        let elements = value::as_set(result).expect("set payload");
        assert_eq!(elements.len(), 1);
        assert!(equals(elements[0], string("d")), "{elements:?}");

        // Two frozensets keep the frozen result type.
        let frozen = value::frozenset_from_set(value::set_new(vec![string("d")]));
        let both = set_operation(SetOp::Or, items, frozen).expect("set-like");
        assert!(value::is_frozen_set(both));
    }

    /// Equal bound methods hash into one bucket even though every attribute
    /// access allocates a fresh value (test_class `testHashComparisonOfMethods`).
    #[test]
    fn bound_method_keys_hash_by_receiver_and_function() {
        exc::init();
        let method = value::function_new(0, 1, "f".to_string());
        let other = value::function_new(0, 1, "g".to_string());
        let class = value::class_new(
            "A".to_string(),
            NONE,
            vec![("f".to_string(), method), ("g".to_string(), other)],
        );
        let receiver = value::instance_new(class);
        let first = value::bound_method_new(receiver, "f".to_string());
        let second = value::bound_method_new(receiver, "f".to_string());
        assert_ne!(first, second);
        assert_eq!(key_hash(first), key_hash(second));
        assert!(equals(first, second));

        // Different method names and different receivers stay in different
        // buckets, so a lookup never compares unrelated methods.
        assert_ne!(
            key_hash(first),
            key_hash(value::bound_method_new(receiver, "g".to_string()))
        );
        assert_ne!(
            key_hash(first),
            key_hash(value::bound_method_new(
                value::instance_new(class),
                "f".to_string()
            ))
        );
    }

    /// An `int` subclass with its own `__eq__` decides membership: the exact
    /// numeric fast path must not bypass the overridden slot
    /// (test_range's `test_types`).
    #[test]
    fn int_subclass_eq_override_decides_container_equality() {
        exc::init();
        extern "C" fn always_true(_argv: *const i64) -> i64 {
            TRUE
        }
        let eq = value::function_new(always_true as *const () as usize, 2, "__eq__".to_string());
        let class = value::class_new_multi(
            "C3".to_string(),
            vec![value::native_class("int")],
            NONE,
            vec![("__eq__".to_string(), eq, hydro_ir::MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        value::instance_set_scalar_payload(instance, int(11));
        assert!(equals(instance, int(3)));
        assert!(equals(int(3), instance));
        assert!(equals(list(&[instance]), list(&[int(99)])));
        assert!(!exc::pending());
    }

    fn set_of(items: &[i64]) -> i64 {
        value::set_new(items.to_vec())
    }

    fn dict_of(pairs: &[(i64, i64)]) -> i64 {
        value::dict_new(pairs.to_vec())
    }

    fn next_step(iterator: i64, out: &mut i64) -> i64 {
        crate::iter::iter_next(iterator, out)
    }

    #[test]
    fn tombstones_preserve_live_insertion_order_across_set_and_dict_ops() {
        exc::init();
        let s = set_of(&[int(1), int(2), int(3), int(4)]);
        invoke(s, "remove", &[int(2)]);
        assert_eq!(
            value::as_set(s),
            Some(&[int(1), int(3), int(4)][..]),
            "a middle removal keeps live insertion order"
        );
        // Reinserting an equal element appends at the end.
        invoke(s, "add", &[int(2)]);
        assert_eq!(
            value::as_set(s),
            Some(&[int(1), int(3), int(4), int(2)][..])
        );
        // Remove the first element and then reinsert it at the end.
        invoke(s, "remove", &[int(1)]);
        assert_eq!(value::as_set(s), Some(&[int(3), int(4), int(2)][..]));
        invoke(s, "add", &[int(1)]);
        assert_eq!(
            value::as_set(s),
            Some(&[int(3), int(4), int(2), int(1)][..])
        );
        // copy and update after removals.
        let copied = invoke(s, "copy", &[]);
        assert_eq!(
            value::as_set(copied),
            Some(&[int(3), int(4), int(2), int(1)][..])
        );
        let other = set_of(&[int(2), int(9)]);
        invoke(s, "update", &[other]);
        assert_eq!(
            value::as_set(s),
            Some(&[int(3), int(4), int(2), int(1), int(9)][..])
        );
        // set algebra over sets with tombstone histories.
        let difference = set_operation(SetOp::Sub, s, other).expect("set-like");
        assert_eq!(
            value::as_set(difference),
            Some(&[int(3), int(4), int(1)][..])
        );
        let union = set_operation(SetOp::Or, s, set_of(&[int(7), int(1)])).expect("set-like");
        assert_eq!(
            value::as_set(union),
            Some(&[int(3), int(4), int(2), int(1), int(9), int(7)][..])
        );
        invoke(s, "clear", &[]);
        assert_eq!(value::as_set(s), Some(&[][..]));

        // Dict: interleaved overwrite/remove/reinsert keeps live order.
        let d = dict_of(&[
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
        ]);
        invoke(d, "pop", &[int(2)]);
        dict_set(d, int(3), int(333)); // overwrite keeps position, no epoch bump
        assert_eq!(
            value::as_dict(d),
            Some(&[(int(1), int(10)), (int(3), int(333)), (int(4), int(40))][..])
        );
        dict_set(d, int(2), int(222)); // reinsertion appends at the end
        assert_eq!(
            value::as_dict(d),
            Some(
                &[
                    (int(1), int(10)),
                    (int(3), int(333)),
                    (int(4), int(40)),
                    (int(2), int(222)),
                ][..]
            )
        );
        invoke(d, "pop", &[int(1)]);
        let d_copy = invoke(d, "copy", &[]);
        assert_eq!(value::as_dict(d_copy), value::as_dict(d));
        let source = dict_of(&[(int(4), int(444)), (int(9), int(90))]);
        invoke(d, "update", &[source]);
        assert_eq!(
            value::as_dict(d),
            Some(
                &[
                    (int(3), int(333)),
                    (int(4), int(444)),
                    (int(2), int(222)),
                    (int(9), int(90)),
                ][..]
            )
        );
        invoke(d, "clear", &[]);
        assert_eq!(value::as_dict(d), Some(&[][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn removing_first_middle_and_last_keeps_order_and_lookups() {
        exc::init();
        let s = set_of(&[int(1), int(2), int(3), int(4), int(5)]);
        invoke(s, "remove", &[int(1)]);
        assert_eq!(
            value::as_set(s),
            Some(&[int(2), int(3), int(4), int(5)][..])
        );
        invoke(s, "remove", &[int(5)]);
        assert_eq!(value::as_set(s), Some(&[int(2), int(3), int(4)][..]));
        invoke(s, "remove", &[int(3)]);
        assert_eq!(value::as_set(s), Some(&[int(2), int(4)][..]));
        assert!(set_contains_value(s, int(2)));
        assert!(set_contains_value(s, int(4)));
        assert!(set_find_value(s, int(2)).is_some());
        assert!(set_find_value(s, int(4)).is_some());
        assert_eq!(set_find_value(s, int(1)), None);
        assert_eq!(set_find_value(s, int(3)), None);
        assert_eq!(set_find_value(s, int(5)), None);

        let d = dict_of(&[
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
            (int(5), int(50)),
        ]);
        invoke(d, "pop", &[int(1)]);
        invoke(d, "pop", &[int(5)]);
        invoke(d, "pop", &[int(3)]);
        assert_eq!(
            value::as_dict(d),
            Some(&[(int(2), int(20)), (int(4), int(40))][..])
        );
        assert_eq!(subscript(d, int(2)), int(20));
        assert_eq!(subscript(d, int(4)), int(40));
        for key in [int(1), int(3), int(5)] {
            assert_eq!(subscript(d, key), NONE);
            assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
            crate::exc::clear();
        }
        assert!(!exc::pending());
    }

    #[test]
    fn tombstone_trim_and_compaction_run_at_the_contract_threshold() {
        exc::init();
        // Set: removing non-tail positions tombstones them without shifting or
        // shrinking the raw vector until `dead_count > live`.
        let s = set_of(&[int(10), int(20), int(30), int(40)]);
        for (target, expected_live, expected_dead, expected_raw) in
            [(int(10), 3, 1, 4), (int(20), 2, 2, 4)]
        {
            let position = value::set_data(s).unwrap().find(target).unwrap();
            assert_eq!(value::set_data_mut(s).unwrap().remove(position), target);
            let raw = value::set_data(s).unwrap();
            assert_eq!(raw.live, expected_live);
            assert_eq!(raw.dead_count, expected_dead);
            assert_eq!(raw.items().len(), expected_raw);
            assert!(raw.has_tombstones());
        }
        let position = value::set_data(s).unwrap().find(int(30)).unwrap();
        assert_eq!(value::set_data_mut(s).unwrap().remove(position), int(30));
        let raw = value::set_data(s).unwrap();
        assert_eq!(raw.live, 1);
        assert_eq!(raw.dead_count, 0);
        assert_eq!(raw.items().len(), 1);
        assert_eq!(raw.items(), &[int(40)]);
        assert!(!raw.has_tombstones());

        // A read accessor compacts pending tombstones before returning.
        let pending = set_of(&[int(1), int(2), int(3), int(4)]);
        let position = value::set_data(pending).unwrap().find(int(2)).unwrap();
        value::set_data_mut(pending).unwrap().remove(position);
        let raw = value::set_data(pending).unwrap();
        assert!(raw.has_tombstones());
        assert_eq!(raw.items().len(), 4);
        assert_eq!(value::as_set(pending), Some(&[int(1), int(3), int(4)][..]));
        let compacted = value::set_data(pending).unwrap();
        assert!(!compacted.has_tombstones());
        assert_eq!(compacted.dead_count, 0);
        assert_eq!(compacted.items().len(), 3);

        // Dict: same threshold via the non-compacting dict guard.
        let d = dict_of(&[
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
        ]);
        for (key, expected_live, expected_dead) in [(int(2), 3, 1), (int(3), 2, 2)] {
            let removed = value::dict_pairs_mut(d).unwrap().remove(key);
            assert!(removed.is_some());
            let guard = value::dict_pairs_mut(d).unwrap();
            assert_eq!(guard.live, expected_live);
            assert_eq!(guard.dead_count, expected_dead);
            assert_eq!(guard.entries().len(), 4);
            assert!(guard.has_tombstones());
        }
        let removed = value::dict_pairs_mut(d).unwrap().remove(int(1));
        assert!(removed.is_some());
        let guard = value::dict_pairs_mut(d).unwrap();
        assert_eq!(guard.live, 1);
        assert_eq!(guard.dead_count, 0);
        assert_eq!(guard.entries().len(), 1);
        assert_eq!(guard.entries()[0], (int(4), int(40)));
        assert!(!guard.has_tombstones());
        drop(guard);

        // Reading a dict compacts pending tombstones.
        let pending = dict_of(&[
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
        ]);
        value::dict_pairs_mut(pending).unwrap().remove(int(2));
        {
            let guard = value::dict_pairs_mut(pending).unwrap();
            assert!(guard.has_tombstones());
            assert_eq!(guard.entries().len(), 4);
        }
        assert_eq!(
            value::as_dict(pending),
            Some(&[(int(1), int(10)), (int(3), int(30)), (int(4), int(40))][..])
        );
        let guard = value::dict_pairs_mut(pending).unwrap();
        assert!(!guard.has_tombstones());
        assert_eq!(guard.dead_count, 0);
        assert_eq!(guard.entries().len(), 3);
        assert!(!exc::pending());
    }

    #[test]
    fn pop_and_popitem_return_the_last_live_element_and_pair() {
        exc::init();
        let s = set_of(&[int(1), int(2), int(3), int(4), int(5)]);
        invoke(s, "remove", &[int(5)]); // trailing removal
        invoke(s, "remove", &[int(2)]); // middle removal
        assert_eq!(invoke(s, "pop", &[]), int(4));
        assert_eq!(invoke(s, "pop", &[]), int(3));
        assert_eq!(invoke(s, "pop", &[]), int(1));
        assert_eq!(invoke(s, "pop", &[]), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "pop from an empty set"
        );
        crate::exc::clear();

        let d = dict_of(&[
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
            (int(5), int(50)),
        ]);
        invoke(d, "pop", &[int(5)]);
        invoke(d, "pop", &[int(2)]);
        let popped = invoke(d, "popitem", &[]);
        assert_eq!(subscript(popped, int(0)), int(4));
        assert_eq!(subscript(popped, int(1)), int(40));
        let popped = invoke(d, "popitem", &[]);
        assert_eq!(subscript(popped, int(0)), int(3));
        assert_eq!(subscript(popped, int(1)), int(30));
        let popped = invoke(d, "popitem", &[]);
        assert_eq!(subscript(popped, int(0)), int(1));
        assert_eq!(subscript(popped, int(1)), int(10));
        assert_eq!(invoke(d, "popitem", &[]), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "popitem(): dictionary is empty"
        );
        crate::exc::clear();
    }

    #[test]
    fn none_sentinels_survive_tombstones_and_compaction() {
        exc::init();
        // A live `None` set element is distinct from a `None` tombstone sentinel.
        let s = set_of(&[NONE, int(1), int(2), int(3), int(4)]);
        for target in [int(1), int(2), int(3)] {
            let position = value::set_data(s).unwrap().find(target).unwrap();
            value::set_data_mut(s).unwrap().remove(position);
        }
        assert_eq!(value::as_set(s), Some(&[NONE, int(4)][..]));
        assert_eq!(set_find_value(s, NONE), Some(0));
        assert!(set_contains_value(s, NONE));
        let raw = value::set_data(s).unwrap();
        assert!(!raw.has_tombstones());
        assert_eq!(raw.dead_count, 0);
        assert_eq!(raw.live_items().collect::<Vec<_>>(), vec![NONE, int(4)]);

        // Removing the live `None` element leaves only non-`None` members live;
        // a second removal forces compaction while a `None` tombstone remains.
        let s = set_of(&[NONE, int(7), int(8)]);
        invoke(s, "remove", &[NONE]);
        assert_eq!(set_find_value(s, NONE), None);
        assert_eq!(value::as_set(s), Some(&[int(7), int(8)][..]));
        invoke(s, "remove", &[int(7)]);
        assert_eq!(value::as_set(s), Some(&[int(8)][..]));
        assert_eq!(set_find_value(s, NONE), None);
        let raw = value::set_data(s).unwrap();
        assert!(!raw.has_tombstones());
        assert_eq!(raw.dead_count, 0);

        // A live `(None, None)` dict entry is distinct from a tombstone pair.
        let d = dict_of(&[
            (NONE, NONE),
            (int(1), int(10)),
            (int(2), int(20)),
            (int(3), int(30)),
            (int(4), int(40)),
        ]);
        for key in [int(1), int(2), int(3)] {
            value::dict_pairs_mut(d).unwrap().remove(key);
        }
        assert_eq!(
            value::as_dict(d),
            Some(&[(NONE, NONE), (int(4), int(40))][..])
        );
        assert_eq!(subscript(d, NONE), NONE);
        assert!(!exc::pending());
        {
            let guard = value::dict_pairs_mut(d).unwrap();
            assert!(!guard.has_tombstones());
            assert_eq!(
                guard.live_entries().collect::<Vec<_>>(),
                vec![(NONE, NONE), (int(4), int(40))]
            );
        }
        // Removed keys are absent even though their tombstone payload was
        // `(None, None)`.
        invoke(d, "pop", &[NONE]);
        assert_eq!(subscript(d, NONE), NONE);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        crate::exc::clear();
        assert_eq!(value::as_dict(d), Some(&[(int(4), int(40))][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn iteration_detects_set_and_dict_mutations_and_ignores_overwrites() {
        exc::init();
        // Set size change.
        let s = set_of(&[int(1), int(2), int(3)]);
        let iterator = crate::iter::iter_of(s);
        let mut out = NONE;
        assert_eq!(next_step(iterator, &mut out), 1);
        assert_eq!(out, int(1));
        invoke(s, "remove", &[int(3)]);
        assert_eq!(next_step(iterator, &mut out), 0);
        assert_eq!(exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "Set changed size during iteration"
        );
        crate::exc::clear();

        // Dict size change.
        let d = dict_of(&[(int(1), int(10)), (int(2), int(20)), (int(3), int(30))]);
        let iterator = crate::iter::iter_of(d);
        assert_eq!(next_step(iterator, &mut out), 1);
        assert_eq!(out, int(1));
        invoke(d, "pop", &[int(3)]);
        assert_eq!(next_step(iterator, &mut out), 0);
        assert_eq!(exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "dictionary changed size during iteration"
        );
        crate::exc::clear();

        // Dict key-set change of the same size (remove one key, append another).
        let d = dict_of(&[(int(1), int(10)), (int(2), int(20)), (int(3), int(30))]);
        let iterator = crate::iter::iter_of(d);
        assert_eq!(next_step(iterator, &mut out), 1);
        invoke(d, "pop", &[int(2)]);
        dict_set(d, int(4), int(40));
        assert_eq!(next_step(iterator, &mut out), 0);
        assert_eq!(exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "dictionary keys changed during iteration"
        );
        crate::exc::clear();

        // Dict keys view iterator observes the same key-set change.
        let d = dict_of(&[(int(1), int(10)), (int(2), int(20)), (int(3), int(30))]);
        let view = value::dict_view_new(d, value::DictViewKind::Keys);
        let iterator = crate::iter::iter_of(view);
        assert_eq!(next_step(iterator, &mut out), 1);
        invoke(d, "pop", &[int(2)]);
        dict_set(d, int(4), int(40));
        assert_eq!(next_step(iterator, &mut out), 0);
        assert_eq!(exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "dictionary keys changed during iteration"
        );
        crate::exc::clear();

        // Overwriting an existing value during iteration is allowed.
        let d = dict_of(&[(int(1), int(10)), (int(2), int(20)), (int(3), int(30))]);
        let iterator = crate::iter::iter_of(d);
        assert_eq!(next_step(iterator, &mut out), 1);
        assert_eq!(out, int(1));
        dict_set(d, int(2), int(222));
        assert_eq!(next_step(iterator, &mut out), 1);
        assert_eq!(out, int(2));
        assert_eq!(next_step(iterator, &mut out), 1);
        assert_eq!(out, int(3));
        assert_eq!(next_step(iterator, &mut out), 0);
        assert!(!exc::pending());
    }

    #[test]
    fn backward_shift_table_erase_keeps_all_remaining_keys_findable() {
        exc::init();
        const COUNT: i64 = 96;
        let s = set_of(&(0..COUNT).map(int).collect::<Vec<_>>());
        let mut removed: Vec<i64> = (0..COUNT).filter(|k| *k % 3 != 0).collect();
        removed.sort_by_key(|&k| (k * 73) % 101);
        for key in &removed {
            invoke(s, "remove", &[int(*key)]);
        }
        for key in 0..COUNT {
            if key % 3 != 0 {
                assert_eq!(set_find_value(s, int(key)), None, "removed set key {key}");
                assert!(!set_contains_value(s, int(key)));
            } else {
                assert!(
                    set_find_value(s, int(key)).is_some(),
                    "remaining set key {key}"
                );
                assert!(set_contains_value(s, int(key)));
            }
        }
        let expected_set: Vec<i64> = (0..COUNT).filter(|k| *k % 3 == 0).map(int).collect();
        assert_eq!(value::as_set(s), Some(expected_set.as_slice()));

        let d = dict_of(
            &(0..COUNT)
                .map(|k| (int(k), int(k * 10)))
                .collect::<Vec<_>>(),
        );
        for key in &removed {
            invoke(d, "pop", &[int(*key)]);
        }
        for key in 0..COUNT {
            if key % 3 != 0 {
                assert_eq!(subscript(d, int(key)), NONE, "removed dict key {key}");
                assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
                crate::exc::clear();
                assert!(value::as_dict_data(d).unwrap().find(int(key)).is_none());
            } else {
                assert_eq!(subscript(d, int(key)), int(key * 10));
                assert!(value::as_dict_data(d).unwrap().find(int(key)).is_some());
            }
        }
        let expected_dict: Vec<(i64, i64)> = (0..COUNT)
            .filter(|k| *k % 3 == 0)
            .map(|k| (int(k), int(k * 10)))
            .collect();
        assert_eq!(value::as_dict(d), Some(expected_dict.as_slice()));
        assert!(!exc::pending());
    }
}

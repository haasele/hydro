//! Runtime iterators for `for ... in` over lists, strings, dicts, tuples,
//! sets, ranges, text files, standard streams and `csv.reader` snapshots
//! (ARCHITECTURE §3.2), plus the callable iterator built by
//! `iter(callable, sentinel)`, the legacy sequence iterator used for classes
//! that only define `__getitem__`, and the lazy combinators behind
//! `filter`/`map`/`zip` and `itertools`.
//!
//! Container iterators are index-based: the target is not copied, so mutations
//! made during the loop are observed. Iterating a string yields one-character
//! strings by Unicode scalar value; dicts yield keys in insertion order.
//! Iterating a file yields its lines (each value keeps its trailing `\n`:
//! `str` for a text file, `bytes` for a binary file), reading one line per
//! step through the file's own cursor. `sys.stdin` yields one line per step
//! from descriptor 0 and stops at end of file. A CSV reader yields a freshly
//! built list (or dict for `DictReader`) per parsed row. A callable iterator
//! invokes its zero-argument callable once per step and stops as soon as the
//! result equals the sentinel (`==`), or once the callable raises
//! `StopIteration`.
//!
//! A user class with no `__iter__` but a `__getitem__` is iterated through the
//! legacy sequence protocol: each step calls `__getitem__(0)`, `__getitem__(1)`,
//! ... and iteration stops at `IndexError`. `__len__` is not consulted, so a
//! class defining only `__getitem__` is iterable too.
//!
//! The lazy combinators ([`iter_new_filter`], [`iter_new_map`],
//! [`iter_new_zip`], [`iter_new_zip_longest`], [`iter_new_chain`], ...) keep
//! their state in the iterator's `target` list, so an infinite source is
//! consumed only by the steps the caller actually requests. That is what
//! CPython's lazy `itertools`/`filter`/`map`/`zip` objects do, and it is the
//! difference between `islice(count(), 3)` terminating and hanging.

use num_bigint::BigInt;

use crate::exc::{self, INDEX_ERROR, TYPE_ERROR};
use crate::value;
use std::io::BufRead;

/// Whether `class` defines a callable `__next__` (CPython's `tp_iternext`
/// slot): `__next__ = None` leaves the slot empty.
fn class_has_next(class: i64) -> bool {
    match value::class_lookup(class, "__next__") {
        Some(value::ClassEntry::Method(_, function)) => function != value::NONE,
        Some(value::ClassEntry::Attr(item)) => item != value::NONE,
        None => false,
    }
}

/// The type name CPython reports for a non-iterator `__iter__` result: the
/// user-visible class name for an instance, otherwise the runtime type name.
fn iterator_result_type_name(value: i64) -> &'static str {
    value::instance_class_name(value).unwrap_or_else(|| value::type_name(value))
}

/// Calls a class namespace's `__iter__` with `obj` bound as the receiver.
///
/// A generated method with signature metadata binds through the shared method
/// binder; a native slot trampoline or a runtime-assigned function takes the
/// receiver as its leading argument.
fn call_iter_function(obj: i64, class: i64, function: i64) -> i64 {
    if !value::function_signature(function).is_empty() && value::function_full_entry(function) != 0
    {
        crate::core::methods::call_user_method(
            obj,
            class,
            hydro_ir::MethodKind::Normal,
            function,
            "__iter__",
            &[],
            &[],
        )
    } else {
        let arguments = [obj];
        crate::core::builtins::call(function, 1, arguments.as_ptr())
    }
}

/// Whether `obj` implements the iteration protocol, including the legacy
/// `__getitem__` sequence protocol. A failed lookup is cleared so callers can
/// fall back to their own operator error.
pub(crate) fn is_iterable(obj: i64) -> bool {
    let _ = iter_new(obj);
    if exc::pending() {
        exc::clear();
        false
    } else {
        true
    }
}

/// `hydro_iter_new`: creates an iterator for a list, string, dict, tuple, set,
/// range, text file, CSV reader or a generator object.
pub(crate) fn iter_new(obj: i64) -> i64 {
    // A plain generator is its own iterator (`iter(gen) is gen`); returning it
    // directly also keeps `for x in gen` loops from allocating a wrapper.
    if crate::fiber::generator_ptr(obj).is_some() {
        return obj;
    }
    // Iterating an iterator returns it unchanged (`for` uses `iter(obj)`).
    if value::as_iter(obj).is_some() {
        return obj;
    }
    // A class object is iterable when its metaclass defines `__iter__`
    // (CPython's class iteration protocol). `enum.EnumType.__iter__` is the
    // main user of this path, and it must receive the class as `cls`.
    if value::as_class(obj).is_some() {
        let metaclass = value::class_metaclass(obj);
        if metaclass != value::NONE {
            if let Some(entry) = value::class_lookup(metaclass, "__iter__") {
                let result = match entry {
                    value::ClassEntry::Method(kind, function) => {
                        crate::core::methods::call_user_method(
                            obj,
                            metaclass,
                            kind,
                            function,
                            "__iter__",
                            &[],
                            &[],
                        )
                    }
                    value::ClassEntry::Attr(function) => {
                        let arguments = [obj];
                        crate::core::builtins::call(function, 1, arguments.as_ptr())
                    }
                };
                if exc::pending() {
                    return value::NONE;
                }
                if value::as_iter(result).is_some() || value::as_fiber(result).is_some() {
                    return result;
                }
                if let Some(inner) = value::as_instance(result) {
                    if class_has_next(inner.class) {
                        return result;
                    }
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "iter() returned non-iterator of type '{}'",
                        iterator_result_type_name(result)
                    ),
                );
            }
        }
    }
    if let Some(instance) = value::as_instance(obj) {
        let iter_entry = value::class_lookup(instance.class, "__iter__");
        // CPython's legacy sequence protocol: a class without `__iter__` whose
        // type has a `__getitem__` slot is iterable through a sequence
        // iterator (`iter(SequenceClass(3))`). An explicit
        // `__iter__ = None` disables that fallback, exactly like the C slot
        // staying empty.
        if iter_entry.is_none() {
            // A subclass of a native sequence that does not override
            // `__iter__` inherits the native iterator, not the legacy
            // `__getitem__` sequence protocol (`class T(list): def
            // __getitem__(...)` still iterates the list payload).
            if value::as_list(obj).is_some()
                || value::as_tuple(obj).is_some()
                || value::as_str(obj).is_some()
                || value::as_bytes(obj).is_some()
                || value::as_bytearray(obj).is_some()
            {
                return value::iter_new(obj);
            }
            if sequence_protocol_class(instance.class) {
                return iter_new_sequence(obj);
            }
        }
        // Bind the `__iter__` the class namespace actually holds. A runtime
        // assignment (`LazyList.__iter__ = _lazy`, pytz's lazily filled list)
        // lands in the namespace overlay as a plain function and must bind the
        // receiver, while a user descriptor goes through `__get__` itself.
        let dispatched = match iter_entry {
            Some(value::ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) => {
                if function == value::NONE {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("'{}' object is not iterable", iterable_type_name(obj)),
                    );
                }
                Some(call_iter_function(obj, instance.class, function))
            }
            Some(value::ClassEntry::Attr(entry)) => {
                if entry == value::NONE {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("'{}' object is not iterable", iterable_type_name(obj)),
                    );
                }
                Some(
                    if let Some(bound) =
                        crate::core::methods::descriptor_get(entry, obj, instance.class)
                    {
                        if exc::pending() {
                            return value::NONE;
                        }
                        crate::core::builtins::call(bound, 0, std::ptr::null())
                    } else if value::as_function(entry).is_some() {
                        call_iter_function(obj, instance.class, entry)
                    } else {
                        let arguments = [obj];
                        crate::core::builtins::call(entry, 1, arguments.as_ptr())
                    },
                )
            }
            // `__iter__` absent or owned by a non-normal slot: the builtin
            // payload branches below handle the value.
            _ => None,
        };
        if let Some(result) = dispatched {
            if exc::pending() {
                return value::NONE;
            }
            if value::as_iter(result).is_some() || value::as_fiber(result).is_some() {
                return result;
            }
            // An instance returned by `__iter__` is already an iterator when
            // it defines `__next__`; return it unchanged (CPython's
            // `iter(obj) is obj` for self-returning iterators). Anything else
            // is not an iterator: CPython never re-enters `iter()` on the
            // result, so a self-returning class without `__next__` raises
            // instead of recursing.
            if let Some(inner) = value::as_instance(result) {
                if class_has_next(inner.class) {
                    return result;
                }
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "iter() returned non-iterator of type '{}'",
                    iterator_result_type_name(result)
                ),
            );
        }
    }
    if let Some(values) = value::namedtuple_values(obj) {
        return value::iter_new(value::list_new(values));
    }
    // Python's sequence protocol: a type with `__getitem__` is iterable even
    // without `__iter__`. The iterator calls `obj[0]`, `obj[1]`, ... until
    // `IndexError` (Python 2-style iteration; test_hash's `DefaultIterSeq`).
    if let Some(instance) = value::as_instance(obj) {
        if sequence_getitem(instance.class).is_some() {
            return value::iter_new(obj);
        }
    }
    if value::as_list(obj).is_some()
        || value::as_str(obj).is_some()
        || value::as_bytes(obj).is_some()
        || value::as_memoryview(obj).is_some()
        || value::as_dict_view(obj).is_some()
        || value::dict_data(obj).is_some()
        || value::as_defaultdict(obj).is_some()
        || value::as_tuple(obj).is_some()
        || value::set_data(obj).is_some()
        || value::as_namespace(obj).is_some()
        || value::range_bounds(obj).is_some()
        || value::as_file(obj).is_some()
        || value::as_std_stream(obj).is_some()
        || value::as_csv_reader(obj).is_some()
        || value::as_template(obj).is_some()
    {
        // Dicts, sets and dict views are temporarily immutable during
        // iteration: a size change raises instead of yielding shifted data.
        if value::dict_data(obj).is_some()
            || value::as_defaultdict(obj).is_some()
            || value::as_dict_view(obj).is_some()
        {
            return iter_new_tracked(obj, TRACK_DICT);
        }
        if value::set_data(obj).is_some() {
            return iter_new_tracked(obj, TRACK_SET);
        }
        value::iter_new(obj)
    } else if let Some(tuple) = crate::modules::extension::ext_tuple(obj) {
        value::iter_new(tuple)
    } else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not iterable", iterable_type_name(obj)),
        )
    }
}

/// `iter(obj)`: returns an existing iterator or generator unchanged (CPython
/// semantics), otherwise creates an iterator like [`iter_new`].
pub(crate) fn iter_of(obj: i64) -> i64 {
    if crate::fiber::generator_ptr(obj).is_some() || value::as_iter(obj).is_some() {
        obj
    } else {
        iter_new(obj)
    }
}

/// Iterator over a dict whose iterator reports `RuntimeError` on a size change.
pub(crate) const TRACK_DICT: usize = 1;
/// Iterator over a set whose iterator reports `RuntimeError` on a size change.
pub(crate) const TRACK_SET: usize = 2;
/// Fast iterator over a deque's native payload, forwards.
pub(crate) const TRACK_DEQUE: usize = 3;
/// Fast iterator over a deque's native payload, backwards (`reversed(deque)`).
pub(crate) const TRACK_DEQUE_REVERSED: usize = 4;
/// `reversed(list)`: live backwards walk, appends ignored.
pub(crate) const TRACK_LIST_REVERSED: usize = 5;
/// Legacy sequence iterator: calls `target.__getitem__(index)` per step.
pub(crate) const TRACK_SEQUENCE: usize = 6;
/// Lazy `filter`/`filterfalse` iterator.
const TRACK_FILTER: usize = 7;
/// Lazy `map` iterator.
const TRACK_MAP: usize = 8;
/// Lazy `zip` iterator (no fill value).
const TRACK_ZIP: usize = 9;
/// Lazy `itertools.starmap` iterator.
const TRACK_STARMAP: usize = 10;
/// Lazy `itertools.accumulate` iterator.
const TRACK_ACCUMULATE: usize = 11;
/// Lazy `itertools.compress` iterator.
const TRACK_COMPRESS: usize = 12;
/// Lazy `itertools.batched` iterator.
const TRACK_BATCHED: usize = 13;
/// Lazy `itertools.chain` iterator.
const TRACK_CHAIN: usize = 14;
/// Lazy `itertools.cycle` iterator.
const TRACK_CYCLE: usize = 15;
/// Lazy `itertools.pairwise` iterator.
const TRACK_PAIRWISE: usize = 16;
/// Lazy `itertools.zip_longest` iterator.
const TRACK_ZIP_LONGEST: usize = 17;
/// Lazy `itertools.chain.from_iterable` iterator.
const TRACK_CHAIN_FROM: usize = 18;
/// Lazy `itertools.product` iterator.
const TRACK_PRODUCT: usize = 19;
/// `reversed(range(...))`: a lazy backwards walk over the range payload.
///
/// CPython's `reversed(range)` is a `range_iterator` over a rebased range;
/// Hydro keeps the source `range` value in the iterator state and yields
/// `range_item(len - 1 - index)` per step. Nothing is materialised, so a range
/// with billions of members starts instantly.
pub(crate) const TRACK_RANGE_REVERSED: usize = 20;
/// `reversed(sequence)`: a bounded lazy backwards walk over an object that
/// implements the sequence protocol.
///
/// CPython's `reversed` falls back to `PySequence_Check` + `PySequence_Size`
/// and then serves `seq[len - 1 - index]` per step; this kind keeps the
/// sequence and its length in the state list so the walk is lazy and stops
/// exactly at `len` members, instead of iterating a `__getitem__` that never
/// raises `IndexError`.
pub(crate) const TRACK_REVERSED_SEQUENCE: usize = 21;

/// One step of a native lazy iterator.
enum Step {
    /// The step produced an element.
    Item(i64),
    /// The iterator is exhausted (no pending exception).
    Exhausted,
    /// The step raised; the exception is pending.
    Failed,
}

/// Builds a native lazy iterator whose `target` is `slots`.
fn new_native_iterator(kind: usize, slots: Vec<i64>) -> i64 {
    let state = value::list_new(slots);
    let roots = crate::heap::root_values(&[state]);
    let iterator = value::iter_new(state);
    if let Some(state) = value::iter_state_mut(iterator) {
        state.mutation_kind = kind;
    }
    crate::heap::release_roots(roots);
    iterator
}

/// Borrows the native iterator state, checking the single `KIND_ITER` header
/// directly instead of dispatching through the generic payload enum.
#[inline(always)]
fn native_iter_state(v: i64) -> Option<&'static value::IterState> {
    // SAFETY: `as_obj` validates the heap tag and non-null address; the value
    // is reachable from the runtime roots while an iterator step runs.
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_ITER {
        return None;
    }
    // SAFETY: the allocator installed a `Box<IterState>` payload for
    // `KIND_ITER`; the borrow ends before any user code runs.
    let state = unsafe { &*(obj.data as *const Box<value::IterState>) };
    Some(state.as_ref())
}

/// Exclusive variant of [`native_iter_state`] for the hot index/exhaustion
/// updates.
#[inline(always)]
fn native_iter_state_mut(v: i64) -> Option<&'static mut value::IterState> {
    // SAFETY: `as_obj` validates the heap tag and non-null address; iterators
    // belong to one loop and are advanced only by the runtime while rooted by
    // the caller.
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_ITER {
        return None;
    }
    // SAFETY: the allocator installed a `Box<IterState>` payload for
    // `KIND_ITER`; no borrow spans a user call.
    let state = unsafe { &mut *(obj.data as *mut Box<value::IterState>) };
    Some(state.as_mut())
}

/// The element slice of a plain list, without the generic payload dispatch.
#[inline(always)]
fn exact_list_slice(v: i64) -> Option<&'static [i64]> {
    // SAFETY: `as_obj` validates the heap tag; the value is rooted by its
    // owner.
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_LIST {
        return None;
    }
    // SAFETY: the allocator installed a `Vec<i64>` payload for `KIND_LIST`.
    Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() })
}

/// The element slice of a plain list or tuple, without the generic payload
/// dispatch or subclass resolution.
#[inline(always)]
fn exact_sequence_slice(v: i64) -> Option<&'static [i64]> {
    // SAFETY: `as_obj` validates the heap tag; the value is rooted by its
    // owner.
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_LIST && obj.kind != value::KIND_TUPLE {
        return None;
    }
    // SAFETY: the allocator installed a `Vec<i64>` payload for both kinds.
    Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() })
}

/// Mutable state of an ordinary untracked iterator whose target is an exact
/// list or tuple, the common `zip` source fast path.
#[inline(always)]
fn fast_sequence_state_mut(v: i64) -> Option<&'static mut value::IterState> {
    // SAFETY: `as_obj` validates the heap tag; the iterator is rooted by the
    // caller while its step runs.
    let obj = unsafe { value::as_obj(v) }?;
    if obj.kind != value::KIND_ITER {
        return None;
    }
    // SAFETY: the allocator installed a `Box<IterState>` payload for
    // `KIND_ITER`; no borrow spans user code.
    let state = unsafe { &mut *(obj.data as *mut Box<value::IterState>) };
    let state = state.as_mut();
    if state.from_callable
        || state.from_filter
        || state.mutation_kind != 0
        || state.dict_len != usize::MAX
        || state.dict_epoch != 0
    {
        return None;
    }
    Some(state)
}

/// One direct step of a plain list/tuple source iterator into `out`.
/// Returns `None` when the source needs the generic [`iter_next`] path.
#[inline(always)]
fn fast_sequence_step(source: i64, out: *mut i64) -> Option<i64> {
    let state = fast_sequence_state_mut(source)?;
    if state.exhausted {
        return Some(0);
    }
    let items = exact_sequence_slice(state.target)?;
    let position = usize::try_from(state.index).unwrap_or(usize::MAX);
    match items.get(position).copied() {
        Some(item) => {
            state.index += 1;
            // SAFETY: callers pass a writable local or caller-owned slot.
            unsafe { *out = item };
            Some(1)
        }
        None => {
            state.exhausted = true;
            Some(0)
        }
    }
}
/// Preflights one plain list/tuple source iterator without mutating it.
/// Returns the state to advance and its next item when the source can be
/// stepped directly; `None` leaves every state untouched for the generic
/// [`iter_next`] path.
#[inline(always)]
fn fast_sequence_ready(v: i64) -> Option<(&'static mut value::IterState, i64)> {
    let state = fast_sequence_state_mut(v)?;
    if state.exhausted {
        return None;
    }
    let items = exact_sequence_slice(state.target)?;
    let position = usize::try_from(state.index).unwrap_or(usize::MAX);
    let item = items.get(position).copied()?;
    Some((state, item))
}

/// The element slice of a list or a native list-subclass instance.
#[inline(always)]
fn list_slice(v: i64) -> Option<&'static [i64]> {
    if let Some(items) = exact_list_slice(v) {
        return Some(items);
    }
    value::as_list(v)
}

/// Reads slot `index` of a native iterator's state list.
fn state_slot(state: i64, index: usize) -> i64 {
    value::as_list(state)
        .and_then(|items| items.get(index).copied())
        .unwrap_or(value::NONE)
}

/// Writes slot `index` of a native iterator's state list.
fn state_set(state: i64, index: usize, item: i64) {
    if let Some(mut items) = value::list_items_mut(state) {
        if let Some(slot) = items.get_mut(index) {
            *slot = item;
        }
    }
    crate::heap::write_barrier_edge(state, item);
}

/// Appends `item` to the traced list `list`.
fn push_state_item(list: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
    }
    crate::heap::write_barrier_edge(list, item);
}

/// Snapshot of a traced list's elements.
fn state_items(list: i64) -> Vec<i64> {
    value::as_list(list)
        .map(|items| items.to_vec())
        .unwrap_or_default()
}

/// Current length of the container a tracked iterator walks.
fn tracked_len(kind: usize, target: i64) -> Option<usize> {
    match kind {
        TRACK_DICT => {
            if let Some(dict) = value::dict_data(target) {
                Some(dict.len())
            } else if let Some((pairs, _)) = value::as_defaultdict(target) {
                Some(pairs.len())
            } else {
                let view = value::as_dict_view(target)?;
                Some(crate::core::container::dict_view_len(view))
            }
        }
        TRACK_SET => value::set_data(target).map(|data| data.len()),
        TRACK_LIST_REVERSED => value::as_list(target).map(|items| items.len()),
        _ => None,
    }
}

/// Whether a tracked iterator's container was mutated since the iterator was
/// created.
///
/// Dicts and sets track their length; a same-size mutation is still invisible
/// to them until `container.rs` grows a version counter. Deques keep a
/// monotonic version on the instance, like CPython's `deque->state`, so any
/// mutation is detected, even when the length ends up unchanged. A reversed
/// list iterator follows list mutation semantics instead of raising.
fn tracked_mutated(kind: usize, target: i64, expected_len: usize) -> bool {
    match kind {
        TRACK_DEQUE | TRACK_DEQUE_REVERSED => {
            crate::modules::collections::deque_iter_version(target) != expected_len
        }
        TRACK_LIST_REVERSED | 0 => false,
        // The legacy sequence and lazy combinator iterators own their own
        // stepping; none of them observes a container size.
        1 | 2 => tracked_len(kind, target) != Some(expected_len),
        _ => false,
    }
}

/// Whether a class takes part in CPython's legacy sequence protocol: no
/// `__iter__` (the caller checked), but a callable `__getitem__`.
fn sequence_protocol_class(class: i64) -> bool {
    match value::class_lookup(class, "__getitem__") {
        Some(value::ClassEntry::Method(_, _)) => true,
        Some(value::ClassEntry::Attr(entry)) => value::as_function(entry).is_some(),
        None => false,
    }
}

/// `iter(sequence)` for a class that only defines `__getitem__`.
///
/// The iterator keeps the sequence reference and an index, so mutations made
/// through the sequence are observed by later steps (CPython's
/// `seqiterobject`). A step past the end drops the reference: `IndexError`
/// and `StopIteration` from `__getitem__` end the iteration, every other
/// exception propagates.
/// Spelling used when `obj` is not iterable: an instance reports its class
/// name (`'NoIterClass' object is not iterable`), every other value its kind.
fn iterable_type_name(v: i64) -> String {
    value::instance_class_value(v)
        .and_then(value::class_display_name)
        .map(str::to_string)
        .unwrap_or_else(|| value::type_name_of(v))
}

pub(crate) fn iter_new_sequence(sequence: i64) -> i64 {
    let iterator = value::iter_new(sequence);
    if let Some(state) = value::iter_state_mut(iterator) {
        state.mutation_kind = TRACK_SEQUENCE;
    }
    iterator
}

/// Creates an iterator that refuses to continue after its target's length
/// changed, matching CPython's dict/set iterators.
pub(crate) fn iter_new_tracked(target: i64, kind: usize) -> i64 {
    let iterator = value::iter_new(target);
    if let Some(state) = value::iter_state_mut(iterator) {
        state.mutation_kind = kind;
        state.expected_len = tracked_len(kind, target).unwrap_or(0);
    }
    iterator
}

/// `reversed(list)`: a live backwards iterator. Appends after creation are
/// ignored and a shrink below the current position ends iteration, exactly
/// like CPython's `list_reverseiterator`.
pub(crate) fn iter_new_reversed_list(target: i64) -> i64 {
    iter_new_tracked(target, TRACK_LIST_REVERSED)
}

/// `reversed(sequence)` for an object that only implements the sequence
/// protocol (`__len__` + `__getitem__`).
///
/// `length` is the value `reversed` read from `__len__` when the iterator was
/// created; the walk serves positions `length - 1 .. 0` and never calls
/// `__getitem__` past them, so a sequence whose `__getitem__` never fails
/// cannot loop forever.
pub(crate) fn iter_new_reversed_sequence(sequence: i64, length: i64) -> i64 {
    new_native_iterator(
        TRACK_REVERSED_SEQUENCE,
        vec![sequence, crate::ops::int_result(length)],
    )
}

/// `reversed(range(...))`: a lazy backwards walk.
///
/// The source range lives in the iterator's state list (so the collector
/// traces it); each step computes the exact remaining length and reads the
/// member at `length - 1 - index`. No value is ever materialised, matching
/// CPython's laziness for ranges of any size.
pub(crate) fn iter_new_reversed_range(range: i64) -> i64 {
    new_native_iterator(TRACK_RANGE_REVERSED, vec![range])
}

/// The source range of a `reversed(range(...))` iterator.
///
/// `__reduce__` uses it to rebuild the iterator through `reversed(range)` at
/// the recorded position; `None` for every other iterator kind.
pub(crate) fn reversed_range_source(iter: i64) -> Option<i64> {
    let state = value::as_iter(iter)?;
    if state.mutation_kind != TRACK_RANGE_REVERSED {
        return None;
    }
    Some(state_slot(state.target, 0))
}

/// Looks up a builtin by name in `builtins.__dict__` the way CPython's
/// `_PyEval_GetBuiltin` does, including the dictionary equality probe and its
/// possible user `__eq__` side effects. Missing entries fall back to the cached
/// runtime builtin value.
fn reduce_builtin(name: &str, fallback: hydro_ir::Builtin) -> i64 {
    let default = value::builtin_function_new(fallback);
    let Some(dict) = crate::core::globals::registry_get("module.dict:builtins") else {
        return default;
    };
    let key = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[key]);
    let result = crate::core::container::subscript(dict, key);
    crate::heap::release_roots(roots);
    if exc::pending() {
        if exc::pending_tag() == i64::from(crate::exc::KEY_ERROR) {
            exc::clear();
            return default;
        }
        return value::NONE;
    }
    if result == value::NONE {
        default
    } else {
        result
    }
}

/// `iterator.__reduce__()` for every runtime iterator kind, following the
/// CPython reducer of the underlying C iterator type.
///
/// The exhausted state matters: CPython drops the sequence reference once a
/// sequence iterator runs past its end, and the reduced state then names an
/// empty sequence instead of the original container (bpo-101765). Range
/// iterators reduce to a fresh `range` from the current position with a
/// `None` index, and a reversed list iterator reduces through the canonical
/// `reversed` builtin.
pub(crate) fn reduce_value(obj: i64) -> i64 {
    let Some(initial) = value::as_iter(obj) else {
        return exc::raise_with_message(TYPE_ERROR, "object is not an iterator");
    };
    let from_callable = initial.from_callable;
    let mutation_kind = initial.mutation_kind;
    // CPython's iterator reducers fetch `iter`/`reversed` from the builtins
    // namespace before reading the iterator state (`_PyEval_GetBuiltin`). That
    // lookup can run a user `__eq__` on a colliding key in `builtins.__dict__`
    // (bpo-101765), mutating or exhausting this iterator; read the state only
    // after the lookup has completed.
    let reversed_list = !from_callable && mutation_kind == TRACK_LIST_REVERSED;
    let iter_fn = if reversed_list {
        value::builtin_function_new(hydro_ir::Builtin::Iter)
    } else {
        reduce_builtin("iter", hydro_ir::Builtin::Iter)
    };
    let reversed_fn = if reversed_list {
        reduce_builtin("reversed", hydro_ir::Builtin::Reversed)
    } else {
        iter_fn
    };
    if exc::pending() {
        return value::NONE;
    }
    let Some(state) = value::as_iter(obj) else {
        return exc::raise_with_message(TYPE_ERROR, "object is not an iterator");
    };
    let target = state.target;
    let index = state.index;
    let exhausted = state.exhausted;
    let from_callable = state.from_callable;
    let mutation_kind = state.mutation_kind;

    if from_callable {
        // `calliter_reduce`: `(iter, (callable, sentinel))` until the sentinel
        // (or a `StopIteration`) retires the callable pair.
        if exhausted {
            return reduce_pair(iter_fn, vec![value::tuple_new(Vec::new())], None);
        }
        let args = value::as_tuple(target)
            .map(|items| items.to_vec())
            .unwrap_or_default();
        return reduce_pair(iter_fn, args, None);
    }
    if mutation_kind == TRACK_RANGE_REVERSED {
        if let Some(bounds) = value::range_bounds(state_slot(target, 0)) {
            let reversed = reversed_bounds(&bounds);
            return reduce_range(iter_fn, &reversed, index);
        }
    }
    if let Some(bounds) = value::range_bounds(target) {
        return reduce_range(iter_fn, &bounds, index);
    }
    if mutation_kind == TRACK_LIST_REVERSED {
        if exhausted {
            return reduce_pair(reversed_fn, vec![value::list_new(Vec::new())], None);
        }
        return reduce_pair(reversed_fn, vec![target], Some(index));
    }
    if exhausted {
        // The sequence iterator's `it_seq` is gone. A list names an empty
        // list, a string an empty string, every other kind the empty tuple
        // (CPython's `iter(())`).
        let empty = if value::as_list(target).is_some() {
            value::list_new(Vec::new())
        } else if value::as_str(target).is_some() {
            value::str_alloc(String::new())
        } else {
            value::tuple_new(Vec::new())
        };
        return reduce_pair(iter_fn, vec![empty], None);
    }
    // `(iter, (target,), index)`; `iter(target)` rebuilds the iterator and
    // `__setstate__` restores the position.
    reduce_pair(iter_fn, vec![target], Some(index))
}

/// The range CPython's `reversed(range)` iterator walks:
/// `range(start + (len-1)*step, start - step, -step)`.
fn reversed_bounds(bounds: &value::RangeBounds) -> value::RangeBounds {
    let length = bounds.length();
    let step = bounds.step();
    let start = bounds.start() + (&length - BigInt::from(1)) * &step;
    let stop = bounds.start() - &step;
    value::RangeBounds::new(start, stop, -step)
}

/// `rangeiter_reduce`/`longrangeiter_reduce`: `(iter, (range,), None)` where
/// the range starts at the iterator's current member and has one member per
/// remaining step.
fn reduce_range(iter_fn: i64, bounds: &value::RangeBounds, index: u128) -> i64 {
    let length = bounds.length();
    let index = BigInt::from(index).min(length.clone());
    let step = bounds.step();
    let current = bounds.start() + &index * &step;
    let remaining = &length - &index;
    let stop = &current + remaining * &step;
    let range = value::range_new_bounds(value::RangeBounds::new(current, stop, step));
    let roots = crate::heap::root_values(&[range]);
    let arg_tuple = value::tuple_new(vec![range]);
    let args_roots = crate::heap::root_values(&[arg_tuple]);
    // CPython's `range_iterator.__reduce__` is `(iter, (rebased_range,), None)`:
    // the rebound range carries the position, so the index slot is `None`.
    let result = value::tuple_new(vec![iter_fn, arg_tuple, value::NONE]);
    crate::heap::release_roots(args_roots);
    crate::heap::release_roots(roots);
    result
}

/// Builds `(callee, args)` or `(callee, args, index)` while keeping every
/// freshly built element visible to the collector.
fn reduce_pair(callee: i64, args: Vec<i64>, index: Option<u128>) -> i64 {
    let index_value = index.map(|index| match i64::try_from(index) {
        Ok(index) => crate::ops::int_result(index),
        Err(_) => value::bigint_new(BigInt::from(index)),
    });
    let index_roots = index_value.map(|index| crate::heap::root_values(&[index]));
    let args_roots = crate::heap::root_values(&args);
    let arg_tuple = value::tuple_new(args);
    let tuple_roots = crate::heap::root_values(&[arg_tuple]);
    let result = match index_value {
        Some(index) => value::tuple_new(vec![callee, arg_tuple, index]),
        None => value::tuple_new(vec![callee, arg_tuple]),
    };
    crate::heap::release_roots(tuple_roots);
    crate::heap::release_roots(args_roots);
    if let Some(roots) = index_roots {
        crate::heap::release_roots(roots);
    }
    result
}

/// Iterator over a deque; `reversed` walks it backwards. The target is the
/// deque itself so every step can compare the deque's mutation version
/// (`collections::deque_iter_version`), and `expected_len` stores that
/// version rather than a length.
pub(crate) fn iter_new_deque(deque: i64, reversed: bool) -> i64 {
    let kind = if reversed {
        TRACK_DEQUE_REVERSED
    } else {
        TRACK_DEQUE
    };
    let iterator = value::iter_new(deque);
    if let Some(state) = value::iter_state_mut(iterator) {
        state.mutation_kind = kind;
        state.expected_len = crate::modules::collections::deque_iter_version(deque);
    }
    iterator
}

/// The error a tracked iterator raises once its container's size changed.
fn mutation_error(kind: usize) -> i64 {
    let message = match kind {
        TRACK_SET => "Set changed size during iteration",
        TRACK_DEQUE | TRACK_DEQUE_REVERSED => "deque mutated during iteration",
        // `defaultdict` and the dict views use the dict message.
        _ => "dictionary changed size during iteration",
    };
    exc::raise_with_message(crate::exc::RUNTIME_ERROR, message)
}

/// Remaining items an ordinary runtime iterator will yield, when its target
/// exposes a stable length. This powers `operator.length_hint`,
/// `list_iterator.__length_hint__` and the pre-allocation hints CPython gives
/// `list()`/`tuple()`.
///
/// Callable iterators, exhausted iterators and targets without a known length
/// return `None`.
pub(crate) fn length_hint(iter: i64) -> Option<usize> {
    let state = value::as_iter(iter)?;
    if state.from_callable || state.from_filter {
        return None;
    }
    if state.exhausted {
        return Some(0);
    }
    // The legacy sequence iterator reports `len(sequence) - index` when the
    // sequence has a `__len__`, and the NotImplemented fallback otherwise
    // (CPython's `iter_len`).
    if state.mutation_kind == TRACK_SEQUENCE {
        let class = value::as_instance(state.target)?.class;
        value::class_lookup(class, "__len__")?;
        let len = crate::core::builtins::len(state.target);
        if exc::pending() {
            exc::clear();
            return None;
        }
        let len = value::as_integer(len).unwrap_or(0).max(0) as usize;
        let index = usize::try_from(state.index).unwrap_or(usize::MAX);
        return Some(len.saturating_sub(index));
    }
    // A reversed range iterator reports the exact number of members it has
    // left; the count may exceed `i64::MAX` for `range(i64::MIN, i64::MAX)`,
    // and the caller turns it into a (heap) integer.
    if state.mutation_kind == TRACK_RANGE_REVERSED {
        let bounds = value::range_bounds(state_slot(state.target, 0))?;
        let length = value::range_walk_len(&bounds);
        let remaining = length.saturating_sub(state.index);
        return Some(usize::try_from(remaining).unwrap_or(usize::MAX));
    }
    // `reversed(sequence)` mirrors CPython's `reversed_len`: it asks the
    // sequence for its length again, so a failing `__len__` surfaces from
    // `__length_hint__` instead of being hidden.
    if state.mutation_kind == TRACK_REVERSED_SEQUENCE {
        let total = value::as_integer(state_slot(state.target, 1)).unwrap_or(0) as u128;
        if state.index >= total {
            return Some(0);
        }
        let length = crate::core::builtins::len(state_slot(state.target, 0));
        if exc::pending() {
            return None;
        }
        let seqsize = usize::try_from(value::as_integer(length)?).unwrap_or(usize::MAX);
        let position = state.index + 1;
        return Some(if (seqsize as u128) < position {
            0
        } else {
            position as usize
        });
    }
    // Every other lazy combinator has no length hint.
    if state.mutation_kind > TRACK_SEQUENCE {
        return None;
    }
    // Deque iterators store the creation version in `expected_len`; while the
    // version is unchanged, the live payload length minus the number of
    // yielded items is the exact remaining count.
    if state.mutation_kind == TRACK_DEQUE || state.mutation_kind == TRACK_DEQUE_REVERSED {
        let index = usize::try_from(state.index).unwrap_or(usize::MAX);
        return Some(crate::modules::collections::deque_iter_remaining(
            state.target,
            state.expected_len,
            index,
        ));
    }
    // A tracked iterator whose container changed is no longer usable;
    // CPython's `__length_hint__` raises, but reporting zero keeps the size
    // observable after the mutation error already surfaced from `next`.
    if tracked_mutated(state.mutation_kind, state.target, state.expected_len) {
        return Some(0);
    }
    if state.mutation_kind == TRACK_LIST_REVERSED {
        let index = usize::try_from(state.index).unwrap_or(usize::MAX);
        let remaining = state.expected_len.saturating_sub(index);
        let live = value::as_list(state.target).map_or(0, |items| items.len());
        return Some(if live < remaining { 0 } else { remaining });
    }
    let target = state.target;
    let len = if let Some(items) = value::as_list(target) {
        items.len()
    } else if let Some(items) = value::as_tuple(target) {
        items.len()
    } else if let Some(len) = value::str_len(target) {
        len
    } else if let Some(bytes) = value::as_bytes(target) {
        bytes.len()
    } else if let Some(view) = value::as_memoryview(target) {
        view.len()
    } else if let Some(view) = value::as_dict_view(target) {
        crate::core::container::dict_view_len(view)
    } else if let Some(dict) = value::dict_data(target) {
        dict.len()
    } else if let Some((pairs, _)) = value::as_defaultdict(target) {
        pairs.len()
    } else if let Some(data) = value::set_data(target) {
        data.len()
    } else if let Some(pairs) = value::as_namespace(target) {
        pairs.len()
    } else {
        let bounds = value::range_bounds(target)?;
        // Forward range iterators report the remaining count exactly; it may
        // exceed `i64::MAX` for `range(i64::MIN, i64::MAX)` and is unbounded
        // for a big range.
        usize::try_from(value::range_walk_len(&bounds)).unwrap_or(usize::MAX)
    };
    let index = usize::try_from(state.index).unwrap_or(usize::MAX);
    Some(len.saturating_sub(index))
}

/// `iter(callable, sentinel)`: an iterator that calls `callable()` on every
/// step and stops when the result equals `sentinel` (`==`).
///
/// The callable is validated eagerly, as in CPython; the first call happens
/// on the first `next`.
pub(crate) fn iter_callable(callable: i64, sentinel: i64) -> i64 {
    if !is_callable(callable) {
        return exc::raise_with_message(TYPE_ERROR, "iter(v, w): v must be callable");
    }
    value::iter_callable_new(callable, sentinel)
}

/// Whether `builtins::call` can invoke `v`: a function value, an extension
/// function, a class constructor, or an instance with `__call__`.
fn is_callable(v: i64) -> bool {
    value::as_function(v).is_some()
        || value::as_class(v).is_some()
        || value::as_ext_function(v).is_some()
        || crate::modules::extension::ext_object_is_callable(v)
        || value::as_instance(v)
            .map(|instance| value::class_lookup(instance.class, "__call__").is_some())
            .unwrap_or(false)
}

/// One step of a non-native instance's `__next__`.
enum InstanceStep {
    /// The method produced a value.
    Item(i64),
    /// The method raised `StopIteration`, which is left pending so callers can
    /// propagate the original exception or clear it for a default.
    Exhausted,
    /// The method raised another exception, which is pending.
    Failed,
}

/// Steps a non-native instance whose class provides `__next__`.
///
/// Returns `None` when `obj` is not an instance or its class supplies no
/// callable `__next__`; callers then report the ordinary "not an iterator"
/// error. The method is invoked with the receiver bound, exactly like a
/// method call.
fn instance_next(obj: i64) -> Option<InstanceStep> {
    let class = value::as_instance(obj)?.class;
    let function = match value::class_lookup(class, "__next__")? {
        value::ClassEntry::Method(hydro_ir::MethodKind::Normal, function) => function,
        // A runtime class assignment (`C.__next__ = fn`) lands in the class
        // overlay; CPython binds it like a class-body function.
        value::ClassEntry::Attr(function) if value::as_function(function).is_some() => function,
        _ => return None,
    };
    // Native methods carry parameter metadata and a uniform full-argv
    // trampoline, so bind them through the shared method binder like the
    // `__iter__` path below. User functions take the receiver as their only
    // positional argument.
    let item = if !value::function_signature(function).is_empty()
        && value::function_full_entry(function) != 0
    {
        crate::core::methods::call_user_method(
            obj,
            class,
            hydro_ir::MethodKind::Normal,
            function,
            "__next__",
            &[],
            &[],
        )
    } else {
        let arguments = [obj];
        crate::core::builtins::call(function, 1, arguments.as_ptr())
    };
    if exc::pending() {
        return Some(if exc::pending_tag() == exc::STOP_ITERATION as i64 {
            InstanceStep::Exhausted
        } else {
            InstanceStep::Failed
        });
    }
    Some(InstanceStep::Item(item))
}

/// The callable bound to `class.__getitem__`, if the type supplies Python's
/// sequence-protocol slot.
fn sequence_getitem(class: i64) -> Option<i64> {
    match value::class_lookup(class, "__getitem__")? {
        value::ClassEntry::Method(hydro_ir::MethodKind::Normal, function) => Some(function),
        // A runtime class assignment (`C.__getitem__ = fn`) binds like a
        // class-body function, exactly as for `__next__` above.
        value::ClassEntry::Attr(function) if value::as_function(function).is_some() => {
            Some(function)
        }
        _ => None,
    }
}

/// One step of the sequence protocol: `obj.__getitem__(index)`.
///
/// Older-style iterables implement neither `__iter__` nor `__next__` and are
/// walked with `0, 1, ...` until `__getitem__` raises `IndexError` (which ends
/// iteration). Any other exception propagates. Returns `None` when `obj` is not
/// an instance or its type supplies no callable `__getitem__`.
fn instance_getitem(obj: i64, index: usize) -> Option<InstanceStep> {
    let class = value::as_instance(obj)?.class;
    let function = sequence_getitem(class)?;
    let position = crate::ops::int_result(index as i64);
    let item = if !value::function_signature(function).is_empty()
        && value::function_full_entry(function) != 0
    {
        crate::core::methods::call_user_method(
            obj,
            class,
            hydro_ir::MethodKind::Normal,
            function,
            "__getitem__",
            &[position],
            &[],
        )
    } else {
        let arguments = [obj, position];
        crate::core::builtins::call(function, 2, arguments.as_ptr())
    };
    if exc::pending() {
        return Some(if exc::pending_tag() == INDEX_ERROR as i64 {
            InstanceStep::Exhausted
        } else {
            InstanceStep::Failed
        });
    }
    Some(InstanceStep::Item(item))
}

/// `next(obj[, default])`: advances an iterator or generator by one step.
///
/// Returns the element. At the end, raises `StopIteration` when no default was
/// given and returns the default otherwise. An exception raised inside a
/// generator propagates unchanged: it leaves a pending exception, which takes
/// precedence over the exhausted/default path.
///
/// A non-native instance is accepted when its class provides `__next__`
/// (CPython reads the type's iterator-next slot, so `next()` does not require
/// one of Hydro's native iterator wrappers).
#[inline(always)]
pub(crate) fn next_value(obj: i64, default: i64, has_default: bool) -> i64 {
    let Some(ptr) = crate::fiber::generator_ptr(obj) else {
        return next_value_non_generator(obj, default, has_default);
    };
    let mut out: i64 = value::NONE;
    // SAFETY: `generator_ptr` returned a live fiber payload.
    let produced = unsafe { generator_step_raw(ptr, &mut out) } == 1;
    if produced {
        return out;
    }
    // A pending exception (from the generator body) is the result; it must
    // not be swallowed by a default.
    if exc::pending() {
        return value::NONE;
    }
    // Exhaustion consumes the generator's return value: CPython raises
    // `StopIteration(value)` only on the call that observes completion, and
    // later calls on the now-cleared frame report a bare `StopIteration`.
    // SAFETY: the fiber payload is still live for this call.
    let result = unsafe { std::mem::replace(&mut (*ptr).result, value::NONE) };
    if has_default {
        return default;
    }
    exc::raise_stop_iteration(result)
}

/// `hydro_next_checked`: like [`next_value`], but returns the in-band
/// [`crate::fiber::YIELD_ERROR`] sentinel whenever a pending exception was
/// raised or preserved, so generated callers do not need a separate
/// `hydro_exc_pending` call on success.
#[inline(always)]
pub(crate) fn next_checked(obj: i64, default: i64, has_default: bool) -> i64 {
    let Some(ptr) = crate::fiber::generator_ptr(obj) else {
        let result = next_value_non_generator(obj, default, has_default);
        if exc::pending() {
            return crate::fiber::YIELD_ERROR;
        }
        return result;
    };
    let mut out: i64 = value::NONE;
    // SAFETY: `generator_ptr` returned a live fiber payload.
    let produced = unsafe { generator_step_raw(ptr, &mut out) } == 1;
    if produced {
        // The generator fast path leaves no pending exception on success;
        // avoid the thread-local pending read that generated code used to do.
        return out;
    }
    // A pending exception (from the generator body or a refused resume) is
    // the result; it must not be swallowed by a default.
    if exc::pending() {
        return crate::fiber::YIELD_ERROR;
    }
    // Consume the return value after delivering it once, matching `next()`.
    // SAFETY: the fiber payload is still live for this call.
    let result = unsafe { std::mem::replace(&mut (*ptr).result, value::NONE) };
    if has_default {
        return default;
    }
    exc::raise_stop_iteration(result);
    crate::fiber::YIELD_ERROR
}

#[inline(never)]
fn next_value_non_generator(obj: i64, default: i64, has_default: bool) -> i64 {
    if value::as_iter(obj).is_none() {
        if let Some(step) = instance_next(obj) {
            return match step {
                InstanceStep::Item(item) => item,
                // CPython's `next(obj, default)` swallows only StopIteration;
                // without a default the original exception propagates.
                InstanceStep::Exhausted if has_default => {
                    exc::clear();
                    default
                }
                InstanceStep::Exhausted | InstanceStep::Failed => value::NONE,
            };
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not an iterator", value::type_name(obj)),
        );
    }
    let mut out: i64 = value::NONE;
    // `generator_ptr` already rejected generators, so the private
    // non-generator step avoids a duplicate header lookup.
    let produced = iter_next_non_generator(obj, &mut out) == 1;
    if produced {
        return out;
    }
    // A pending exception (from the iterator itself) is the result; it must
    // not be swallowed by a default.
    if exc::pending() {
        return value::NONE;
    }
    if has_default {
        default
    } else {
        exc::raise_with_message(exc::STOP_ITERATION, "")
    }
}

/// Whether stepping the native iterator `source` yields items already owned
/// (and therefore traced) by its target container.
///
/// Only an untracked iterator over an exact `list`/`tuple` qualifies: the
/// target is reachable through the iterator's traced state, so every yielded
/// element stays reachable while that iterator is live and a caller such as
/// the `enumerate` fast path can keep an item live across a tuple allocation
/// without adding a scoped root. Every other source (fresh strings, user
/// iterators, generators, combinators, dict/set/deque wrappers, ...) reports
/// `false` so callers root their yielded item as usual.
pub(crate) fn iter_source_owns_items(source: i64) -> bool {
    let Some(state) = value::as_iter(source) else {
        return false;
    };
    if state.from_callable
        || state.from_filter
        || state.mutation_kind != 0
        || state.dict_len != usize::MAX
        || state.exhausted
    {
        return false;
    }
    let target = state.target;
    if !value::is_heap(target) {
        return false;
    }
    // SAFETY: heap tag checked; target is owned by the reachable source
    // iterator.
    matches!(
        unsafe { value::as_obj(target) }.map(|obj| obj.kind),
        Some(value::KIND_LIST | value::KIND_TUPLE)
    )
}

/// `hydro_iter_next`: writes the next element to `out` and returns `1`, or
/// returns `0` at the end (no pending exception). A non-native instance whose
/// class defines `__next__` is stepped through that method, like `next()`.
/// An invalid iterator or a `NULL` out-pointer raises `TypeError` and
/// returns `0`.
#[inline(always)]
pub(crate) fn iter_next_fast(iter: i64, out: *mut i64) -> i64 {
    if out.is_null() {
        exc::raise_with_message(TYPE_ERROR, "iteration output pointer is NULL");
        return 0;
    }
    // Plain generators drive directly from their payload; one header check
    // avoids the generic iterator/instance lookup chain on `for x in gen`.
    if let Some(ptr) = crate::fiber::generator_ptr(iter) {
        // SAFETY: `generator_ptr` returned a live fiber and `out` is non-null.
        return unsafe { generator_next_consumed(ptr, out) };
    }
    iter_next_non_generator(iter, out)
}

#[inline]
pub(crate) fn iter_next(iter: i64, out: *mut i64) -> i64 {
    iter_next_fast(iter, out)
}

#[inline(never)]
pub(crate) fn iter_next_non_generator(iter: i64, out: *mut i64) -> i64 {
    // One object-header lookup covers both the fast field reads and the
    // hot-path updates below. The slow branches copy what they need before
    // calling user code and return immediately, so no borrow spans a switch.
    let Some(state) = native_iter_state_mut(iter) else {
        if let Some(ptr) = crate::fiber::generator_ptr(iter) {
            // SAFETY: `generator_ptr` returned a live fiber.
            return unsafe { generator_next_consumed(ptr, out) };
        }
        // Exact native `enumerate` instances are stepped here without the
        // generic `__next__` method lookup and binder; user subclasses and
        // every other instance fall through unchanged so overrides and the
        // generic `__next__` protocol keep their semantics.
        // SAFETY: `out` was checked non-null at entry.
        if let Some(produced) = unsafe { value::enumerate_fast_next(iter, out) } {
            return produced;
        }
        // `iter()` returns a self-iterating user object unchanged, so the
        // native ABI can receive a plain instance whose class defines
        // `__next__`.
        if let Some(step) = instance_next(iter) {
            return match step {
                InstanceStep::Item(item) => {
                    // SAFETY: `out` is non-null (checked above).
                    unsafe { *out = item };
                    1
                }
                // The ABI reports exhaustion as `0` with no pending
                // exception; `__next__`'s StopIteration is the signal.
                InstanceStep::Exhausted => {
                    exc::clear();
                    0
                }
                InstanceStep::Failed => 0,
            };
        }
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not an iterator", value::type_name(iter)),
        );
        return 0;
    };
    let target = state.target;
    if state.from_callable {
        return callable_next(iter, target, state.exhausted, out);
    }
    if state.from_filter {
        return filter_next(iter, target, out);
    }
    // Legacy sequence iterators and the lazy combinators share one stepping
    // entry point; both own their state and run user code, so no iterator
    // borrow is held across the step.
    let mutation_kind = state.mutation_kind;
    if mutation_kind >= TRACK_SEQUENCE {
        return native_next(iter, mutation_kind, target, state.exhausted, out);
    }
    // Fast dispatch for ordinary untracked iterator targets by their exact
    // object kind: list, tuple, range and file iterations each cost one
    // header check instead of a cascade through every container accessor.
    // Container-subclass instances fall through to the generic cascade below.
    if mutation_kind == 0 && state.dict_len == usize::MAX {
        // SAFETY: `as_obj` validates the heap tag; the target is rooted by the
        // iterator while the step runs.
        if let Some(obj) = unsafe { value::as_obj(target) } {
            match obj.kind {
                value::KIND_LIST | value::KIND_TUPLE => {
                    if state.exhausted {
                        return 0;
                    }
                    // SAFETY: the allocator installed a `Vec<i64>` payload for
                    // both list and tuple objects.
                    let items = unsafe { (*(obj.data as *const Vec<i64>)).as_slice() };
                    let position = usize::try_from(state.index).unwrap_or(usize::MAX);
                    return match items.get(position).copied() {
                        Some(item) => {
                            state.index += 1;
                            // SAFETY: `out` is non-null (checked above).
                            unsafe { *out = item };
                            1
                        }
                        None => {
                            state.exhausted = true;
                            0
                        }
                    };
                }
                value::KIND_RANGE => {
                    if state.exhausted {
                        return 0;
                    }
                    if let Some((start, stop, step)) = value::as_range(target) {
                        let position = usize::try_from(state.index).unwrap_or(usize::MAX);
                        return match value::range_item(start, stop, step, position) {
                            Some(raw) => {
                                state.index += 1;
                                // SAFETY: `out` is non-null (checked above).
                                unsafe { *out = crate::ops::int_result(raw) };
                                1
                            }
                            None => {
                                state.exhausted = true;
                                0
                            }
                        };
                    }
                    // A big range falls through to the exact bound path.
                }
                value::KIND_FILE => {
                    if state.exhausted {
                        return 0;
                    }
                    // SAFETY: the allocator installed a `FileState` payload
                    // for `KIND_FILE`.
                    let file = unsafe { &*(obj.data as *const value::FileState) };
                    return match file.readline_value(None) {
                        Ok(Some(item)) => {
                            state.index += 1;
                            // SAFETY: `out` is non-null (checked above).
                            unsafe { *out = item };
                            1
                        }
                        Ok(None) => {
                            state.exhausted = true;
                            0
                        }
                        Err(error) => {
                            value::raise_file_error(error);
                            0
                        }
                    };
                }
                // A generator target runs user code on resume, so the
                // borrow ends here and the switch happens without it.
                value::KIND_FIBER => {
                    if let Some(ptr) = crate::fiber::fiber_ptr(target) {
                        // SAFETY: `fiber_ptr` returned a live fiber payload and
                        // `out` is non-null (checked by the caller).
                        return unsafe { generator_next_consumed(ptr, out) };
                    }
                }
                _ => {}
            }
        }
    }
    // A generator target runs user code on resume, so no iterator borrow is
    // held across the switch.
    if let Some(ptr) = crate::fiber::fiber_ptr(target) {
        // SAFETY: `fiber_ptr` returned a live fiber payload; `state` is no
        // longer borrowed after this point.
        return unsafe { generator_next_consumed(ptr, out) };
    }
    if state.exhausted {
        return 0;
    }
    // Deque iterators walk the native payload directly, checking the
    // mutation version and current position in one state lookup.
    if mutation_kind == TRACK_DEQUE || mutation_kind == TRACK_DEQUE_REVERSED {
        let index = usize::try_from(state.index).unwrap_or(usize::MAX);
        match crate::modules::collections::deque_iter_step(
            target,
            index,
            mutation_kind == TRACK_DEQUE_REVERSED,
            state.expected_len,
        ) {
            crate::modules::collections::DequeIterStep::Item(item) => {
                state.index += 1;
                // SAFETY: `out` is non-null (checked above).
                unsafe { *out = item };
                return 1;
            }
            crate::modules::collections::DequeIterStep::Done => {
                state.exhausted = true;
                return 0;
            }
            crate::modules::collections::DequeIterStep::Mutated => {
                state.exhausted = true;
                mutation_error(mutation_kind);
                return 0;
            }
        }
    }
    // A temporarily-immutable container (dict, set) reports a mutation as
    // `RuntimeError` instead of yielding from a shifted sequence. Dicts and
    // sets currently compare only their length; deques were handled above.
    if tracked_mutated(state.mutation_kind, target, state.expected_len) {
        let kind = state.mutation_kind;
        state.exhausted = true;
        // The ABI reports exhaustion as 0; the mutation is communicated
        // through the pending `RuntimeError`, not through the return value.
        mutation_error(kind);
        return 0;
    }
    // Snapshot copies first so the mutation checks (which borrow the target)
    // do not conflict with the `state` borrow. `dict_len == usize::MAX` marks
    // a target that is not a dict-like; only those iterators are checked.
    let dict_len = state.dict_len;
    let dict_epoch = state.dict_epoch;
    if dict_len != usize::MAX {
        match crate::core::container::dict_like_len(target) {
            Some(len) if len != dict_len => {
                exc::raise_with_message(
                    exc::RUNTIME_ERROR,
                    "dictionary changed size during iteration",
                );
                state.exhausted = true;
                return 0;
            }
            _ => {}
        }
        if dict_epoch != 0 && crate::core::container::dict_like_epoch(target) != Some(dict_epoch) {
            exc::raise_with_message(
                exc::RUNTIME_ERROR,
                "dictionary keys changed during iteration",
            );
            state.exhausted = true;
            return 0;
        }
    }
    // Read from the target before updating the index so a failed step never
    // advances the iterator. Files and CSV readers keep their own cursor in
    // the target; that cursor advances with each yielded line/row. A position
    // beyond `usize` can only belong to a range iterator, which has its own
    // exact path below.
    let index = usize::try_from(state.index).unwrap_or(usize::MAX);
    let next = if state.mutation_kind == TRACK_LIST_REVERSED {
        state
            .expected_len
            .checked_sub(index.saturating_add(1))
            .and_then(|position| value::as_list(target).and_then(|items| items.get(position)))
            .copied()
    } else if let Some(items) = value::as_list(target) {
        items.get(index).copied()
    } else if let Some((start, stop, step)) = value::as_range(target) {
        // A member may lie outside the tagged-integer range (`i64` bounds are
        // stored exactly), so promote it instead of ending the iteration.
        value::range_item(start, stop, step, index).map(crate::ops::int_result)
    } else if let Some(s) = value::as_str_data(target) {
        s.char_at(index).map(value::str_char_value)
    } else if let Some(view) = value::as_memoryview(target) {
        if view.released {
            exc::raise_with_message(exc::VALUE_ERROR, value::MEMORYVIEW_RELEASED);
            return 0;
        }
        match value::memoryview_get(view, index) {
            Ok(item) => Some(item),
            Err(value::MEMORYVIEW_OUT_OF_RANGE) => None,
            Err(message) => {
                exc::raise_with_message(exc::VALUE_ERROR, message);
                return 0;
            }
        }
    } else if let Some(view) = value::as_dict_view(target) {
        let pairs: Vec<(i64, i64)> = value::as_dict(view.dict)
            .map(|pairs| pairs.to_vec())
            .unwrap_or_default();
        match pairs.get(index) {
            Some(&(key, value)) => match view.kind {
                value::DictViewKind::Keys => Some(key),
                value::DictViewKind::Values => Some(value),
                // A fresh tuple per step, like CPython's live items view.
                value::DictViewKind::Items => Some(value::tuple_new(vec![key, value])),
            },
            None => None,
        }
    } else if let Some(bytes) = value::as_bytes(target) {
        // Iterating bytes yields each byte as an integer in `0..=255`
        // (a `bytearray` is accepted through the same bytes-like accessor).
        bytes
            .get(index)
            .map(|byte| crate::ops::int_result(*byte as i64))
    } else if let Some(pairs) = value::as_namespace(target) {
        // A native namespace iterates its attribute names (its `__dict__`
        // keys), like `vars(namespace)`.
        pairs
            .get(index)
            .map(|(name, _)| value::str_alloc(name.clone()))
    } else if let Some(pairs) = value::as_dict(target) {
        pairs.get(index).map(|(key, _)| *key)
    } else if let Some((pairs, _)) = value::as_defaultdict(target) {
        pairs.get(index).map(|(key, _)| *key)
    } else if let Some(items) = value::as_tuple(target) {
        items.get(index).copied()
    } else if let Some(items) = value::as_set(target) {
        items.get(index).copied()
    } else if let Some(bounds) = value::range_bounds(target) {
        // Arbitrary-precision bounds: the position may exceed `usize`, so the
        // member is evaluated exactly (a big range can also be very long).
        value::range_member_at(&bounds, state.index)
    } else if let Some(file) = value::as_file(target) {
        // `for line in f` yields each line including its trailing newline:
        // `bytes` for a binary file, `str` for a text file.
        match file.readline_value(None) {
            Ok(Some(value)) => Some(value),
            Ok(None) => None,
            Err(error) => {
                value::raise_file_error(error);
                return 0;
            }
        }
    } else if let Some(stream) = value::as_std_stream(target) {
        // `for line in sys.stdin` yields one line per step, including its
        // trailing newline, through the live descriptor rather than a
        // snapshot. The output streams are not readable, so stepping them
        // raises CPython's `io.UnsupportedOperation` (`OSError`).
        if stream.fd() != 0 {
            exc::raise_with_message(exc::OS_ERROR, "not readable");
            return 0;
        }
        match read_stdin_line() {
            Ok(Some(line)) => Some(value::str_alloc(line)),
            Ok(None) => None,
            Err(error) => {
                exc::raise_with_message(exc::OS_ERROR, &format!("readline: {error}"));
                return 0;
            }
        }
    } else if value::as_csv_reader(target).is_some() {
        // The snapshot is native; a fresh list/dict is built per yielded row.
        crate::csv::reader_item(target)
    } else if let Some(template) = value::as_template(target) {
        // A template iterates its literal parts and interpolations in source
        // order, skipping empty literal parts (CPython's template iterator).
        usize::try_from(state.index)
            .ok()
            .and_then(|index| crate::core::template::template_item(template, index))
    } else if value::as_instance(target).is_some() {
        // A wrapper around a user iterator delegates to its `__next__`, with
        // the same exhaustion/exception rules as the direct instance path. A
        // type without `__next__` but with `__getitem__` follows Python's
        // sequence protocol instead, stepping `target[index]` until
        // `IndexError`.
        // `__next__`/`__getitem__` run user code, so read the position
        // first and hold no iterator borrow across the call.
        let index = state.index;
        if let Some(step) = instance_next(target) {
            return match step {
                InstanceStep::Item(item) => {
                    // SAFETY: the caller supplied a writable `i64` slot.
                    unsafe { *out = item };
                    1
                }
                InstanceStep::Exhausted => {
                    exc::clear();
                    0
                }
                InstanceStep::Failed => 0,
            };
        }
        let position = usize::try_from(index).unwrap_or(usize::MAX);
        let Some(step) = instance_getitem(target, position) else {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("'{}' object is not iterable", iterable_type_name(target)),
            );
            return 0;
        };
        return match step {
            InstanceStep::Item(item) => {
                // `__getitem__` runs user code, so no iterator borrow is held
                // across it; reacquire the state only to advance the index.
                if let Some(state) = value::iter_state_mut(iter) {
                    state.index = index + 1;
                }
                // SAFETY: the caller supplied a writable `i64` slot.
                unsafe { *out = item };
                1
            }
            InstanceStep::Exhausted => {
                exc::clear();
                0
            }
            InstanceStep::Failed => 0,
        };
    } else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not iterable", iterable_type_name(target)),
        );
        return 0;
    };

    match next {
        Some(item) => {
            state.index += 1;
            // SAFETY: the caller supplied a writable `i64` slot (checked
            // above), as required by the ABI.
            unsafe { *out = item };
            1
        }
        None => {
            // CPython's sequence iterators drop their reference once a step
            // runs past the end, so a later growth of the container does not
            // revive them (`test_iterlen.TestList.test_mutation`).
            state.exhausted = true;
            0
        }
    }
}

/// `hydro_iter_next_unpack`: steps `iterator` and unpacks its next item into
/// `count` slots at `out`, all-or-nothing. Returns `1` with every slot written
/// on success, or `0` on exhaustion or a pending exception.
///
/// A native `zip` iterator whose source count matches `count` is stepped
/// directly into local slots, avoiding the intermediate row tuple while
/// preserving every non-strict/strict and exception rule of [`zip_step`].
/// Every other iterator or item goes through the ordinary step and the
/// authoritative [`crate::core::container::unpack_seq`] semantics.
pub(crate) fn iter_next_unpack(iterator: i64, out: *mut i64, count: usize) -> i64 {
    if count > isize::MAX as usize / std::mem::size_of::<i64>() {
        exc::raise_with_message(TYPE_ERROR, "unpacking has too many targets");
        return 0;
    }
    if count > 0 && out.is_null() {
        exc::raise_with_message(TYPE_ERROR, "iteration output pointer is NULL");
        return 0;
    }

    // Try the allocation-free `zip` fast path. The iterator, its state list
    // and the source list are all private and immutable after creation, so
    // the source slice can be read in place (rooted through `iterator`) with
    // no per-row snapshot or vector clone.
    let Some(state) = native_iter_state(iterator) else {
        return iter_next_unpack_generic(iterator, out, count);
    };
    if state.from_callable || state.from_filter || state.mutation_kind != TRACK_ZIP {
        return iter_next_unpack_generic(iterator, out, count);
    }
    if state.exhausted {
        return 0;
    }
    let target = state.target;
    // The iterator's state list and the source list inside it are created as
    // exact lists and never replaced, so read them without the generic
    // subclass fallbacks; anything else uses the generic path below.
    let Some(slots) = exact_list_slice(target) else {
        return iter_next_unpack_generic(iterator, out, count);
    };
    let iterators = slots.first().copied().unwrap_or(value::NONE);
    let strict = slots.get(1).copied() == Some(value::TRUE);
    let Some(sources) = exact_list_slice(iterators) else {
        return iter_next_unpack_generic(iterator, out, count);
    };
    if sources.len() != count {
        return iter_next_unpack_generic(iterator, out, count);
    }
    if count == 2 && !strict && try_unpack_zip_pair(iterator, sources[0], sources[1], out) {
        return 1;
    }
    iter_next_unpack_zip(iterator, sources, strict, out, count)
}

/// Roots `iterator` and every already-produced row value.
#[inline]
fn root_zip_prefix(iterator: i64, values: &[i64]) -> usize {
    let roots = crate::heap::root_values(std::slice::from_ref(&iterator));
    for &value in values {
        crate::heap::push_scoped_root(value);
    }
    roots
}

/// The non-strict two-source `zip` fast path. Every source is preflighted
/// before any state changes, so a source that needs the generic path (or is
/// exhausted) falls back without reproducing partial source advances here;
/// the generic path performs them in its original order.
#[inline]
fn try_unpack_zip_pair(iterator: i64, source_a: i64, source_b: i64, out: *mut i64) -> bool {
    // `zip(it, it)` steps the same iterator twice in order, so the second
    // source must observe the first advance; leave it to the sequential path.
    if source_a == source_b {
        return false;
    }
    let Some((state_a, item_a)) = fast_sequence_ready(source_a) else {
        return false;
    };
    let Some((state_b, item_b)) = fast_sequence_ready(source_b) else {
        return false;
    };
    let Some(state) = native_iter_state_mut(iterator) else {
        return false;
    };
    // Plain list/tuple sources have no user code or allocation, so no roots
    // are needed between the two writes.
    state_a.index += 1;
    state_b.index += 1;
    state.index += 1;
    // SAFETY: `iter_next_unpack` validated `out` is non-null for `count == 2`.
    unsafe {
        *out = item_a;
        *out.add(1) = item_b;
    }
    true
}

/// The `zip` fast path: step each source directly into the caller's slots
/// without allocating a row list or tuple.
#[inline]
fn iter_next_unpack_zip(
    iterator: i64,
    sources: &[i64],
    strict: bool,
    out: *mut i64,
    count: usize,
) -> i64 {
    // `zip()` with no sources yields no rows, matching `zip_step`.
    if sources.is_empty() {
        if let Some(state) = native_iter_state_mut(iterator) {
            state.exhausted = true;
        }
        return 0;
    }
    // Keep the iterator (and through its state list every source iterator)
    // alive while a source step can run user code or allocate. Plain list and
    // tuple source steps have neither effect, so they run without any root
    // bookkeeping; roots are taken lazily on the first generic step or strict
    // probe. Earlier items are rooted before the next source can allocate or
    // collect; the final item goes straight into the caller's slots.
    let mut rooted = false;
    let mut roots = 0usize;
    let mut stack_values = [value::NONE; 8];
    let use_stack = count <= 8;
    let mut heap_values = Vec::new();
    if !use_stack {
        heap_values.reserve_exact(count);
    }
    for (position, &source) in sources.iter().enumerate() {
        let mut item = value::NONE;
        let status = match fast_sequence_step(source, &mut item) {
            Some(status) => status,
            None => {
                if !rooted {
                    let previous = if use_stack {
                        &stack_values[..position]
                    } else {
                        &heap_values[..position]
                    };
                    roots = root_zip_prefix(iterator, previous);
                    rooted = true;
                }
                iter_next(source, &mut item)
            }
        };
        if status == 0 {
            if exc::pending() {
                if rooted {
                    crate::heap::release_roots(roots);
                }
                return 0;
            }
            if strict {
                if !rooted {
                    let previous = if use_stack {
                        &stack_values[..position]
                    } else {
                        &heap_values[..position]
                    };
                    roots = root_zip_prefix(iterator, previous);
                }
                zip_strict_ended(sources, position);
                if exc::pending() {
                    crate::heap::release_roots(roots);
                    return 0;
                }
                if let Some(state) = native_iter_state_mut(iterator) {
                    state.exhausted = true;
                }
                crate::heap::release_roots(roots);
                return 0;
            }
            if let Some(state) = native_iter_state_mut(iterator) {
                state.exhausted = true;
            }
            if rooted {
                crate::heap::release_roots(roots);
            }
            return 0;
        }
        if rooted && position + 1 < count {
            crate::heap::push_scoped_root(item);
        }
        if use_stack {
            stack_values[position] = item;
        } else {
            heap_values.push(item);
        }
    }
    if use_stack {
        write_out_slots(out, &stack_values[..count]);
    } else {
        write_out_slots(out, &heap_values);
    }
    if let Some(state) = native_iter_state_mut(iterator) {
        state.index += 1;
    }
    if rooted {
        crate::heap::release_roots(roots);
    }
    1
}

/// Generic `iter_next_unpack` path for every other iterator or zip arity.
fn iter_next_unpack_generic(iterator: i64, out: *mut i64, count: usize) -> i64 {
    // Root the iterator across the step and unpacking (which may allocate or
    // run user code), and root the produced item before unpacking it.
    let roots = crate::heap::root_values(&[iterator]);
    let mut item = value::NONE;
    if iter_next(iterator, &mut item) == 0 {
        crate::heap::release_roots(roots);
        return 0;
    }
    // Like the codegen wrapper, propagate a pending exception from the step
    // before unpacking so unpacking cannot raise a second exception.
    if exc::pending() {
        crate::heap::release_roots(roots);
        return 0;
    }
    crate::heap::push_scoped_root(item);
    let unpacked = unpack_item_into_slots(item, count, out);
    crate::heap::release_roots(roots);
    if unpacked {
        1
    } else {
        0
    }
}

/// Copies already-unpacked values into the caller's output slots.
fn write_out_slots(out: *mut i64, values: &[i64]) {
    for (position, &item) in values.iter().enumerate() {
        // SAFETY: callers validated `out` is non-null for non-empty writes and
        // holds at least `values.len()` slots.
        unsafe {
            *out.add(position) = item;
        }
    }
}

/// Raises the same unpack length errors as `container::unpack_seq`.
fn check_unpack_length(len: usize, expected: usize) -> bool {
    if len > expected {
        exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!("too many values to unpack (expected {})", expected),
        );
        return false;
    }
    if len < expected {
        exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!(
                "not enough values to unpack (expected {}, got {})",
                expected, len
            ),
        );
        return false;
    }
    true
}

/// Unpacks one `item` yielded by an iterator into `count` slots at `out`.
///
/// Exact list/tuple/str/bytes (and bytearray) values are length-checked and
/// read in place. Every other value goes through `container::unpack_seq` so
/// iterators, generators, custom iterables, memoryviews, native-container
/// subclass instances and non-iterables keep the exact existing unpack
/// behavior, errors and side effects.
fn unpack_item_into_slots(item: i64, count: usize, out: *mut i64) -> bool {
    if exc::pending() {
        return false;
    }
    if value::as_instance(item).is_none()
        && (value::as_list(item).is_some()
            || value::as_tuple(item).is_some()
            || value::as_bytes(item).is_some()
            || value::str_len(item).is_some())
    {
        return write_sequence_out(item, count, out);
    }
    let sequence = crate::core::container::unpack_seq(item, count);
    if exc::pending() {
        return false;
    }
    crate::heap::push_scoped_root(sequence);
    if value::as_instance(sequence).is_some() {
        // A native container subclass owns a payload, but a Python
        // `__getitem__` override still takes precedence for element reads.
        return write_instance_sequence_out(sequence, count, out);
    }
    write_sequence_out(sequence, count, out)
}

/// Writes the first `count` elements of an unpacked sequence to `out`.
fn write_sequence_out(sequence: i64, count: usize, out: *mut i64) -> bool {
    if exc::pending() {
        return false;
    }
    if let Some(items) = value::as_list(sequence) {
        if !check_unpack_length(items.len(), count) {
            return false;
        }
        write_out_slots(out, items);
        return true;
    }
    if let Some(items) = value::as_tuple(sequence) {
        if !check_unpack_length(items.len(), count) {
            return false;
        }
        write_out_slots(out, items);
        return true;
    }
    if let Some(bytes) = value::as_bytes(sequence) {
        if !check_unpack_length(bytes.len(), count) {
            return false;
        }
        for (position, &byte) in bytes.iter().enumerate() {
            // SAFETY: `bytes.len() == count` was just checked, and `out` is
            // non-null whenever `count > 0`.
            unsafe {
                *out.add(position) = crate::ops::int_result(i64::from(byte));
            }
        }
        return true;
    }
    if let Some(len) = value::str_len(sequence) {
        if !check_unpack_length(len, count) {
            return false;
        }
        return write_str_out(sequence, count, out);
    }
    if let Some(view) = value::as_memoryview(sequence) {
        if !check_unpack_length(view.len(), count) {
            return false;
        }
        return write_memoryview_out(view, count, out);
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "cannot unpack non-iterable {} object",
            value::type_name(sequence)
        ),
    );
    false
}

/// Reads `count` elements through the sequence protocol for a native
/// container subclass instance, matching `unpack_seq` followed by subscript
/// reads used by ordinary unpacking.
fn write_instance_sequence_out(sequence: i64, count: usize, out: *mut i64) -> bool {
    if count == 0 {
        return true;
    }
    let roots = crate::heap::root_values(&[]);
    let mut values = Vec::with_capacity(count);
    for position in 0..count {
        // `iter_next_unpack` bounds `count` below the pointer-size limit, so
        // every position fits `i64`.
        let index = crate::ops::int_result(position as i64);
        let index_roots = crate::heap::root_values(std::slice::from_ref(&index));
        let item = crate::core::container::subscript(sequence, index);
        let failed = exc::pending();
        crate::heap::release_roots(index_roots);
        if failed {
            crate::heap::release_roots(roots);
            return false;
        }
        crate::heap::push_scoped_root(item);
        values.push(item);
    }
    write_out_slots(out, &values);
    crate::heap::release_roots(roots);
    true
}

/// Converts `count` string code points into rooted values, then writes them.
fn write_str_out(text: i64, count: usize, out: *mut i64) -> bool {
    if count == 0 {
        return true;
    }
    let roots = crate::heap::root_values(&[]);
    let mut values = Vec::with_capacity(count);
    for position in 0..count {
        let Some(item) = value::str_char_at(text, position) else {
            crate::heap::release_roots(roots);
            exc::raise_with_message(INDEX_ERROR, "string index out of range");
            return false;
        };
        // A non-Latin-1 character allocates a fresh string object, so keep
        // earlier characters rooted across later conversions.
        crate::heap::push_scoped_root(item);
        values.push(item);
    }
    write_out_slots(out, &values);
    crate::heap::release_roots(roots);
    true
}

/// Reads `count` memoryview elements into rooted values, then writes them.
fn write_memoryview_out(view: &value::MemoryViewState, count: usize, out: *mut i64) -> bool {
    if count == 0 {
        return true;
    }
    let roots = crate::heap::root_values(&[]);
    let mut values = Vec::with_capacity(count);
    for position in 0..count {
        match value::memoryview_get(view, position) {
            Ok(item) => {
                crate::heap::push_scoped_root(item);
                values.push(item);
            }
            Err(message) => {
                crate::heap::release_roots(roots);
                crate::core::container::memoryview_error(message);
                return false;
            }
        }
    }
    write_out_slots(out, &values);
    crate::heap::release_roots(roots);
    true
}

/// Steps a callable iterator: calls the zero-argument callable and compares
/// the result with the sentinel (`==`). An equal result (or a previous
/// exhaustion) ends iteration; the callable's own exceptions propagate.
fn callable_next(iter: i64, pair: i64, exhausted: bool, out: *mut i64) -> i64 {
    if exhausted {
        return 0;
    }
    let Some(items) = value::as_tuple(pair) else {
        exc::raise_with_message(TYPE_ERROR, "'iterator' object is not an iterator");
        return 0;
    };
    let (Some(&callable), Some(&sentinel)) = (items.first(), items.get(1)) else {
        exc::raise_with_message(TYPE_ERROR, "'iterator' object is not an iterator");
        return 0;
    };
    // The callable runs user code, which may collect; keep the iterator and
    // both of its values reachable for the duration of the call.
    let roots = crate::heap::root_values(&[iter, pair, callable, sentinel]);
    let result = crate::core::builtins::call(callable, 0, std::ptr::null());
    if exc::pending() {
        let exhausted_by_callable = exc::pending_tag() == exc::STOP_ITERATION as i64;
        if exhausted_by_callable {
            // `calliter_iternext` swallows StopIteration: ending the
            // iteration is the callable's way of saying "no more values".
            exc::clear();
            if let Some(state) = value::iter_state_mut(iter) {
                state.exhausted = true;
            }
        }
        crate::heap::release_roots(roots);
        return 0;
    }
    // gh-101892: the callable may have exhausted this very iterator through a
    // reentrant `list(iterator)`/`next(iterator)` call. CPython observes the
    // cleared `it_sentinel` after the call and stops, discarding the returned
    // value; otherwise the loop would never end when the callable keeps
    // returning a non-sentinel value.
    if value::as_iter(iter).is_none_or(|state| state.exhausted) {
        crate::heap::release_roots(roots);
        return 0;
    }
    let reached_sentinel = crate::container::equals(result, sentinel);
    crate::heap::release_roots(roots);
    if reached_sentinel {
        if let Some(state) = value::iter_state_mut(iter) {
            state.exhausted = true;
        }
        return 0;
    }
    // SAFETY: the caller supplied a writable `i64` slot (checked above).
    unsafe { *out = result };
    1
}

/// Steps a lazy `filter` iterator: advances the source until the predicate is
/// truthy, then yields that item. The predicate call and the source step run
/// with the iterator, its `(predicate, source)` pair and the candidate item
/// rooted, because both may allocate or collect user objects.
fn filter_next(iter: i64, pair: i64, out: *mut i64) -> i64 {
    let Some(items) = value::as_tuple(pair) else {
        exc::raise_with_message(TYPE_ERROR, "'filter' object is not an iterator");
        return 0;
    };
    let (Some(&predicate), Some(&source)) = (items.first(), items.get(1)) else {
        exc::raise_with_message(TYPE_ERROR, "'filter' object is not an iterator");
        return 0;
    };
    loop {
        let roots = crate::heap::root_values(&[iter, pair, predicate, source]);
        let mut item = value::NONE;
        let status = iter_next(source, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return 0;
        }
        if status == 0 {
            crate::heap::release_roots(roots);
            return 0;
        }
        let item_roots = crate::heap::root_values(&[item]);
        let keep = if predicate == value::NONE {
            value::truthy(item)
        } else {
            let verdict = crate::core::builtins::call(predicate, 1, &item);
            if exc::pending() {
                crate::heap::release_roots(item_roots);
                crate::heap::release_roots(roots);
                return 0;
            }
            let verdict_roots = crate::heap::root_values(&[verdict]);
            let keep = value::truthy(verdict);
            crate::heap::release_roots(verdict_roots);
            keep
        };
        crate::heap::release_roots(item_roots);
        crate::heap::release_roots(roots);
        if keep {
            // SAFETY: the caller supplied a writable `i64` slot (checked by
            // `iter_next`).
            unsafe { *out = item };
            return 1;
        }
    }
}

/// Resumes a known generator payload for `for` loops, `next()` and
/// `hydro_next_checked`.
///
/// The yielded value becomes the next element (`1`); exhaustion or a pending
/// exception (`0`, distinguished by the pending slot and the captured error)
/// ends iteration. The done/error/eligibility checks happen once, here, and
/// the lean generator stepper is called directly.
///
/// # Safety
///
/// `ptr` must point at a live fiber payload and `out` must be non-null.
#[inline(always)]
unsafe fn generator_step_raw(ptr: *mut crate::fiber::FiberState, out: *mut i64) -> i64 {
    // SAFETY: caller contract; the fiber payload is live for this call.
    unsafe {
        if (*ptr).done {
            if (*ptr).error != value::NONE {
                crate::fiber::raise_error_raw(ptr);
            }
            return 0;
        }
        let done = if let Some(done) = crate::fiber::try_resume_generator_fast(ptr, value::NONE) {
            done
        } else {
            let done = crate::fiber::resume_raw_slow(ptr, value::NONE);
            // A refused slow resume (re-entrant next, stack failure, ...)
            // leaves the exception pending without setting `error`/`done`;
            // report failure now instead of handing back a stale yielded value.
            if exc::pending() {
                return 0;
            }
            done
        };
        // The fast resume path only leaves `done == false` when the body
        // yielded normally, so a completed fiber is the only place `error`
        // can be populated; checking `done` first skips that field load on
        // every successful yield.
        if done {
            if (*ptr).error != value::NONE {
                crate::fiber::raise_error_raw(ptr);
            }
            return 0;
        }
        *out = (*ptr).yielded;
    }
    1
}

/// `iter_next` wrapper that consumes a plain generator's return value when
/// iteration observes its completion, so a later `next()` reports a bare
/// `StopIteration` (CPython clears the frame when the body returns).
///
/// # Safety
///
/// `ptr` must point at a live fiber payload and `out` must be non-null.
#[inline(always)]
unsafe fn generator_next_consumed(ptr: *mut crate::fiber::FiberState, out: *mut i64) -> i64 {
    // SAFETY: caller contract.
    let status = unsafe { generator_step_raw(ptr, out) };
    if status == 0
        && !exc::pending()
        && unsafe { (*ptr).kind == crate::fiber::FiberKind::Generator }
    {
        // SAFETY: the fiber is live for this call.
        unsafe { (*ptr).result = value::NONE };
    }
    status
}

// Lazy combinators

/// `filter(predicate, iterable)` / `itertools.filterfalse(predicate,
/// iterable)`: a lazy iterator that pulls one source item per step until the
/// predicate keeps it. `invert` selects `filterfalse`.
///
/// The predicate is validated eagerly, like CPython; the source is stepped
/// only by `next`, so an infinite source stays usable (`islice(count(), 3)`).
/// `None` keeps the truthiness of the item itself (for `filterfalse`, drops
/// it).
pub(crate) fn iter_new_filter(predicate: i64, iterable: i64, invert: bool) -> i64 {
    // CPython validates the predicate only when it is first applied, so a
    // non-callable argument constructs the iterator and raises
    // `TypeError: 'int' object is not callable` on the first `next`.
    let iterator = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    new_native_iterator(
        TRACK_FILTER,
        vec![predicate, value::bool_value(invert), iterator],
    )
}

/// `map(function, *iterables)`: a lazy iterator calling `function` with one
/// item from every iterable per step, stopping at the shortest source.
///
/// The callable and the iterators are obtained eagerly (CPython's `map_new`),
/// but no item is consumed until the first `next`.
pub(crate) fn iter_new_map(function: i64, iterables: &[i64]) -> i64 {
    iter_new_map_strict(function, iterables, false)
}

/// [`iter_new_map`] with CPython 3.14's `strict=` length checking.
pub(crate) fn iter_new_map_strict(function: i64, iterables: &[i64], strict: bool) -> i64 {
    // CPython validates the callable lazily: `map(5, [1])` constructs an
    // iterator, and the first `next` raises `'int' object is not callable`.
    let iterators = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[iterators]);
    for &iterable in iterables {
        let iterator = iter_of(iterable);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return value::NONE;
        }
        push_state_item(iterators, iterator);
    }
    let result = new_native_iterator(
        TRACK_MAP,
        vec![function, iterators, value::bool_value(strict)],
    );
    crate::heap::release_roots(roots);
    result
}

/// `zip(*iterables, strict=False)`: a lazy row iterator.
///
/// A row that would miss an item ends the iteration; with `strict`, an
/// argument that turns out to be longer or shorter than the first one to end
/// raises CPython's `ValueError`.
pub(crate) fn iter_new_zip(iterables: &[i64], strict: bool) -> i64 {
    let iterators = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[iterators]);
    for &iterable in iterables {
        let iterator = iter_of(iterable);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return value::NONE;
        }
        push_state_item(iterators, iterator);
    }
    let result = new_native_iterator(TRACK_ZIP, vec![iterators, value::bool_value(strict)]);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.zip_longest(*iterables, fillvalue=fill)`: a lazy row iterator
/// that fills exhausted sources and ends when every source is exhausted.
pub(crate) fn iter_new_zip_longest(iterables: &[i64], fill: i64) -> i64 {
    let iterators = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[iterators]);
    for &iterable in iterables {
        let iterator = iter_of(iterable);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return value::NONE;
        }
        push_state_item(iterators, iterator);
    }
    let finished = value::list_new(vec![value::FALSE; iterables.len()]);
    let finished_roots = crate::heap::root_values(&[finished]);
    let result = new_native_iterator(TRACK_ZIP_LONGEST, vec![iterators, fill, finished]);
    crate::heap::release_roots(finished_roots);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.starmap(function, iterable)`: a lazy iterator that unpacks each
/// source row into the call.
pub(crate) fn iter_new_starmap(function: i64, iterable: i64) -> i64 {
    let iterator = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let roots = crate::heap::root_values(&[iterator]);
    let result = new_native_iterator(TRACK_STARMAP, vec![function, iterator]);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.accumulate(iterable, function=None, initial=initial)`.
///
/// `initial` (when the caller provided a non-`None` one) is yielded first and
/// seeds the accumulator, exactly like CPython 3.14.
pub(crate) fn iter_new_accumulate(function: i64, iterable: i64, initial: Option<i64>) -> i64 {
    let iterator = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let (accumulator, has_accumulator, pending_initial) = match initial {
        Some(initial) => (initial, value::TRUE, value::TRUE),
        None => (value::NONE, value::FALSE, value::FALSE),
    };
    let roots = crate::heap::root_values(&[iterator, accumulator]);
    let result = new_native_iterator(
        TRACK_ACCUMULATE,
        vec![
            function,
            iterator,
            accumulator,
            has_accumulator,
            pending_initial,
        ],
    );
    crate::heap::release_roots(roots);
    result
}

/// `itertools.compress(data, selectors)`: lazy pairs of data/selector steps.
pub(crate) fn iter_new_compress(data: i64, selectors: i64) -> i64 {
    let data_iterator = iter_of(data);
    if exc::pending() {
        return value::NONE;
    }
    let roots = crate::heap::root_values(&[data_iterator]);
    let selector_iterator = iter_of(selectors);
    if exc::pending() {
        crate::heap::release_roots(roots);
        return value::NONE;
    }
    let selector_roots = crate::heap::root_values(&[selector_iterator]);
    let result = new_native_iterator(TRACK_COMPRESS, vec![data_iterator, selector_iterator]);
    crate::heap::release_roots(selector_roots);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.batched(iterable, n, strict=strict)`: lazy tuples of up to `n`
/// items; a short trailing batch is a `ValueError` with `strict`.
pub(crate) fn iter_new_batched(iterable: i64, n: i64, strict: bool) -> i64 {
    let iterator = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let batch = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[iterator, batch]);
    let result = new_native_iterator(
        TRACK_BATCHED,
        vec![
            iterator,
            crate::ops::int_result(n),
            value::bool_value(strict),
            batch,
        ],
    );
    crate::heap::release_roots(roots);
    result
}

/// `itertools.chain(*iterables)`: concatenates the arguments lazily.
///
/// An argument's `iter()` is obtained when the previous one is exhausted, so
/// `chain(count(), 1)` never reaches the invalid second argument until the
/// infinite first source ends (CPython's `chain`).
pub(crate) fn iter_new_chain(iterables: &[i64]) -> i64 {
    let args = value::list_new(iterables.to_vec());
    let roots = crate::heap::root_values(&[args]);
    let result = new_native_iterator(
        TRACK_CHAIN,
        vec![args, crate::ops::int_result(0), value::NONE],
    );
    crate::heap::release_roots(roots);
    result
}

/// `itertools.chain.from_iterable(iterable)`: flattens one level lazily.
pub(crate) fn iter_new_chain_from_iterable(iterable: i64) -> i64 {
    let outer = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let roots = crate::heap::root_values(&[outer]);
    let result = new_native_iterator(TRACK_CHAIN_FROM, vec![outer, value::NONE]);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.cycle(iterable)`: yields the source once, then its saved items
/// forever.
pub(crate) fn iter_new_cycle(iterable: i64) -> i64 {
    let source = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let saved = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[source, saved]);
    let result = new_native_iterator(
        TRACK_CYCLE,
        vec![
            source,
            saved,
            crate::ops::int_result(0),
            crate::ops::int_result(0),
        ],
    );
    crate::heap::release_roots(roots);
    result
}

/// `itertools.pairwise(iterable)`: lazy adjacent pairs.
pub(crate) fn iter_new_pairwise(iterable: i64) -> i64 {
    let source = iter_of(iterable);
    if exc::pending() {
        return value::NONE;
    }
    let roots = crate::heap::root_values(&[source]);
    let result = new_native_iterator(TRACK_PAIRWISE, vec![source, value::NONE, value::FALSE]);
    crate::heap::release_roots(roots);
    result
}

/// `itertools.product(*pools, repeat=repeat)`: a lazy Cartesian product over
/// already-materialised pools.
///
/// The row for a step is derived from the number of rows already emitted
/// (mixed radix, rightmost slot varying fastest), so the whole product is
/// never built. A ten-billion-row product costs one tuple per `next` and
/// stays usable behind `islice`; `pools` holds one list per argument and
/// `repeat` counts how often that pool list is repeated (the slot count is
/// `pools.len() * repeat`).
pub(crate) fn iter_new_product(pools: i64, repeat: usize) -> i64 {
    let roots = crate::heap::root_values(&[pools]);
    let result = new_native_iterator(
        TRACK_PRODUCT,
        vec![
            pools,
            crate::ops::int_result(i64::try_from(repeat).unwrap_or(i64::MAX)),
            crate::ops::int_result(0),
        ],
    );
    crate::heap::release_roots(roots);
    result
}

/// Rebuilds an iterator from the pieces the pickle format stored.
///
/// `index`, `from_callable`, `exhausted`, `mutation_kind` and `expected_len`
/// are the [`value::IterState`] fields; keeping this constructor here lets the
/// serializer restore any iterator (including the legacy sequence and lazy
/// combinator kinds) without knowing their layout.
pub(crate) fn restore(
    target: i64,
    index: usize,
    from_callable: bool,
    exhausted: bool,
    mutation_kind: usize,
    expected_len: usize,
) -> i64 {
    let roots = crate::heap::root_values(&[target]);
    let iterator = value::iter_new(target);
    if let Some(state) = value::iter_state_mut(iterator) {
        state.index = index as u128;
        state.from_callable = from_callable;
        state.exhausted = exhausted;
        state.mutation_kind = mutation_kind;
        state.expected_len = expected_len;
    }
    crate::heap::release_roots(roots);
    iterator
}

/// Advances one lazy iterator by a step and publishes the outcome.
///
/// The iterator's state lives in its `target` list, so a user call made by a
/// step (`__next__`, a predicate) may allocate, collect or even re-enter this
/// iterator without invalidating anything. The state is re-read after the
/// step to record exhaustion.
fn native_next(iter: i64, kind: usize, target: i64, exhausted: bool, out: *mut i64) -> i64 {
    if exhausted {
        return 0;
    }
    let step = match kind {
        TRACK_SEQUENCE => sequence_step(iter, target),
        TRACK_FILTER => filter_step(target),
        TRACK_MAP => map_step(target),
        TRACK_ZIP => zip_step(target),
        TRACK_ZIP_LONGEST => zip_longest_step(target),
        TRACK_STARMAP => starmap_step(target),
        TRACK_ACCUMULATE => accumulate_step(target),
        TRACK_COMPRESS => compress_step(target),
        TRACK_BATCHED => batched_step(target),
        TRACK_CHAIN => chain_step(target, false),
        TRACK_CHAIN_FROM => chain_step(target, true),
        TRACK_CYCLE => cycle_step(target),
        TRACK_PAIRWISE => pairwise_step(target),
        TRACK_PRODUCT => product_step(target),
        TRACK_RANGE_REVERSED => reversed_range_step(iter, target),
        TRACK_REVERSED_SEQUENCE => reversed_sequence_step(iter, target),
        _ => {
            exc::raise_with_message(TYPE_ERROR, "'iterator' object is not an iterator");
            return 0;
        }
    };
    match step {
        Step::Item(item) => {
            if let Some(state) = native_iter_state_mut(iter) {
                state.index += 1;
            }
            // SAFETY: every `iter_next` caller supplies a writable slot.
            unsafe { *out = item };
            1
        }
        Step::Exhausted => {
            if let Some(state) = native_iter_state_mut(iter) {
                state.exhausted = true;
            }
            0
        }
        Step::Failed => 0,
    }
}

/// One step of a legacy sequence iterator: `sequence[index]`.
fn sequence_step(iter: i64, sequence: i64) -> Step {
    let index = value::as_iter(iter).map_or(0, |state| state.index);
    let Ok(index) = i64::try_from(index) else {
        return Step::Failed;
    };
    if index == i64::MAX {
        exc::raise_with_message(exc::OVERFLOW_ERROR, "iter index too large");
        return Step::Failed;
    }
    let argument = crate::ops::int_result(index);
    let roots = crate::heap::root_values(&[argument]);
    let result = crate::core::methods::call(
        sequence,
        b"__getitem__".as_ptr(),
        11,
        1,
        &argument as *const i64,
    );
    crate::heap::release_roots(roots);
    if exc::pending() {
        let tag = exc::pending_tag();
        if tag == i64::from(exc::INDEX_ERROR) || tag == i64::from(exc::STOP_ITERATION) {
            exc::clear();
            return Step::Exhausted;
        }
        return Step::Failed;
    }
    Step::Item(result)
}

/// One step of a `reversed(range(...))` iterator.
///
/// The state list holds the source range in slot 0; the iterator's `index`
/// counts the members already produced. The position of the next member is
/// `length - 1 - index`, computed from the exact length so a range with more
/// than `i64::MAX` members still walks correctly. A big range (length above
/// `u128`, or bounds beyond `i64`) re-evaluates the position exactly.
fn reversed_range_step(iter: i64, state: i64) -> Step {
    let Some(bounds) = value::range_bounds(state_slot(state, 0)) else {
        exc::raise_with_message(TYPE_ERROR, "'iterator' object is not an iterator");
        return Step::Failed;
    };
    let length = value::range_walk_len(&bounds);
    let index = value::as_iter(iter).map_or(0, |state| state.index);
    if index >= length {
        return Step::Exhausted;
    }
    match bounds.small() {
        Some((start, stop, step)) => {
            // `index < length`, so the remaining count fits `usize` because
            // `length <= 2^64 - 1` there.
            let Ok(position) = usize::try_from(length - 1 - index) else {
                exc::raise_with_message(exc::OVERFLOW_ERROR, "iter index too large");
                return Step::Failed;
            };
            match value::range_item(start, stop, step, position) {
                Some(item) => Step::Item(crate::ops::int_result(item)),
                None => Step::Exhausted,
            }
        }
        None => {
            let position = bounds.length() - BigInt::from(1) - BigInt::from(index);
            Step::Item(value::bigint_new(bounds.item(&position)))
        }
    }
}

/// One step of `reversed(sequence)` over the sequence protocol.
///
/// The state list holds the sequence in slot 0 and the length read at creation
/// in slot 1; the iterator's `index` counts the members already produced. The
/// position is `length - 1 - index`, and `__getitem__` is called with it
/// directly (CPython's `PySequence_GetItem`); `IndexError`/`StopIteration`
/// end the walk like `reversed_next` clearing them.
fn reversed_sequence_step(iter: i64, state: i64) -> Step {
    let sequence = state_slot(state, 0);
    let total = value::as_integer(state_slot(state, 1)).unwrap_or(0).max(0);
    let index = value::as_iter(iter).map_or(0, |iter| iter.index);
    let Some(position) = (total as u128).checked_sub(index + 1) else {
        return Step::Exhausted;
    };
    let Ok(position) = i64::try_from(position) else {
        return Step::Exhausted;
    };
    let argument = crate::ops::int_result(position);
    let roots = crate::heap::root_values(&[argument]);
    let result = crate::core::methods::call(
        sequence,
        b"__getitem__".as_ptr(),
        11,
        1,
        &argument as *const i64,
    );
    crate::heap::release_roots(roots);
    if exc::pending() {
        let tag = exc::pending_tag();
        if tag == i64::from(exc::INDEX_ERROR) || tag == i64::from(exc::STOP_ITERATION) {
            exc::clear();
            return Step::Exhausted;
        }
        return Step::Failed;
    }
    Step::Item(result)
}

/// Shared body of the lazy combinators' state slots.
fn filter_step(state: i64) -> Step {
    let Some(items) = value::as_list(state) else {
        return Step::Failed;
    };
    if items.len() < 3 {
        return Step::Failed;
    }
    let predicate = items[0];
    let invert = items[1] == value::TRUE;
    let iterator = items[2];
    loop {
        let mut item = value::NONE;
        if iter_next(iterator, &mut item) == 0 {
            return if exc::pending() {
                Step::Failed
            } else {
                Step::Exhausted
            };
        }
        let roots = crate::heap::root_values(&[item]);
        let truth = if predicate == value::NONE {
            value::truthy(item)
        } else {
            let arguments = [item];
            let verdict = crate::core::builtins::call(predicate, 1, arguments.as_ptr());
            if exc::pending() {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            value::truthy(verdict)
        };
        let keep = truth != invert;
        crate::heap::release_roots(roots);
        if exc::pending() {
            return Step::Failed;
        }
        if keep {
            return Step::Item(item);
        }
    }
}

fn map_step(state: i64) -> Step {
    let Some(slots) = value::as_list(state) else {
        return Step::Failed;
    };
    if slots.len() < 3 {
        return Step::Failed;
    }
    let function = slots[0];
    let iterators = slots[1];
    let strict = slots[2] == value::TRUE;
    let Some(sources) = value::as_list(iterators) else {
        return Step::Failed;
    };
    // The overwhelming common case is a single source: build no per-step
    // argument container at all and pass the mapped item straight to the
    // call. The caller roots the map iterator (keeping the state list, the
    // callback and the source iterator alive); only the fresh item needs a
    // scoped root across the callback call.
    if sources.len() == 1 {
        let iterator = sources[0];
        let mut item = value::NONE;
        if iter_next(iterator, &mut item) == 0 {
            return if exc::pending() {
                Step::Failed
            } else {
                Step::Exhausted
            };
        }
        let roots = crate::heap::root_values(std::slice::from_ref(&item));
        let result = crate::core::builtins::call(function, 1, &item as *const i64);
        crate::heap::release_roots(roots);
        return if exc::pending() {
            Step::Failed
        } else {
            Step::Item(result)
        };
    }
    let sources = sources.to_vec();
    let mut values = Vec::with_capacity(sources.len());
    let roots = crate::heap::root_values(&[]);
    for (position, &iterator) in sources.iter().enumerate() {
        let mut item = value::NONE;
        if iter_next(iterator, &mut item) == 0 {
            let failed = exc::pending();
            if failed {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            if strict {
                map_strict_ended(&sources, position);
                crate::heap::release_roots(roots);
                // The probe either raised (a length mismatch) or confirmed
                // that every remaining source is exhausted too.
                return if exc::pending() {
                    Step::Failed
                } else {
                    Step::Exhausted
                };
            }
            crate::heap::release_roots(roots);
            return Step::Exhausted;
        }
        // Keep each produced item reachable while the remaining sources step
        // and may allocate or collect; `values` itself is a Rust vector.
        crate::heap::push_scoped_root(item);
        values.push(item);
    }
    let result = crate::core::builtins::call(function, values.len(), values.as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        Step::Failed
    } else {
        Step::Item(result)
    }
}

/// The strict `map` end-of-row check (CPython's `map_next` `check:` block).
///
/// A source that ran out after an earlier one produced an element is reported
/// as shorter; only when the first source ended are the remaining ones probed
/// for an extra element, which reports that source as longer.
fn map_strict_ended(sources: &[i64], ended: usize) {
    if ended > 0 {
        map_strict_length_error("shorter", ended);
        return;
    }
    for (position, &iterator) in sources.iter().enumerate().skip(1) {
        let mut item = value::NONE;
        let status = iter_next(iterator, &mut item);
        if exc::pending() {
            return;
        }
        if status != 0 {
            map_strict_length_error("longer", position);
            return;
        }
    }
}

/// Raise CPython's `map()` strict length `ValueError`.
///
/// `index` is zero-based: `map() argument 2 is shorter than argument 1`,
/// `map() argument 3 is shorter than arguments 1-2`, and likewise for the
/// "longer" spelling.
fn map_strict_length_error(order: &str, index: usize) {
    let plural = if index == 1 { " " } else { "s 1-" };
    exc::raise_with_message(
        exc::VALUE_ERROR,
        &format!(
            "map() argument {} is {order} than argument{plural}{index}",
            index + 1
        ),
    );
}

fn zip_step(state: i64) -> Step {
    let slots = list_slice(state);
    let iterators = slots
        .and_then(|slots| slots.first())
        .copied()
        .unwrap_or(value::NONE);
    let strict = slots.is_some_and(|slots| slots.get(1).copied() == Some(value::TRUE));
    // The source list is private and immutable after `zip()` creation and is
    // rooted through the iterator state, so read its slice in place instead of
    // cloning it into a `Vec` on every row.
    let sources = list_slice(iterators).unwrap_or(&[]);
    // `zip()` with no iterables yields no rows; without this check the empty
    // loop below would produce `()` forever.
    if sources.is_empty() {
        return Step::Exhausted;
    }
    // Collect the row in a Rust vector instead of an intermediate list. Root
    // each produced item while the remaining sources step (they may allocate
    // or collect), and root the source list itself through the state slots.
    let roots = crate::heap::root_values(std::slice::from_ref(&iterators));
    let mut values = Vec::with_capacity(sources.len());
    for (position, &iterator) in sources.iter().enumerate() {
        let mut item = value::NONE;
        if iter_next(iterator, &mut item) == 0 {
            let failed = exc::pending();
            if failed {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            if strict {
                zip_strict_ended(sources, position);
                // The probe either raised (a length mismatch) or confirmed
                // that every remaining source is exhausted too. Keep the
                // collected items rooted while those probes may run user code.
                let failed = exc::pending();
                crate::heap::release_roots(roots);
                return if failed {
                    Step::Failed
                } else {
                    Step::Exhausted
                };
            }
            crate::heap::release_roots(roots);
            return Step::Exhausted;
        }
        crate::heap::push_scoped_root(item);
        values.push(item);
    }
    let tuple = value::tuple_new(values);
    crate::heap::release_roots(roots);
    Step::Item(tuple)
}

/// Raises CPython's `strict=True` length error after argument `ended` stopped
/// a `zip` row.
fn zip_strict_ended(sources: &[i64], ended: usize) {
    if ended > 0 {
        let plural = if ended == 1 { " " } else { "s 1-" };
        exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!(
                "zip() argument {} is shorter than argument{plural}{ended}",
                ended + 1
            ),
        );
        return;
    }
    for (index, iterator) in sources.iter().enumerate().skip(1) {
        let mut item = value::NONE;
        let status = iter_next(*iterator, &mut item);
        if exc::pending() {
            return;
        }
        if status != 0 {
            let plural = if index == 1 { " " } else { "s 1-" };
            exc::raise_with_message(
                exc::VALUE_ERROR,
                &format!(
                    "zip() argument {} is longer than argument{plural}{index}",
                    index + 1
                ),
            );
            return;
        }
    }
}

fn zip_longest_step(state: i64) -> Step {
    let iterators = state_slot(state, 0);
    let fill = state_slot(state, 1);
    let finished = state_slot(state, 2);
    let sources = state_items(iterators);
    let row = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[row, iterators, finished]);
    let mut produced = false;
    for (position, iterator) in sources.iter().enumerate() {
        let done = state_slot(finished, position) == value::TRUE;
        if done {
            push_state_item(row, fill);
            continue;
        }
        let mut item = value::NONE;
        if iter_next(*iterator, &mut item) == 0 {
            if exc::pending() {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            state_set(finished, position, value::TRUE);
            push_state_item(row, fill);
        } else {
            produced = true;
            push_state_item(row, item);
        }
    }
    if !produced {
        crate::heap::release_roots(roots);
        return Step::Exhausted;
    }
    let values = state_items(row);
    let tuple = value::tuple_new(values);
    crate::heap::release_roots(roots);
    Step::Item(tuple)
}

fn starmap_step(state: i64) -> Step {
    let function = state_slot(state, 0);
    let iterator = state_slot(state, 1);
    let mut row = value::NONE;
    if iter_next(iterator, &mut row) == 0 {
        return if exc::pending() {
            Step::Failed
        } else {
            Step::Exhausted
        };
    }
    let row_iterator = iter_of(row);
    if exc::pending() {
        return Step::Failed;
    }
    let arguments = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[row_iterator, arguments]);
    loop {
        let mut item = value::NONE;
        if iter_next(row_iterator, &mut item) == 0 {
            if exc::pending() {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            break;
        }
        push_state_item(arguments, item);
    }
    let values = state_items(arguments);
    let result = crate::core::builtins::call(function, values.len(), values.as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        Step::Failed
    } else {
        Step::Item(result)
    }
}

fn accumulate_step(state: i64) -> Step {
    let function = state_slot(state, 0);
    let iterator = state_slot(state, 1);
    if state_slot(state, 4) == value::TRUE {
        state_set(state, 4, value::FALSE);
        return Step::Item(state_slot(state, 2));
    }
    let mut item = value::NONE;
    if iter_next(iterator, &mut item) == 0 {
        return if exc::pending() {
            Step::Failed
        } else {
            Step::Exhausted
        };
    }
    let previous = state_slot(state, 2);
    let has_previous = state_slot(state, 3) == value::TRUE;
    let accumulator = if !has_previous {
        item
    } else if function == value::NONE {
        crate::ops::binop(crate::ops::OP_ADD, previous, item)
    } else {
        let arguments = [previous, item];
        crate::core::builtins::call(function, 2, arguments.as_ptr())
    };
    if exc::pending() {
        return Step::Failed;
    }
    state_set(state, 2, accumulator);
    state_set(state, 3, value::TRUE);
    Step::Item(accumulator)
}

fn compress_step(state: i64) -> Step {
    let data = state_slot(state, 0);
    let selectors = state_slot(state, 1);
    let mut item = value::NONE;
    if iter_next(data, &mut item) == 0 {
        return if exc::pending() {
            Step::Failed
        } else {
            Step::Exhausted
        };
    }
    let roots = crate::heap::root_values(&[item]);
    let mut selector = value::NONE;
    if iter_next(selectors, &mut selector) == 0 {
        let failed = exc::pending();
        crate::heap::release_roots(roots);
        return if failed {
            Step::Failed
        } else {
            Step::Exhausted
        };
    }
    let keep = value::truthy(selector);
    crate::heap::release_roots(roots);
    if exc::pending() {
        return Step::Failed;
    }
    if keep {
        Step::Item(item)
    } else {
        compress_step_skip(data, selectors)
    }
}

/// Continues a `compress` step after a false selector without recursing.
fn compress_step_skip(data: i64, selectors: i64) -> Step {
    loop {
        let mut item = value::NONE;
        if iter_next(data, &mut item) == 0 {
            return if exc::pending() {
                Step::Failed
            } else {
                Step::Exhausted
            };
        }
        let roots = crate::heap::root_values(&[item]);
        let mut selector = value::NONE;
        if iter_next(selectors, &mut selector) == 0 {
            let failed = exc::pending();
            crate::heap::release_roots(roots);
            return if failed {
                Step::Failed
            } else {
                Step::Exhausted
            };
        }
        let keep = value::truthy(selector);
        crate::heap::release_roots(roots);
        if exc::pending() {
            return Step::Failed;
        }
        if keep {
            return Step::Item(item);
        }
    }
}

fn batched_step(state: i64) -> Step {
    let iterator = state_slot(state, 0);
    let n = value::as_integer(state_slot(state, 1)).unwrap_or(1).max(1) as usize;
    let strict = state_slot(state, 2) == value::TRUE;
    let batch = state_slot(state, 3);
    if let Some(mut items) = value::list_items_mut(batch) {
        items.clear();
    }
    let roots = crate::heap::root_values(&[batch]);
    let mut size = 0usize;
    while size < n {
        let mut item = value::NONE;
        if iter_next(iterator, &mut item) == 0 {
            if exc::pending() {
                crate::heap::release_roots(roots);
                return Step::Failed;
            }
            break;
        }
        push_state_item(batch, item);
        size += 1;
    }
    if size == 0 {
        crate::heap::release_roots(roots);
        return Step::Exhausted;
    }
    if strict && size < n {
        crate::heap::release_roots(roots);
        exc::raise_with_message(exc::VALUE_ERROR, "batched(): incomplete batch");
        return Step::Failed;
    }
    let values = state_items(batch);
    let tuple = value::tuple_new(values);
    crate::heap::release_roots(roots);
    Step::Item(tuple)
}

/// One `chain` step. `from_iterable` selects the iterator-of-iterables form
/// (state `[outer, current]`) over the variadic form (state `[args, index,
/// current]`).
/// Whether `iterable` is a builtin container that yields no elements.
///
/// `chain`/`chain.from_iterable` use this to skip empty sources without
/// allocating an iterator for each of them.
fn is_empty_iterable(iterable: i64) -> bool {
    if let Some(items) = value::as_list(iterable) {
        return items.is_empty();
    }
    if let Some(items) = value::as_tuple(iterable) {
        return items.is_empty();
    }
    if let Some(text) = value::as_str(iterable) {
        return text.is_empty();
    }
    if let Some(bytes) = value::as_bytes(iterable) {
        return bytes.is_empty();
    }
    if let Some(view) = value::as_memoryview(iterable) {
        return view.is_empty();
    }
    if let Some((start, stop, step)) = value::as_range(iterable) {
        return value::range_length_u128(start, stop, step) == 0;
    }
    if let Some(bounds) = value::range_bounds(iterable) {
        return bounds.is_empty();
    }
    false
}

fn chain_step(state: i64, from_iterable: bool) -> Step {
    loop {
        let current = if from_iterable {
            state_slot(state, 1)
        } else {
            state_slot(state, 2)
        };
        let current = if current == value::NONE {
            let iterable = if from_iterable {
                let outer = state_slot(state, 0);
                let mut item = value::NONE;
                if iter_next(outer, &mut item) == 0 {
                    return if exc::pending() {
                        Step::Failed
                    } else {
                        Step::Exhausted
                    };
                }
                item
            } else {
                let args = state_slot(state, 0);
                let index = value::as_integer(state_slot(state, 1)).unwrap_or(0).max(0) as usize;
                let len = value::as_list(args).map_or(0, |items| items.len());
                if index >= len {
                    return Step::Exhausted;
                }
                let iterable = value::as_list(args)
                    .and_then(|items| items.get(index).copied())
                    .unwrap_or(value::NONE);
                state_set(state, 1, crate::ops::int_result((index as i64) + 1));
                iterable
            };
            // A builtin container with no elements yields nothing: skip to the
            // next source without allocating and GC-registering an iterator
            // for it (`chain.from_iterable` over millions of empty tuples).
            if is_empty_iterable(iterable) {
                continue;
            }
            let iterator = iter_of(iterable);
            if exc::pending() {
                return Step::Failed;
            }
            let slot = if from_iterable { 1 } else { 2 };
            state_set(state, slot, iterator);
            iterator
        } else {
            current
        };
        let mut item = value::NONE;
        if iter_next(current, &mut item) == 0 {
            if exc::pending() {
                return Step::Failed;
            }
            let slot = if from_iterable { 1 } else { 2 };
            state_set(state, slot, value::NONE);
            continue;
        }
        return Step::Item(item);
    }
}

fn cycle_step(state: i64) -> Step {
    let source = state_slot(state, 0);
    let saved = state_slot(state, 1);
    let phase = value::as_integer(state_slot(state, 2)).unwrap_or(0);
    if phase == 0 {
        let mut item = value::NONE;
        if iter_next(source, &mut item) == 1 {
            push_state_item(saved, item);
            return Step::Item(item);
        }
        if exc::pending() {
            return Step::Failed;
        }
        state_set(state, 2, crate::ops::int_result(1));
        if value::as_list(saved).is_none_or(|items| items.is_empty()) {
            return Step::Exhausted;
        }
    }
    let len = value::as_list(saved).map_or(0, |items| items.len());
    if len == 0 {
        return Step::Exhausted;
    }
    let position = value::as_integer(state_slot(state, 3)).unwrap_or(0).max(0) as usize % len;
    let item = value::as_list(saved)
        .and_then(|items| items.get(position).copied())
        .unwrap_or(value::NONE);
    state_set(
        state,
        3,
        crate::ops::int_result(((position + 1) % len) as i64),
    );
    Step::Item(item)
}

fn pairwise_step(state: i64) -> Step {
    let source = state_slot(state, 0);
    loop {
        let mut item = value::NONE;
        if iter_next(source, &mut item) == 0 {
            return if exc::pending() {
                Step::Failed
            } else {
                Step::Exhausted
            };
        }
        if state_slot(state, 2) == value::TRUE {
            let previous = state_slot(state, 1);
            let roots = crate::heap::root_values(&[previous, item]);
            let pair = value::tuple_new(vec![previous, item]);
            state_set(state, 1, item);
            crate::heap::release_roots(roots);
            return Step::Item(pair);
        }
        state_set(state, 1, item);
        state_set(state, 2, value::TRUE);
    }
}

/// One `itertools.product` step.
///
/// State is `[pools, repeat, position]`: `pools` materialises each argument
/// once (CPython's iterator also converts its inputs eagerly), and `position`
/// counts the rows already emitted. The row itself is decoded from `position`
/// in mixed-radix form, so no index array proportional to the product size is
/// ever allocated — only the row tuple being returned.
fn product_step(state: i64) -> Step {
    let pools = state_slot(state, 0);
    let repeat = value::as_integer(state_slot(state, 1)).unwrap_or(0).max(0) as usize;
    let position = value::as_integer(state_slot(state, 2)).unwrap_or(0).max(0) as u64;
    let Some(pool_list) = value::as_list(pools) else {
        return Step::Exhausted;
    };
    let pool_count = pool_list.len();
    let count = pool_count.saturating_mul(repeat);
    let mut lengths = Vec::with_capacity(count);
    for slot in 0..count {
        // `pool_count > 0` for every slot that exists, so the modulo is safe.
        let length = value::as_list(pool_list[slot % pool_count]).map_or(0, |items| items.len());
        if length == 0 {
            // An empty pool makes the whole product empty.
            return Step::Exhausted;
        }
        lengths.push(length);
    }
    // `suffix[slot]` is the number of rows contributed by the slots from
    // `slot` on; the rightmost slot changes fastest, matching CPython.
    let mut suffix = vec![1u64; count + 1];
    for slot in (0..count).rev() {
        suffix[slot] = suffix[slot + 1].saturating_mul(lengths[slot] as u64);
    }
    if position >= suffix[0] {
        return Step::Exhausted;
    }
    let mut row = Vec::with_capacity(count);
    for slot in 0..count {
        let length = lengths[slot] as u64;
        let index = ((position / suffix[slot + 1]) % length) as usize;
        let item = value::as_list(pool_list[slot % pool_count])
            .and_then(|items| items.get(index).copied())
            .unwrap_or(value::NONE);
        row.push(item);
    }
    let tuple = value::tuple_new(row);
    state_set(
        state,
        2,
        crate::ops::int_result(position.saturating_add(1) as i64),
    );
    Step::Item(tuple)
}

/// Reads one line (including its newline, if any) from `reader` for
/// `for line in sys.stdin`.
///
/// `None` is returned at end of file, and only then is the line empty, so a
/// blank line decodes to `"\n"`. Invalid UTF-8 is replaced rather than
/// reported, matching `TextIOWrapper.readline`; valid text is moved out of the
/// line buffer without a copy. Only the line itself is returned.
fn read_stream_line<R: BufRead>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    if reader.read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    Ok(Some(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }))
}

/// Reads one line from the process's standard input.
fn read_stdin_line() -> std::io::Result<Option<String>> {
    crate::heap::blocking(|| read_stream_line(&mut std::io::stdin().lock()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{encode_int, NONE};

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    fn take_all(iter: i64) -> Vec<i64> {
        let mut out: i64 = 0;
        let mut values = Vec::new();
        while iter_next(iter, &mut out) == 1 {
            values.push(out);
        }
        values
    }

    #[test]
    fn list_iteration() {
        exc::init();
        let list = value::list_new(vec![int(1), int(2), int(3)]);
        let iter = iter_new(list);
        assert_eq!(value::type_name(iter), "iterator");
        assert_eq!(take_all(iter), vec![int(1), int(2), int(3)]);
        assert!(!exc::pending());
    }

    #[test]
    fn string_iteration_is_unicode_aware() {
        exc::init();
        let iter = iter_new(string("hé"));
        let values = take_all(iter);
        assert_eq!(values.len(), 2);
        assert_eq!(value::as_str(values[0]), Some("h"));
        assert_eq!(value::as_str(values[1]), Some("é"));
        assert!(!exc::pending());
    }

    #[test]
    fn dict_iteration_yields_keys_in_order() {
        exc::init();
        let keys = [string("a"), string("b")];
        let values = [int(1), int(2)];
        let dict = crate::container::dict_new(2, keys.as_ptr(), values.as_ptr());
        let iter = iter_new(dict);
        let got = take_all(iter);
        assert_eq!(value::as_str(got[0]), Some("a"));
        assert_eq!(value::as_str(got[1]), Some("b"));
        assert!(!exc::pending());
    }

    #[test]
    fn tuple_iteration_yields_items() {
        exc::init();
        let t = value::tuple_new(vec![int(4), int(5)]);
        assert_eq!(take_all(iter_new(t)), vec![int(4), int(5)]);
        assert!(!exc::pending());
    }

    #[test]
    fn empty_and_invalid_iterables() {
        exc::init();
        let empty = value::list_new(Vec::new());
        assert_eq!(take_all(iter_new(empty)), Vec::<i64>::new());
        assert!(!exc::pending());

        let not_iterable = iter_new(int(1));
        assert_eq!(not_iterable, value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'int' object is not iterable"
        );

        exc::init();
        assert_eq!(iter_next(int(1), &mut 0), 0);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn set_iteration_yields_insertion_order() {
        exc::init();
        let s = crate::container::set_new(3, [int(3), int(1), int(3)].as_ptr());
        assert_eq!(take_all(iter_new(s)), vec![int(3), int(1)]);
        assert!(!exc::pending());
    }

    #[test]
    fn null_out_pointer_is_rejected() {
        exc::init();
        let list = value::list_new(vec![int(1)]);
        let iter = iter_new(list);
        assert_eq!(iter_next(iter, std::ptr::null_mut()), 0);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        // The iterator did not advance.
        let mut out = 0;
        assert_eq!(iter_next(iter, &mut out), 1);
        assert_eq!(out, int(1));
    }

    extern "C" fn yields_one_two(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(int(1));
        crate::fiber::yield_value(int(2));
        value::NONE
    }

    extern "C" fn fails_after_first(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(int(1));
        crate::exc::raise_with_message(crate::exc::VALUE_ERROR, "boom")
    }

    fn generator(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        let created = value::fiber_generator_new(entry as usize, "gen".to_string(), Vec::new());
        created.expect("generator stack")
    }

    #[test]
    fn next_advances_generators_lazily() {
        exc::init();
        let gen = generator(yields_one_two);
        // Nothing ran yet: the body starts on the first `next`.
        assert_eq!(crate::fiber::yielded_value(gen), value::NONE);
        assert!(!crate::fiber::is_done(gen));

        assert_eq!(next_value(gen, value::NONE, false), int(1));
        assert_eq!(crate::fiber::yielded_value(gen), int(1));
        assert!(!crate::fiber::is_done(gen));

        assert_eq!(next_value(gen, value::NONE, false), int(2));
        assert!(!exc::pending());

        // Exhausted: no default raises StopIteration.
        assert_eq!(next_value(gen, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
    }

    #[test]
    fn next_default_suppresses_stop_iteration() {
        exc::init();
        let exhausted = iter_of(value::list_new(Vec::new()));
        assert_eq!(next_value(exhausted, int(-1), true), int(-1));
        assert!(!exc::pending());

        let gen = generator(yields_one_two);
        assert_eq!(next_value(gen, int(-1), true), int(1));
        assert_eq!(next_value(gen, int(-1), true), int(2));
        assert_eq!(next_value(gen, int(-1), true), int(-1));
        assert!(!exc::pending());
    }

    #[test]
    fn iter_then_next_over_a_list() {
        exc::init();
        let iterator = iter_of(value::list_new(vec![int(7), int(8)]));
        assert_eq!(value::type_name(iterator), "iterator");
        assert_eq!(next_value(iterator, value::NONE, false), int(7));
        assert_eq!(next_value(iterator, value::NONE, false), int(8));
        assert_eq!(next_value(iterator, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
    }

    #[test]
    fn iter_returns_existing_iterator_unchanged() {
        exc::init();
        let iterator = iter_of(value::list_new(vec![int(1)]));
        assert_eq!(iter_of(iterator), iterator);

        let gen = generator(yields_one_two);
        assert_eq!(iter_of(gen), gen);
        // The generator is accepted directly by `next`, without a wrapper.
        assert_eq!(value::type_name(gen), "generator");
        assert_eq!(next_value(gen, value::NONE, false), int(1));
    }

    static GETITEM_INDICES: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());

    /// `seq[index]` for `0 <= index < 3`, `IndexError` beyond (the shape of
    /// test_hash's `DefaultIterSeq`, which defines only `__len__` and
    /// `__getitem__`).
    extern "C" fn logging_sequence_getitem_entry(argv: *const i64) -> i64 {
        // SAFETY: slot 1 is the already-evaluated index argument. No panics:
        // an unexpected argument or poisoned log is ignored instead of
        // unwinding across `extern "C"`.
        let index = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
        if let Ok(mut log) = GETITEM_INDICES.lock() {
            log.push(index);
        }
        if index < 3 {
            int(index * 10)
        } else {
            exc::raise_with_message(INDEX_ERROR, "sequence index out of range")
        }
    }

    #[test]
    fn sequence_protocol_iterates_getitem_until_index_error() {
        exc::init();
        GETITEM_INDICES.lock().expect("index log").clear();
        let class = value::class_new(
            "DefaultIterSeq".to_string(),
            value::NONE,
            vec![(
                "__getitem__".to_string(),
                value::function_new(
                    logging_sequence_getitem_entry as *const () as usize,
                    2,
                    "__getitem__".to_string(),
                ),
            )],
        );
        let instance = value::instance_new(class);

        // A `__getitem__`-only type is iterable and `iter()` produces a
        // distinct iterator that walks `0, 1, 2, ...`.
        assert!(is_iterable(instance));
        let iterator = iter_of(instance);
        assert_ne!(iterator, instance);
        assert_eq!(value::type_name(iterator), "iterator");
        assert_eq!(take_all(iterator), vec![int(0), int(10), int(20)]);
        assert!(!exc::pending());
        assert_eq!(
            *GETITEM_INDICES.lock().expect("index log"),
            vec![0, 1, 2, 3]
        );

        // The iterator is exhausted after `IndexError` and stays exhausted.
        let mut out = int(-1);
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert!(!exc::pending());
    }

    #[test]
    fn next_rejects_non_iterators_with_type_error() {
        exc::init();
        let list = value::list_new(vec![int(1)]);
        assert_eq!(next_value(list, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'list' object is not an iterator"
        );

        // A default does not mask the TypeError.
        exc::init();
        assert_eq!(next_value(list, int(0), true), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn next_propagates_generator_exceptions() {
        exc::init();
        let gen = generator(fails_after_first);
        assert_eq!(next_value(gen, value::NONE, false), int(1));
        assert!(!exc::pending());

        // The body's ValueError wins over both StopIteration and the default.
        assert_eq!(next_value(gen, int(-1), true), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "boom");
    }

    static CALLABLE_STEPS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    /// Zero-argument callable yielding `0`, `1`, `2`, then `None`.
    extern "C" fn steps_until_none(_argv: *const i64) -> i64 {
        let step = CALLABLE_STEPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if step < 3 {
            int(step)
        } else {
            value::NONE
        }
    }

    /// Builds a fresh list equal to `[1]` but never identical to it.
    extern "C" fn fresh_equal_list(_argv: *const i64) -> i64 {
        value::list_new(vec![int(1)])
    }

    extern "C" fn raises_from_body(_argv: *const i64) -> i64 {
        exc::raise_with_message(crate::exc::VALUE_ERROR, "boom")
    }

    fn function(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        value::function_new(entry as *const () as usize, 0, "source".to_string())
    }

    #[test]
    fn callable_iterator_yields_values_until_the_sentinel() {
        exc::init();
        CALLABLE_STEPS.store(0, std::sync::atomic::Ordering::SeqCst);
        let iterator = iter_callable(function(steps_until_none), value::NONE);
        assert!(!exc::pending());
        assert_eq!(value::type_name(iterator), "iterator");
        // Iterating a callable iterator leaves it untouched (one pass).
        assert_eq!(iter_of(iterator), iterator);
        assert_eq!(iter_new(iterator), iterator);

        assert_eq!(take_all(iterator), vec![int(0), int(1), int(2)]);
        assert!(!exc::pending());
        // Four calls: three values and the sentinel.
        assert_eq!(CALLABLE_STEPS.load(std::sync::atomic::Ordering::SeqCst), 4);

        // Exhaustion is sticky: later steps no longer invoke the callable.
        let mut out = int(-1);
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert_eq!(out, int(-1));
        assert!(!exc::pending());
        assert_eq!(CALLABLE_STEPS.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(next_value(iterator, int(-1), true), int(-1));
        assert!(!exc::pending());
        assert_eq!(next_value(iterator, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);

        // Materialising through the iterator ABI (the `for`/`list()` path).
        exc::init();
        CALLABLE_STEPS.store(0, std::sync::atomic::Ordering::SeqCst);
        let second = iter_callable(function(steps_until_none), value::NONE);
        let collected = crate::builtins::list_from(second);
        assert!(!exc::pending());
        assert_eq!(
            value::as_list(collected),
            Some(&[int(0), int(1), int(2)][..])
        );
    }

    #[test]
    fn callable_iterator_compares_with_equality_not_identity() {
        exc::init();
        let sentinel = value::list_new(vec![int(1)]);
        let iterator = iter_callable(function(fresh_equal_list), sentinel);
        let mut out = int(-1);
        // A fresh `[1]` is not the sentinel object, but it is equal to it.
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert!(!exc::pending());
        assert_eq!(out, int(-1));
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert!(!exc::pending());

        // Numeric equality follows Python `==` across int and float too.
        extern "C" fn returns_one(_argv: *const i64) -> i64 {
            int(1)
        }
        let cross_type = iter_callable(function(returns_one), value::float_new(1.0));
        assert_eq!(iter_next(cross_type, &mut out), 0);
        assert!(!exc::pending());
    }

    #[test]
    fn callable_iterator_propagates_callable_exceptions() {
        exc::init();
        let iterator = iter_callable(function(raises_from_body), value::NONE);
        let mut out = int(-1);
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "boom");
        assert_eq!(out, int(-1));

        // `next()` reports the callable's exception, not the default.
        exc::clear();
        assert_eq!(next_value(iterator, int(-1), true), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "boom");
    }

    #[test]
    fn callable_iterator_requires_a_callable() {
        exc::init();
        assert_eq!(iter_callable(int(1), value::NONE), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "iter(v, w): v must be callable"
        );

        // An instance without `__call__` is not callable either.
        exc::init();
        let class = value::class_new("Thing".to_string(), value::NONE, Vec::new());
        let instance = value::instance_new(class);
        assert_eq!(iter_callable(instance, value::NONE), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    static USER_NEXT_STEPS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static USER_NEXT_RECEIVER: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static USER_NEXT_BOUND: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Normal one-parameter `__next__`: yields `0`, `1`, then StopIteration,
    /// recording that the receiver arrived in slot 0.
    extern "C" fn user_next_entry(argv: *const i64) -> i64 {
        // SAFETY: a `MethodKind::Normal` method receives the receiver first.
        let receiver = unsafe { *argv };
        if receiver == USER_NEXT_RECEIVER.load(std::sync::atomic::Ordering::SeqCst) {
            USER_NEXT_BOUND.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let step = USER_NEXT_STEPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if step < 2 {
            int(step)
        } else {
            exc::raise_with_message(crate::exc::STOP_ITERATION, "")
        }
    }

    /// `__iter__` returning the receiver, like every self-iterating class.
    extern "C" fn user_iter_entry(argv: *const i64) -> i64 {
        // SAFETY: slot 0 is the bound receiver.
        unsafe { *argv }
    }

    extern "C" fn failing_user_next(_argv: *const i64) -> i64 {
        exc::raise_with_message(crate::exc::VALUE_ERROR, "boom")
    }

    fn user_method(entry: extern "C" fn(*const i64) -> i64, name: &str) -> i64 {
        value::function_new(entry as *const () as usize, 1, name.to_string())
    }

    #[test]
    fn next_advances_user_instances_through_next() {
        use std::sync::atomic::Ordering;
        exc::init();
        USER_NEXT_STEPS.store(0, Ordering::SeqCst);
        USER_NEXT_BOUND.store(false, Ordering::SeqCst);
        let class = value::class_new(
            "PyIterator".to_string(),
            value::NONE,
            vec![
                (
                    "__iter__".to_string(),
                    user_method(user_iter_entry, "__iter__"),
                ),
                (
                    "__next__".to_string(),
                    user_method(user_next_entry, "__next__"),
                ),
            ],
        );
        let instance = value::instance_new(class);
        USER_NEXT_RECEIVER.store(instance, Ordering::SeqCst);

        // `iter()` preserves the self-iterating instance unchanged.
        assert_eq!(iter_of(instance), instance);
        assert_eq!(iter_new(instance), instance);

        // Successive `next()` calls bind the instance as `self`.
        assert_eq!(next_value(instance, value::NONE, false), int(0));
        assert_eq!(next_value(iter_of(instance), value::NONE, false), int(1));
        assert!(USER_NEXT_BOUND.load(Ordering::SeqCst));

        // Exhaustion with a default returns it and clears StopIteration.
        assert_eq!(next_value(instance, int(-1), true), int(-1));
        assert!(!exc::pending());

        // Without a default the method's StopIteration propagates.
        assert_eq!(next_value(instance, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
        exc::clear();

        // The native ABI steps the same instance and reports 0 at exhaustion.
        USER_NEXT_STEPS.store(0, Ordering::SeqCst);
        let mut out = int(-1);
        assert_eq!(iter_next(instance, &mut out), 1);
        assert_eq!(out, int(0));
        assert_eq!(iter_next(instance, &mut out), 1);
        assert_eq!(out, int(1));
        assert_eq!(iter_next(instance, &mut out), 0);
        assert!(!exc::pending());

        // `iter()` still rejects a `__next__`-only object: only `__iter__`
        // makes a class iterable.
        let next_only = value::instance_new(value::class_new(
            "NextOnly".to_string(),
            value::NONE,
            vec![(
                "__next__".to_string(),
                user_method(user_next_entry, "__next__"),
            )],
        ));
        assert_eq!(iter_new(next_only), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn self_returning_iter_without_next_is_rejected() {
        exc::init();
        // CPython's slot_tp_iter returns `__iter__`'s result unchanged;
        // `iter()` then reports it as a non-iterator instead of re-entering
        // `iter()` (which would recurse for a self-returning class).
        let class = value::class_new(
            "IterClass".to_string(),
            value::NONE,
            vec![(
                "__iter__".to_string(),
                user_method(user_iter_entry, "__iter__"),
            )],
        );
        let instance = value::instance_new(class);
        assert_eq!(iter_new(instance), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "iter() returned non-iterator of type 'IterClass'"
        );
        exc::clear();

        // `__next__ = None` leaves the iterator slot empty, so the class stays
        // non-iterable even though the name resolves.
        let disabled = value::class_new(
            "DisabledNext".to_string(),
            value::NONE,
            vec![
                (
                    "__iter__".to_string(),
                    user_method(user_iter_entry, "__iter__"),
                ),
                ("__next__".to_string(), value::NONE),
            ],
        );
        let disabled_instance = value::instance_new(disabled);
        assert_eq!(iter_new(disabled_instance), value::NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "iter() returned non-iterator of type 'DisabledNext'"
        );
        exc::clear();
    }

    #[test]
    fn next_propagates_user_instance_exceptions() {
        exc::init();
        let class = value::class_new(
            "FailingIterator".to_string(),
            value::NONE,
            vec![(
                "__next__".to_string(),
                user_method(failing_user_next, "__next__"),
            )],
        );
        let instance = value::instance_new(class);
        // A default only swallows StopIteration, never other exceptions.
        assert_eq!(next_value(instance, int(-1), true), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "boom");
    }

    static GETITEM_LIMIT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static GETITEM_RECEIVER: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static GETITEM_BOUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// `__getitem__` serving `0..limit` and raising `IndexError` past the end,
    /// recording that the receiver arrived in slot 0 and the index in slot 1.
    extern "C" fn head_sequence_getitem_entry(argv: *const i64) -> i64 {
        // SAFETY: a `MethodKind::Normal` method receives the receiver first,
        // then the explicit index argument.
        let receiver = unsafe { *argv };
        let index = value::as_integer(unsafe { *argv.add(1) }).expect("integer index");
        if receiver == GETITEM_RECEIVER.load(std::sync::atomic::Ordering::SeqCst) {
            GETITEM_BOUND.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if index < GETITEM_LIMIT.load(std::sync::atomic::Ordering::SeqCst) {
            int(index)
        } else {
            exc::raise_with_message(crate::exc::INDEX_ERROR, "sequence index out of range")
        }
    }

    /// A two-argument wrapper for `__getitem__(self, index)`.
    fn getitem_method(entry: extern "C" fn(*const i64) -> i64, name: &str) -> i64 {
        value::function_new(entry as *const () as usize, 2, name.to_string())
    }

    #[test]
    fn sequence_protocol_iterates_getitem_without_len() {
        use std::sync::atomic::Ordering;
        exc::init();
        GETITEM_LIMIT.store(3, Ordering::SeqCst);
        GETITEM_BOUND.store(false, Ordering::SeqCst);
        // The class defines `__getitem__` only: `__len__` is not required.
        let class = value::class_new(
            "GetItemOnly".to_string(),
            value::NONE,
            vec![(
                "__getitem__".to_string(),
                getitem_method(head_sequence_getitem_entry, "__getitem__"),
            )],
        );
        let instance = value::instance_new(class);
        GETITEM_RECEIVER.store(instance, Ordering::SeqCst);

        assert!(is_iterable(instance));
        let iterator = iter_new(instance);
        assert_eq!(value::type_name(iterator), "iterator");
        // The sequence iterator behaves like every other iterator.
        assert_eq!(iter_of(iterator), iterator);
        assert_eq!(iter_new(iterator), iterator);
        assert!(!exc::pending());
        assert_eq!(take_all(iterator), vec![int(0), int(1), int(2)]);
        assert!(!exc::pending());
        assert!(GETITEM_BOUND.load(Ordering::SeqCst));

        // `next()` uses the same sequence iterator; the terminating
        // `IndexError` surfaces as `StopIteration`.
        let iterator = iter_of(instance);
        assert_eq!(next_value(iterator, value::NONE, false), int(0));
        assert_eq!(next_value(iterator, value::NONE, false), int(1));
        assert_eq!(next_value(iterator, value::NONE, false), int(2));
        assert_eq!(next_value(iterator, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
        exc::clear();

        // A default swallows the end-of-sequence StopIteration.
        assert_eq!(next_value(iterator, int(-1), true), int(-1));
        assert!(!exc::pending());
    }

    static SQUARES_LIMIT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    /// `Squares.__getitem__`, as in `test_grammar.GrammarTests.test_for`.
    extern "C" fn squares_getitem_entry(argv: *const i64) -> i64 {
        let index = value::as_integer(unsafe { *argv.add(1) }).expect("integer index");
        if index < SQUARES_LIMIT.load(std::sync::atomic::Ordering::SeqCst) {
            int(index * index)
        } else {
            exc::raise_with_message(crate::exc::INDEX_ERROR, "sequence index out of range")
        }
    }

    /// `Squares.__len__`, present but not consulted by iteration.
    extern "C" fn squares_len_entry(_argv: *const i64) -> i64 {
        int(SQUARES_LIMIT.load(std::sync::atomic::Ordering::SeqCst))
    }

    #[test]
    fn sequence_protocol_with_len_matches_for_loop() {
        use std::sync::atomic::Ordering;
        exc::init();
        SQUARES_LIMIT.store(3, Ordering::SeqCst);
        let class = value::class_new(
            "Squares".to_string(),
            value::NONE,
            vec![
                (
                    "__len__".to_string(),
                    user_method(squares_len_entry, "__len__"),
                ),
                (
                    "__getitem__".to_string(),
                    getitem_method(squares_getitem_entry, "__getitem__"),
                ),
            ],
        );
        let instance = value::instance_new(class);
        let iterator = iter_new(instance);
        assert_eq!(take_all(iterator), vec![int(0), int(1), int(4)]);
        assert!(!exc::pending());
    }

    static PRECEDENCE_GETITEM_CALLED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    extern "C" fn precedence_getitem_entry(_argv: *const i64) -> i64 {
        PRECEDENCE_GETITEM_CALLED.store(true, std::sync::atomic::Ordering::SeqCst);
        exc::raise_with_message(crate::exc::INDEX_ERROR, "")
    }

    /// `__iter__` returning a native list iterator.
    extern "C" fn precedence_iter_entry(_argv: *const i64) -> i64 {
        value::iter_new(value::list_new(vec![int(42)]))
    }

    #[test]
    fn iter_prefers_iter_over_getitem() {
        use std::sync::atomic::Ordering;
        exc::init();
        PRECEDENCE_GETITEM_CALLED.store(false, Ordering::SeqCst);
        let class = value::class_new(
            "IterWins".to_string(),
            value::NONE,
            vec![
                (
                    "__iter__".to_string(),
                    user_method(precedence_iter_entry, "__iter__"),
                ),
                (
                    "__getitem__".to_string(),
                    getitem_method(precedence_getitem_entry, "__getitem__"),
                ),
            ],
        );
        let instance = value::instance_new(class);
        assert_eq!(take_all(iter_new(instance)), vec![int(42)]);
        assert!(!PRECEDENCE_GETITEM_CALLED.load(Ordering::SeqCst));
        assert!(!exc::pending());
    }

    extern "C" fn failing_getitem_entry(_argv: *const i64) -> i64 {
        exc::raise_with_message(crate::exc::VALUE_ERROR, "boom")
    }

    #[test]
    fn sequence_protocol_propagates_non_index_error() {
        exc::init();
        let class = value::class_new(
            "FailingSequence".to_string(),
            value::NONE,
            vec![(
                "__getitem__".to_string(),
                getitem_method(failing_getitem_entry, "__getitem__"),
            )],
        );
        let instance = value::instance_new(class);
        let iterator = iter_new(instance);
        assert!(!exc::pending());
        let mut out = int(-1);
        assert_eq!(iter_next(iterator, &mut out), 0);
        // Only `IndexError` ends a sequence iterator.
        assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "boom");
        assert_eq!(out, int(-1));
    }
    // Legacy sequence protocol (`SequenceClass` in test_iter).

    extern "C" fn sequence_getitem_entry(argv: *const i64) -> i64 {
        // SAFETY: a `MethodKind::Normal` method receives the receiver first.
        let (receiver, index) = unsafe { (*argv, *argv.add(1)) };
        let index = value::as_integer(index).unwrap_or(-1);
        let length = value::instance_attr(receiver, "n")
            .and_then(value::as_integer)
            .unwrap_or(0);
        if index >= 0 && index < length {
            int(index)
        } else {
            exc::raise_with_message(crate::exc::INDEX_ERROR, "")
        }
    }

    fn sequence_class(length: i64) -> i64 {
        let class = value::class_new(
            "SequenceClass".to_string(),
            value::NONE,
            vec![(
                "__getitem__".to_string(),
                value::function_new(
                    sequence_getitem_entry as *const () as usize,
                    2,
                    "__getitem__".to_string(),
                ),
            )],
        );
        let instance = value::instance_new(class);
        value::instance_setattr(instance, "n".to_string(), int(length));
        instance
    }

    #[test]
    fn legacy_getitem_sequence_is_iterable() {
        exc::init();
        let sequence = sequence_class(3);
        let iterator = iter_new(sequence);
        assert_eq!(value::type_name(iterator), "iterator");
        assert_eq!(take_all(iterator), vec![int(0), int(1), int(2)]);
        assert!(!exc::pending());

        // A fresh iterator starts at zero again; the sequence saw alternating
        // reads (`list(seq)` twice in CPython's `check_for_loop`).
        assert_eq!(take_all(iter_of(sequence)), vec![int(0), int(1), int(2)]);
        assert!(!exc::pending());

        // A mutation of the sequence is observed by the live iterator.
        let sequence = sequence_class(5);
        let iterator = iter_new(sequence);
        let mut out = 0;
        assert_eq!(iter_next(iterator, &mut out), 1);
        assert_eq!(out, int(0));
        value::instance_setattr(sequence, "n".to_string(), int(2));
        assert_eq!(take_all(iterator), vec![int(1)]);
        assert!(!exc::pending());

        // `__iter__ = None` blocks the sequence fallback.
        exc::init();
        let blocked = value::class_new(
            "NoIterClass".to_string(),
            value::NONE,
            vec![
                (
                    "__getitem__".to_string(),
                    value::function_new(
                        sequence_getitem_entry as *const () as usize,
                        2,
                        "__getitem__".to_string(),
                    ),
                ),
                ("__iter__".to_string(), value::NONE),
            ],
        );
        let blocked = value::instance_new(blocked);
        assert_eq!(iter_new(blocked), value::NONE);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'NoIterClass' object is not iterable"
        );
    }

    #[test]
    fn sequence_iterator_restore_keeps_the_position() {
        exc::init();
        let items = value::list_new(vec![int(1), int(2), int(3)]);
        let iterator = iter_of(items);
        let mut out = 0;
        assert_eq!(iter_next(iterator, &mut out), 1);
        // `restore` is the pickle decoder's constructor: same position, same
        // remaining elements.
        let restored = restore(items, 1, false, false, 0, 0);
        assert_eq!(take_all(restored), vec![int(2), int(3)]);
        let exhausted = restore(items, 3, false, true, 0, 0);
        assert_eq!(take_all(exhausted), Vec::<i64>::new());
        assert!(!exc::pending());
    }

    // Callable iterators.

    static STOPPING_STEPS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    extern "C" fn stops_after_two(_argv: *const i64) -> i64 {
        let step = STOPPING_STEPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if step < 2 {
            int(step)
        } else {
            exc::raise_with_message(crate::exc::STOP_ITERATION, "")
        }
    }

    #[test]
    fn callable_iterator_swallows_stop_iteration() {
        exc::init();
        STOPPING_STEPS.store(0, std::sync::atomic::Ordering::SeqCst);
        let iterator = iter_callable(function(stops_after_two), value::NONE);
        // The callable's StopIteration ends the iteration; it does not leak.
        assert_eq!(take_all(iterator), vec![int(0), int(1)]);
        assert!(!exc::pending());
        let mut out = int(-1);
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert!(!exc::pending());
    }

    static REENTRANT_ITERATOR: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static REENTRANT_CALLED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    extern "C" fn exhausts_own_iterator(_argv: *const i64) -> i64 {
        if REENTRANT_CALLED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return int(2);
        }
        let iterator = REENTRANT_ITERATOR.load(std::sync::atomic::Ordering::SeqCst);
        let _ = crate::builtins::list_from(iterator);
        // A non-sentinel result after the reentrant call consumed the sentinel.
        int(1)
    }

    #[test]
    fn callable_iterator_stops_when_reentrantly_exhausted() {
        exc::init();
        REENTRANT_CALLED.store(false, std::sync::atomic::Ordering::SeqCst);
        let iterator = iter_callable(function(exhausts_own_iterator), int(2));
        REENTRANT_ITERATOR.store(iterator, std::sync::atomic::Ordering::SeqCst);
        let mut out = int(-1);
        // gh-101892: the callable drained the iterator, so even though it
        // returned a non-sentinel value no further item is produced.
        assert_eq!(iter_next(iterator, &mut out), 0);
        assert!(!exc::pending());
        assert_eq!(next_value(iterator, value::NONE, false), value::NONE);
        assert_eq!(exc::pending_tag(), i64::from(crate::exc::STOP_ITERATION));
    }

    // Lazy combinators over infinite sources.

    static FILTER_SOURCE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    extern "C" fn infinite_counter(_argv: *const i64) -> i64 {
        let step = FILTER_SOURCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        int(step)
    }

    extern "C" fn even_predicate(argv: *const i64) -> i64 {
        // SAFETY: the caller passes exactly one argument.
        let item = unsafe { *argv };
        value::bool_value(value::as_integer(item).is_some_and(|n| n % 2 == 0))
    }

    fn callable(entry: extern "C" fn(*const i64) -> i64, arity: usize) -> i64 {
        value::function_new(entry as *const () as usize, arity, "callable".to_string())
    }

    #[test]
    fn filter_is_lazy_over_an_infinite_source() {
        exc::init();
        FILTER_SOURCE.store(0, std::sync::atomic::Ordering::SeqCst);
        let source = iter_callable(callable(infinite_counter, 0), value::NONE);
        let filtered = iter_new_filter(callable(even_predicate, 1), source, false);
        let mut out = 0;
        let mut values = Vec::new();
        for _ in 0..4 {
            assert_eq!(iter_next(filtered, &mut out), 1);
            values.push(out);
        }
        assert_eq!(values, vec![int(0), int(2), int(4), int(6)]);
        assert!(!exc::pending());

        // `filterfalse` is the same machinery with the predicate inverted.
        FILTER_SOURCE.store(0, std::sync::atomic::Ordering::SeqCst);
        let source = iter_callable(callable(infinite_counter, 0), value::NONE);
        let inverted = iter_new_filter(callable(even_predicate, 1), source, true);
        let mut values = Vec::new();
        for _ in 0..3 {
            assert_eq!(iter_next(inverted, &mut out), 1);
            values.push(out);
        }
        assert_eq!(values, vec![int(1), int(3), int(5)]);
        assert!(!exc::pending());
    }

    #[test]
    fn filter_defers_a_non_callable_predicate() {
        exc::init();
        // CPython constructs the iterator and raises only when the predicate is
        // applied.
        let filtered = iter_new_filter(int(1), value::list_new(vec![int(7)]), false);
        assert!(!exc::pending());
        let mut out = value::NONE;
        assert_eq!(iter_next(filtered, &mut out), 0);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'int' object is not callable"
        );
    }

    static MAP_SOURCE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    extern "C" fn map_counter(_argv: *const i64) -> i64 {
        int(MAP_SOURCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
    }

    extern "C" fn add_two(argv: *const i64) -> i64 {
        // SAFETY: the caller passes exactly two arguments.
        let (left, right) = unsafe { (*argv, *argv.add(1)) };
        let left = value::as_integer(left).unwrap_or(0);
        let right = value::as_integer(right).unwrap_or(0);
        int(left + right)
    }

    #[test]
    fn map_and_zip_step_lazily() {
        exc::init();
        MAP_SOURCE.store(0, std::sync::atomic::Ordering::SeqCst);
        let left = iter_callable(callable(map_counter, 0), value::NONE);
        let right = iter_callable(callable(map_counter, 0), value::NONE);
        let mapped = iter_new_map(callable(add_two, 2), &[left, right]);
        let mut out = 0;
        let mut values = Vec::new();
        for _ in 0..3 {
            assert_eq!(iter_next(mapped, &mut out), 1);
            values.push(out);
        }
        // One shared counter across the two sources: 0+1, 2+3, 4+5.
        assert_eq!(values, vec![int(1), int(5), int(9)]);
        assert!(!exc::pending());
    }

    #[test]
    fn zip_stops_at_the_shortest_source() {
        exc::init();
        let finite = value::list_new(vec![int(10), int(20)]);
        let infinite = iter_callable(callable(infinite_counter, 0), value::NONE);
        let zipped = iter_new_zip(&[finite, infinite], false);
        let mut out = 0;
        let mut rows = Vec::new();
        while iter_next(zipped, &mut out) == 1 {
            rows.push(out);
        }
        assert_eq!(rows.len(), 2);
        let first = value::as_tuple(rows[0]).expect("tuple");
        assert_eq!(value::as_integer(first[0]), Some(10));
        assert!(!exc::pending());
    }

    #[test]
    fn zip_longest_fills_an_exhausted_source() {
        exc::init();
        let first = value::list_new(vec![int(1)]);
        let second = value::list_new(vec![int(2), int(3)]);
        let zipped = iter_new_zip_longest(&[first, second], int(9));
        let rows = take_all(zipped);
        assert_eq!(rows.len(), 2);
        let second_row = value::as_tuple(rows[1]).expect("tuple");
        assert_eq!(value::as_integer(second_row[0]), Some(9));
        assert_eq!(value::as_integer(second_row[1]), Some(3));
        assert!(!exc::pending());

        // An infinite source keeps producing rows without being materialised.
        let first = iter_callable(callable(infinite_counter, 0), value::NONE);
        let second = value::list_new(vec![int(7)]);
        let zipped = iter_new_zip_longest(&[first, second], int(9));
        let mut out = 0;
        for _ in 0..3 {
            assert_eq!(iter_next(zipped, &mut out), 1);
        }
        assert!(!exc::pending());
    }

    #[test]
    fn chain_is_lazy_and_errors_at_the_bad_argument() {
        exc::init();
        let good = value::list_new(vec![int(1), int(2)]);
        let chained = iter_new_chain(&[good, int(3)]);
        // Constructing the chain does not touch the invalid argument.
        assert!(!exc::pending());
        let mut out = 0;
        assert_eq!(iter_next(chained, &mut out), 1);
        assert_eq!(out, int(1));
        assert_eq!(iter_next(chained, &mut out), 1);
        assert_eq!(out, int(2));
        assert_eq!(iter_next(chained, &mut out), 0);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    }

    #[test]
    fn accumulate_runs_and_seeds_from_initial() {
        exc::init();
        let items = value::list_new(vec![int(10), int(5), int(1)]);
        let plain = iter_new_accumulate(value::NONE, items, None);
        assert_eq!(take_all(plain), vec![int(10), int(15), int(16)]);
        let seeded = iter_new_accumulate(value::NONE, items, Some(int(100)));
        assert_eq!(
            take_all(seeded),
            vec![int(100), int(110), int(115), int(116)]
        );
        assert!(!exc::pending());
    }

    #[test]
    fn pairwise_and_cycle_are_lazy() {
        exc::init();
        let items = value::list_new(vec![int(1), int(2), int(3)]);
        let pairs = iter_new_pairwise(items);
        let rows = take_all(pairs);
        assert_eq!(rows.len(), 2);
        let first = value::as_tuple(rows[0]).expect("pair");
        assert_eq!(value::as_integer(first[0]), Some(1));
        assert_eq!(value::as_integer(first[1]), Some(2));

        let items = value::list_new(vec![int(1), int(2)]);
        let cycled = iter_new_cycle(items);
        let mut out = 0;
        let mut values = Vec::new();
        for _ in 0..5 {
            assert_eq!(iter_next(cycled, &mut out), 1);
            values.push(out);
        }
        assert_eq!(values, vec![int(1), int(2), int(1), int(2), int(1)]);
        assert!(!exc::pending());
    }

    #[test]
    fn batched_and_compress_step_lazily() {
        exc::init();
        let items = value::list_new(vec![int(1), int(2), int(3), int(4), int(5)]);
        let batched = iter_new_batched(items, 2, false);
        let rows = take_all(batched);
        assert_eq!(rows.len(), 3);
        assert_eq!(value::as_tuple(rows[2]).map(|row| row.len()), Some(1));

        let data = value::list_new(vec![int(1), int(2), int(3)]);
        let selectors = value::list_new(vec![int(1), int(0), int(1)]);
        let compressed = iter_new_compress(data, selectors);
        assert_eq!(take_all(compressed), vec![int(1), int(3)]);
        assert!(!exc::pending());
    }

    // Range iterators.

    #[test]
    fn forward_range_promotes_members_beyond_the_tagged_integer_range() {
        exc::init();
        let start = -(1i64 << 62);
        let range = value::range_new(start, start + 3, 1);
        let values = take_all(iter_new(range));
        assert_eq!(values.len(), 3);
        for (offset, value) in values.iter().enumerate() {
            let expected = num_bigint::BigInt::from(start + offset as i64);
            assert_eq!(value::as_bigint(*value), Some(&expected), "member {offset}");
        }
        assert!(!exc::pending());
    }

    #[test]
    fn reversed_range_is_lazy_and_exact_for_huge_bounds() {
        exc::init();
        // 2**33 members: materialising them (the old `reversed` bug) needs
        // 64 GiB. The lazy walk must start instantly and yield the last
        // member first.
        let range = value::range_new(-(1i64 << 32), 1i64 << 32, 1);
        let iterator = iter_new_reversed_range(range);
        assert_eq!(length_hint(iterator), Some(2usize << 32));
        let mut out = 0;
        assert_eq!(iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some((1i64 << 32) - 1));
        assert_eq!(iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some((1i64 << 32) - 2));
        assert!(!exc::pending());

        // `__setstate__` repositions the walk (CPython's `reversed(range)`
        // reduce restores the same index).
        if let Some(state) = value::iter_state_mut(iterator) {
            state.index = 3;
        }
        assert_eq!(length_hint(iterator), Some((2usize << 32) - 3));
        assert_eq!(iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some((1i64 << 32) - 4));
        assert!(!exc::pending());
    }

    #[test]
    fn reversed_range_handles_lengths_beyond_i64() {
        exc::init();
        let range = value::range_new(i64::MIN, i64::MAX, 1);
        let iterator = iter_new_reversed_range(range);
        // `2**64 - 1` members, exactly `usize::MAX`: the hint saturates on the
        // `usize` conversion while the walk itself stays exact.
        assert_eq!(length_hint(iterator), Some(usize::MAX));
        let mut out = 0;
        assert_eq!(iter_next(iterator, &mut out), 1);
        // The last member is `i64::MAX - 1`, outside the tagged range.
        let expected = num_bigint::BigInt::from(i64::MAX - 1);
        assert_eq!(value::as_bigint(out), Some(&expected));
        assert!(!exc::pending());
    }

    #[test]
    fn reversed_range_pickle_roundtrip_keeps_the_position() {
        exc::init();
        let range = value::range_new(10, 20, 2);
        let iterator = iter_new_reversed_range(range);
        let mut out = 0;
        assert_eq!(iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some(18));
        let bytes = crate::serialize::encode(iterator, false).expect("encodable");
        let restored = crate::serialize::decode(&bytes, false).expect("valid payload");
        assert_eq!(
            value::as_range(reversed_range_source(restored).expect("reversed range")),
            Some((10, 20, 2))
        );
        // The decoded iterator resumes at the second member, lazily.
        assert_eq!(length_hint(restored), Some(4));
        assert_eq!(take_all(restored), vec![int(16), int(14), int(12), int(10)]);
        assert!(!exc::pending());
    }

    /// `__reduce__` publishes the CPython iterator state: an exhausted
    /// sequence iterator names its empty sequence, a range iterator names a
    /// fresh range from the current position with a `None` index, and a
    /// reversed list iterator uses the canonical `reversed` builtin.
    #[test]
    fn reduce_matches_cpython_iterator_shapes() {
        exc::init();
        let iter_fn = value::builtin_function_new(hydro_ir::Builtin::Iter);
        let exhausted = |iterator: i64| {
            let mut out = 0;
            while iter_next(iterator, &mut out) == 1 {}
            reduce_value(iterator)
        };

        let reduced = exhausted(iter_of(value::str_from_bytes(b"xyz")));
        let outer = value::as_tuple(reduced).expect("2-tuple");
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0], iter_fn);
        let args = value::as_tuple(outer[1]).expect("args");
        assert_eq!(args.len(), 1);
        assert_eq!(value::as_str(args[0]), Some(""));

        let reduced = exhausted(iter_of(value::list_new(vec![int(1), int(2)])));
        let outer = value::as_tuple(reduced).expect("2-tuple");
        assert_eq!(outer[0], iter_fn);
        let args = value::as_tuple(outer[1]).expect("args");
        assert_eq!(value::as_list(args[0]), Some(&[][..]));

        // A tuple iterator reports the empty tuple as its dead sequence.
        let reduced = exhausted(iter_of(value::tuple_new(vec![int(1)])));
        let args = value::as_tuple(value::as_tuple(reduced).unwrap()[1]).unwrap();
        assert_eq!(args.len(), 1);
        assert_eq!(value::as_tuple(args[0]), Some(&[][..]));

        // A range iterator re-bases the range at the current member.
        let range_iterator = iter_of(value::range_new(10, 20, 2));
        let mut out = 0;
        assert_eq!(iter_next(range_iterator, &mut out), 1);
        let reduced = reduce_value(range_iterator);
        let outer = value::as_tuple(reduced).expect("3-tuple");
        assert_eq!(outer.len(), 3);
        assert_eq!(outer[0], iter_fn);
        assert_eq!(
            value::as_range(value::as_tuple(outer[1]).unwrap()[0]),
            Some((12, 20, 2))
        );
        assert_eq!(outer[2], NONE);

        let reduced = exhausted(iter_of(value::range_new(10, 20, 2)));
        let outer = value::as_tuple(reduced).expect("3-tuple");
        assert_eq!(
            value::as_range(value::as_tuple(outer[1]).unwrap()[0]),
            Some((20, 20, 2))
        );
        assert_eq!(outer[2], NONE);

        // `reversed(list)` reduces through the canonical `reversed` value.
        let reversed_fn = value::builtin_function_new(hydro_ir::Builtin::Reversed);
        let reduced = exhausted(iter_new_reversed_list(value::list_new(vec![int(1)])));
        let outer = value::as_tuple(reduced).expect("2-tuple");
        assert_eq!(outer[0], reversed_fn);
        let args = value::as_tuple(outer[1]).expect("args");
        assert_eq!(value::as_list(args[0]), Some(&[][..]));
        assert!(!exc::pending());
    }

    #[test]
    fn reversed_range_setstate_matches_cpython() {
        exc::init();
        // `test_range.test_iterator_setstate`: reversed(range(10, 20, 2))
        // positioned at 3 yields 12, 10.
        let iterator = iter_new_reversed_range(value::range_new(10, 20, 2));
        if let Some(state) = value::iter_state_mut(iterator) {
            state.index = 3;
        }
        assert_eq!(take_all(iterator), vec![int(12), int(10)]);
        assert!(!exc::pending());
    }

    #[test]
    fn stdin_lines_keep_newlines_and_end_at_eof() {
        let mut input = std::io::Cursor::new(b"a\n\nb".to_vec());
        assert_eq!(
            read_stream_line(&mut input).unwrap().as_deref(),
            Some("a\n")
        );
        assert_eq!(read_stream_line(&mut input).unwrap().as_deref(), Some("\n"));
        assert_eq!(read_stream_line(&mut input).unwrap().as_deref(), Some("b"));
        assert_eq!(read_stream_line(&mut input).unwrap(), None);
        // End of file stays at end of file.
        assert_eq!(read_stream_line(&mut input).unwrap(), None);
    }

    #[test]
    fn std_stream_iteration_accepts_stdin_and_rejects_output() {
        exc::init();
        let iterator = iter_new(value::std_stream_new(0));
        assert_eq!(value::type_name(iterator), "iterator");
        assert!(!exc::pending());

        for fd in [1, 2] {
            exc::init();
            let iterator = iter_new(value::std_stream_new(fd));
            let mut out = 0;
            assert_eq!(iter_next(iterator, &mut out), 0);
            assert_eq!(exc::pending_tag(), exc::OS_ERROR as i64);
            assert_eq!(value::to_string(exc::pending_value()), "not readable");
        }
    }

    #[test]
    fn standard_streams_report_the_text_io_wrapper_class() {
        exc::init();
        let stdin = value::std_stream_new(0);
        let class = crate::modules::io_file_class(value::FileClass::TextIOWrapper);
        assert_eq!(value::type_class(stdin), class);
        assert_eq!(value::type_name(stdin), "TextIOWrapper");
        // `isinstance` walks the real `io` hierarchy through that class.
        let text_io_base = value::class_mro(class)
            .into_iter()
            .find(|&candidate| value::class_display_name(candidate) == Some("TextIOBase"))
            .expect("TextIOBase in the TextIOWrapper MRO");
        assert_eq!(
            crate::core::builtins::isinstance(stdin, text_io_base),
            value::TRUE
        );
    }
}

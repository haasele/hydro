//! `heapq` / `_heapq`: min-heap operations over Python lists.
//!
//! The heap algorithms follow CPython's `_heapq`: `heappush` sifts the new
//! item up toward the root, while `heappop`/`heapreplace` move the last item
//! to the root and sift it down. Exact ints/bools, floats, strings and tuples
//! of those use a native ordering fast path; every other operand pair falls
//! back to `ops::binop`, so comparison errors propagate and no input can
//! panic.
//!
//! `nlargest`/`nsmallest` decorate each element with its key exactly once and
//! keep at most `n` candidates in a bounded heap, preferring earlier elements
//! when keys compare equal.

use super::ModuleDef;

use std::cell::Cell;
use std::cmp::Ordering;

use crate::exc::{self, INDEX_ERROR, TYPE_ERROR};
use crate::value::{self, NONE};
use crate::{builtins, heap as gc, iter, ops};

/// One heap entry. `key` drives the heap ordering; `order` is the element's
/// original position, used to keep ties stable (and to evict later elements
/// first in `nlargest`/`nsmallest`); `item` is the value returned to Python.
#[derive(Clone, Copy)]
struct Entry {
    key: i64,
    order: i64,
    item: i64,
}

/// Ordering used by heap operations. `Min` is the ordinary min-heap;
/// `Max` reverses the key comparison for `nsmallest`'s bounded heap.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeapKind {
    Min,
    Max,
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn index_error() -> i64 {
    exc::raise_with_message(INDEX_ERROR, "index out of range")
}

/// `a < b` with a pending exception surfaced as `Err`.
fn compare(op: u32, a: i64, b: i64) -> Result<bool, i64> {
    let result = ops::binop(op, a, b);
    if exc::pending() {
        Err(result)
    } else {
        Ok(value::truthy(result))
    }
}

/// Native ordering result for a pair of values.
#[derive(Clone, Copy)]
enum FastCmp {
    Ordered(Ordering),
    /// A numeric NaN comparison, where every ordering operator is false.
    Unordered,
    /// Rich comparison must decide (subclass, big int, incompatible pair, or
    /// user object).
    Fallback,
}

/// Maximum tuple nesting tried natively; deeper tuples use rich comparison so
/// the existing recursion-limit handling stays authoritative.
const FAST_TUPLE_DEPTH: usize = 32;

/// Exact immediate integer, treating `True`/`False` as `1`/`0`. Scalar
/// subclass instances are excluded so their overridden comparisons still run.
#[inline]
fn plain_integer(v: i64) -> Option<i64> {
    if value::is_int(v) {
        return Some(v >> 3);
    }
    if v == value::TRUE {
        Some(1)
    } else if v == value::FALSE {
        Some(0)
    } else {
        None
    }
}

/// Exact plain tuple, excluding tuple subclass instances.
fn plain_tuple(v: i64) -> Option<&'static [i64]> {
    let items = value::as_tuple(v)?;
    if value::as_instance(v).is_some() {
        None
    } else {
        Some(items)
    }
}

fn numeric_fast_cmp(order: Option<Ordering>) -> FastCmp {
    match order {
        Some(order) => FastCmp::Ordered(order),
        None => FastCmp::Unordered,
    }
}

/// Native ordering for exact ints/bools/floats/strs and tuples of them.
/// `Fallback` keeps rich comparison authoritative for subclasses, heap
/// bigints, incompatible operand pairs, and containers with user objects.
fn fast_cmp(a: i64, b: i64, depth: usize) -> FastCmp {
    if let Some(left) = plain_integer(a) {
        if let Some(right) = plain_integer(b) {
            return FastCmp::Ordered(left.cmp(&right));
        }
        if let Some(right) = value::as_plain_float(b) {
            return numeric_fast_cmp(ops::cmp_num(
                value::Num::Int(left),
                value::Num::Float(right),
            ));
        }
        return FastCmp::Fallback;
    }
    if let Some(left) = value::as_plain_float(a) {
        if let Some(right) = plain_integer(b) {
            return numeric_fast_cmp(ops::cmp_num(
                value::Num::Float(left),
                value::Num::Int(right),
            ));
        }
        if let Some(right) = value::as_plain_float(b) {
            return numeric_fast_cmp(left.partial_cmp(&right));
        }
        return FastCmp::Fallback;
    }
    if let (Some(left), Some(right)) =
        (value::plain_str_data(a), value::plain_str_data(b))
    {
        // UTF-8 byte order equals Python's Unicode scalar order.
        return FastCmp::Ordered(left.as_str().cmp(right.as_str()));
    }
    if depth < FAST_TUPLE_DEPTH {
        if let (Some(left), Some(right)) = (plain_tuple(a), plain_tuple(b)) {
            for (&left_item, &right_item) in left.iter().zip(right) {
                match fast_cmp(left_item, right_item, depth + 1) {
                    FastCmp::Ordered(Ordering::Equal) => {}
                    FastCmp::Ordered(order) => return FastCmp::Ordered(order),
                    FastCmp::Unordered => return FastCmp::Unordered,
                    FastCmp::Fallback => return FastCmp::Fallback,
                }
            }
            return FastCmp::Ordered(left.len().cmp(&right.len()));
        }
    }
    FastCmp::Fallback
}

/// `a < b` for heap ordering, or `None` when rich comparison must decide.
#[inline]
fn fast_order_less(a: i64, b: i64, kind: HeapKind) -> Option<bool> {
    let (left, right) = match kind {
        HeapKind::Min => (a, b),
        HeapKind::Max => (b, a),
    };
    if let (Some(left), Some(right)) = (plain_integer(left), plain_integer(right)) {
        return Some(left < right);
    }
    if let (Some(left), Some(right)) = (value::as_plain_float(left), value::as_plain_float(right)) {
        return Some(left < right);
    }
    match fast_cmp(left, right, 0) {
        FastCmp::Ordered(Ordering::Less) => Some(true),
        FastCmp::Ordered(_) | FastCmp::Unordered => Some(false),
        FastCmp::Fallback => None,
    }
}

#[derive(Clone, Copy)]
enum TimerClass {
    Unresolved,
    Missing,
    Class(i64),
}

/// Comparison context for one heap operation.
///
/// Resolves `asyncio.events.TimerHandle` lazily on the first rich comparison
/// and caches the lookup. Pure scalar operations never touch globals. Only
/// exact instances of that resolved class take the special `_when` path;
/// subclasses (which may override any comparison) keep ordinary dispatch.
#[derive(Clone)]
struct Comparer {
    timer_class: Cell<TimerClass>,
}

impl Comparer {
    fn resolve() -> Self {
        Self {
            timer_class: Cell::new(TimerClass::Unresolved),
        }
    }

    fn lookup_timer_class(&self) -> Option<i64> {
        match self.timer_class.get() {
            TimerClass::Class(class) => Some(class),
            TimerClass::Missing => None,
            TimerClass::Unresolved => {
                let resolved = crate::core::globals::lookup("asyncio.events", "TimerHandle")
                    .filter(|&class| value::as_class(class).is_some());
                match resolved {
                    Some(class) => {
                        self.timer_class.set(TimerClass::Class(class));
                        Some(class)
                    }
                    None => {
                        self.timer_class.set(TimerClass::Missing);
                        None
                    }
                }
            }
        }
    }

    fn compare(&self, op: u32, a: i64, b: i64) -> Result<bool, i64> {
        if op == ops::OP_LT {
            if let Some(timer_class) = self.lookup_timer_class() {
                if value::instance_class_value(a) == Some(timer_class)
                    && value::instance_class_value(b) == Some(timer_class)
                {
                    if let (Some(left), Some(right)) = (
                        value::instance_attr(a, "_when"),
                        value::instance_attr(b, "_when"),
                    ) {
                        let result = ops::binop(ops::OP_LT, left, right);
                        return if exc::pending() {
                            Err(result)
                        } else {
                            Ok(value::truthy(result))
                        };
                    }
                }
            }
        }
        compare(op, a, b)
    }
}

/// Compares two keys: `Some(Less)`/`Some(Greater)` for a strict order and
/// `None` when neither operand is less (equal or unordered, like NaN).
fn key_order(a: i64, b: i64, comparer: &Comparer) -> Result<Option<Ordering>, i64> {
    if let (Some(left), Some(right)) = (plain_integer(a), plain_integer(b)) {
        return Ok(match left.cmp(&right) {
            Ordering::Less => Some(Ordering::Less),
            Ordering::Greater => Some(Ordering::Greater),
            Ordering::Equal => None,
        });
    }
    match fast_cmp(a, b, 0) {
        FastCmp::Ordered(Ordering::Less) => return Ok(Some(Ordering::Less)),
        FastCmp::Ordered(Ordering::Greater) => return Ok(Some(Ordering::Greater)),
        FastCmp::Ordered(Ordering::Equal) | FastCmp::Unordered => return Ok(None),
        FastCmp::Fallback => {}
    }
    if comparer.compare(ops::OP_LT, a, b)? {
        return Ok(Some(Ordering::Less));
    }
    if comparer.compare(ops::OP_LT, b, a)? {
        return Ok(Some(Ordering::Greater));
    }
    Ok(None)
}

/// Heap ordering. Equal keys order later elements as "smaller" so they sit at
/// the root and are the first to be replaced, keeping earlier ties.
fn heap_less(a: &Entry, b: &Entry, kind: HeapKind, comparer: &Comparer) -> Result<bool, i64> {
    match key_order(a.key, b.key, comparer)? {
        Some(Ordering::Less) => Ok(kind == HeapKind::Min),
        Some(Ordering::Greater) => Ok(kind == HeapKind::Max),
        Some(Ordering::Equal) | None => Ok(a.order > b.order),
    }
}

/// Heap ordering for the ordinary operations: `true` when `a` belongs closer
/// to the root than `b`. `Max` reverses the comparison, matching CPython's
/// `_siftdown_max`/`_siftup_max` (`parent < newitem`).
fn order_less(a: i64, b: i64, kind: HeapKind, comparer: &Comparer) -> Result<bool, i64> {
    match fast_order_less(a, b, kind) {
        Some(result) => Ok(result),
        None => match kind {
            HeapKind::Min => comparer.compare(ops::OP_LT, a, b),
            HeapKind::Max => comparer.compare(ops::OP_LT, b, a),
        },
    }
}

/// The Python list a heap operation mutates.
///
/// CPython's Python implementation reads and writes `heap[i]` step by step, so
/// a user comparison that clears the list makes the next indexed access raise
/// `IndexError`. Working on a copy would hide that mutation; the scalar fast
/// path borrows the payload only while no user code can run, and every rich
/// comparison resumes against the live list.
struct HeapList {
    value: i64,
}

impl HeapList {
    fn len(&self) -> usize {
        value::as_list(self.value).map_or(0, |items| items.len())
    }

    fn get(&self, index: usize) -> Result<i64, i64> {
        value::as_list(self.value)
            .and_then(|items| items.get(index))
            .copied()
            .ok_or_else(index_error)
    }

    fn set(&self, index: usize, item: i64) -> Result<(), i64> {
        let Some(mut items) = value::list_items_mut(self.value) else {
            return Err(type_error("heap argument must be a list"));
        };
        if index >= items.len() {
            return Err(index_error());
        }
        items[index] = item;
        gc::write_barrier_edge(self.value, item);
        Ok(())
    }

    fn push(&self, item: i64) -> Result<(), i64> {
        let Some(mut items) = value::list_items_mut(self.value) else {
            return Err(type_error("heap argument must be a list"));
        };
        items.push(item);
        gc::write_barrier_edge(self.value, item);
        Ok(())
    }

    fn pop(&self) -> Result<i64, i64> {
        let Some(mut items) = value::list_items_mut(self.value) else {
            return Err(type_error("heap argument must be a list"));
        };
        items.pop().ok_or_else(index_error)
    }
}

/// Entry-array sift used by the bounded heaps of `nlargest`/`nsmallest`.
/// These heaps are private copies, so mutation detection is unnecessary.
fn entry_sift_down(
    entries: &mut [Entry],
    start: usize,
    mut pos: usize,
    kind: HeapKind,
    comparer: &Comparer,
) -> Result<(), i64> {
    let new_item = entries[pos];
    while pos > start {
        let parent = (pos - 1) / 2;
        if heap_less(&new_item, &entries[parent], kind, comparer)? {
            entries[pos] = entries[parent];
            pos = parent;
        } else {
            break;
        }
    }
    entries[pos] = new_item;
    Ok(())
}

fn entry_sift_up(entries: &mut [Entry], pos: usize, kind: HeapKind, comparer: &Comparer) -> Result<(), i64> {
    let end = entries.len();
    let start = pos;
    let new_item = entries[pos];
    let mut pos = pos;
    let mut child = 2 * pos + 1;
    while child < end {
        let right = child + 1;
        if right < end && !heap_less(&entries[child], &entries[right], kind, comparer)? {
            child = right;
        }
        entries[pos] = entries[child];
        pos = child;
        child = 2 * pos + 1;
    }
    entries[pos] = new_item;
    entry_sift_down(entries, start, pos, kind, comparer)
}

fn entry_heapify(entries: &mut [Entry], kind: HeapKind, comparer: &Comparer) -> Result<(), i64> {
    for pos in (0..entries.len() / 2).rev() {
        entry_sift_up(entries, pos, kind, comparer)?;
    }
    Ok(())
}

fn entry_heap_replace(entries: &mut [Entry], item: Entry, kind: HeapKind, comparer: &Comparer) -> Result<Entry, i64> {
    if entries.is_empty() {
        return Err(index_error());
    }
    let result = entries[0];
    entries[0] = item;
    entry_sift_up(entries, 0, kind, comparer)?;
    Ok(result)
}

enum FastDownOutcome {
    Done,
    Fallback(usize),
}

/// Native sift toward the root over the borrowed list payload. A fallback
/// leaves the hole at `pos` for the live continuation, with no user code run
/// yet and the earlier scalar moves already identical to the live path.
fn fast_sift_down_hole(
    items: &mut [i64],
    owner: i64,
    start: usize,
    mut pos: usize,
    new_item: i64,
    kind: HeapKind,
) -> Result<FastDownOutcome, i64> {
    while pos > start {
        let parent_pos = (pos - 1) / 2;
        let Some(parent) = items.get(parent_pos).copied() else {
            return Err(index_error());
        };
        match fast_order_less(new_item, parent, kind) {
            Some(true) => {
                let Some(slot) = items.get_mut(pos) else {
                    return Err(index_error());
                };
                *slot = parent;
                pos = parent_pos;
            }
            Some(false) => break,
            None => return Ok(FastDownOutcome::Fallback(pos)),
        }
    }
    let Some(slot) = items.get_mut(pos) else {
        return Err(index_error());
    };
    *slot = new_item;
    gc::write_barrier_edge(owner, new_item);
    Ok(FastDownOutcome::Done)
}

/// State where a native sift switches to live rich comparisons.
enum UpSiftResume {
    Down {
        start: usize,
        end: usize,
        pos: usize,
        child: usize,
        new_item: i64,
    },
    Up {
        start: usize,
        pos: usize,
        new_item: i64,
    },
}

enum FastUpOutcome {
    Done,
    Fallback(UpSiftResume),
}

/// CPython's `_siftup`: move the smaller children up to a leaf, then sift the
/// displaced item back toward `start`, over one borrowed payload until a
/// non-scalar comparison appears.
fn fast_sift_up_loop(
    items: &mut [i64],
    owner: i64,
    start: usize,
    mut pos: usize,
    end: usize,
    new_item: i64,
    kind: HeapKind,
) -> Result<FastUpOutcome, i64> {
    let mut child = 2 * pos + 1;
    while child < end {
        let right = child + 1;
        if right < end {
            let Some(left_item) = items.get(child).copied() else {
                return Err(index_error());
            };
            let Some(right_item) = items.get(right).copied() else {
                return Err(index_error());
            };
            match fast_order_less(left_item, right_item, kind) {
                Some(true) => {}
                Some(false) => child = right,
                None => {
                    return Ok(FastUpOutcome::Fallback(UpSiftResume::Down {
                        start,
                        end,
                        pos,
                        child,
                        new_item,
                    }))
                }
            }
        }
        let Some(moved) = items.get(child).copied() else {
            return Err(index_error());
        };
        let Some(slot) = items.get_mut(pos) else {
            return Err(index_error());
        };
        *slot = moved;
        pos = child;
        child = 2 * pos + 1;
    }
    let Some(slot) = items.get_mut(pos) else {
        return Err(index_error());
    };
    *slot = new_item;
    gc::write_barrier_edge(owner, new_item);
    while pos > start {
        let parent_pos = (pos - 1) / 2;
        let Some(parent) = items.get(parent_pos).copied() else {
            return Err(index_error());
        };
        match fast_order_less(new_item, parent, kind) {
            Some(true) => {
                let Some(slot) = items.get_mut(pos) else {
                    return Err(index_error());
                };
                *slot = parent;
                pos = parent_pos;
            }
            Some(false) => break,
            None => {
                return Ok(FastUpOutcome::Fallback(UpSiftResume::Up {
                    start,
                    pos,
                    new_item,
                }))
            }
        }
    }
    let Some(slot) = items.get_mut(pos) else {
        return Err(index_error());
    };
    *slot = new_item;
    gc::write_barrier_edge(owner, new_item);
    Ok(FastUpOutcome::Done)
}

/// Sift `new_item` toward the root, reading and writing the live list only if
/// a rich comparison is needed.
fn sift_down_from(
    heap: &HeapList,
    start: usize,
    pos: usize,
    new_item: i64,
    kind: HeapKind,
    comparer: &Comparer,
) -> Result<(), i64> {
    let outcome = match value::list_items_mut(heap.value) {
        Some(mut items) => {
            fast_sift_down_hole(items.as_mut_slice(), heap.value, start, pos, new_item, kind)?
        }
        None => FastDownOutcome::Fallback(pos),
    };
    match outcome {
        FastDownOutcome::Done => Ok(()),
        FastDownOutcome::Fallback(resume_pos) => {
            let mut pos = resume_pos;
            while pos > start {
                let parent_pos = (pos - 1) / 2;
                let parent = heap.get(parent_pos)?;
                if order_less(new_item, parent, kind, comparer)? {
                    heap.set(pos, parent)?;
                    pos = parent_pos;
                } else {
                    break;
                }
            }
            heap.set(pos, new_item)
        }
    }
}

/// Continues a native sift on the live list after it stopped at a rich
/// comparison.
fn resume_sift_up(
    heap: &HeapList,
    resume: UpSiftResume,
    kind: HeapKind,
    comparer: &Comparer,
) -> Result<(), i64> {
    match resume {
        UpSiftResume::Down {
            start,
            end,
            pos,
            child,
            new_item,
        } => {
            let mut pos = pos;
            let mut child = child;
            while child < end {
                let right = child + 1;
                if right < end {
                    let left_item = heap.get(child)?;
                    let right_item = heap.get(right)?;
                    if !order_less(left_item, right_item, kind, comparer)? {
                        child = right;
                    }
                }
                let moved = heap.get(child)?;
                heap.set(pos, moved)?;
                pos = child;
                child = 2 * pos + 1;
            }
            heap.set(pos, new_item)?;
            sift_down_from(heap, start, pos, new_item, kind, comparer)
        }
        UpSiftResume::Up { start, pos, new_item } => {
            sift_down_from(heap, start, pos, new_item, kind, comparer)
        }
    }
}

#[cfg(test)]
fn sift_down(heap: &HeapList, start: usize, pos: usize, kind: HeapKind) -> Result<(), i64> {
    let comparer = Comparer::resolve();
    let new_item = heap.get(pos)?;
    sift_down_from(heap, start, pos, new_item, kind, &comparer)
}

fn sift_up(heap: &HeapList, pos: usize, kind: HeapKind, comparer: &Comparer) -> Result<(), i64> {
    let end = heap.len();
    let new_item = heap.get(pos)?;
    sift_up_with_end(heap, pos, end, new_item, kind, comparer)
}

fn sift_up_with_end(
    heap: &HeapList,
    pos: usize,
    end: usize,
    new_item: i64,
    kind: HeapKind,
    comparer: &Comparer,
) -> Result<(), i64> {
    let outcome = match value::list_items_mut(heap.value) {
        Some(mut items) => {
            fast_sift_up_loop(items.as_mut_slice(), heap.value, pos, pos, end, new_item, kind)?
        }
        None => FastUpOutcome::Fallback(UpSiftResume::Down {
            start: pos,
            end,
            pos,
            child: 2 * pos + 1,
            new_item,
        }),
    };
    match outcome {
        FastUpOutcome::Done => Ok(()),
        FastUpOutcome::Fallback(resume) => resume_sift_up(heap, resume, kind, comparer),
    }
}

fn heap_push(heap: &HeapList, item: i64, kind: HeapKind, comparer: &Comparer) -> Result<(), i64> {
    heap.push(item)?;
    let pos = heap.len() - 1;
    sift_down_from(heap, 0, pos, item, kind, comparer)
}

fn heap_pop(heap: &HeapList, kind: HeapKind, comparer: &Comparer) -> Result<i64, i64> {
    let last = heap.pop()?;
    if heap.len() == 0 {
        return Ok(last);
    }
    let result = heap.get(0)?;
    heap.set(0, last)?;
    sift_up_with_end(heap, 0, heap.len(), last, kind, comparer)?;
    Ok(result)
}

fn heap_replace(heap: &HeapList, item: i64, kind: HeapKind, comparer: &Comparer) -> Result<i64, i64> {
    let result = heap.get(0)?;
    heap.set(0, item)?;
    sift_up_with_end(heap, 0, heap.len(), item, kind, comparer)?;
    Ok(result)
}

fn heap_pushpop(heap: &HeapList, item: i64, kind: HeapKind, comparer: &Comparer) -> Result<i64, i64> {
    if heap.len() > 0 && order_less(heap.get(0)?, item, kind, comparer)? {
        let result = heap.get(0)?;
        heap.set(0, item)?;
        sift_up_with_end(heap, 0, heap.len(), item, kind, comparer)?;
        Ok(result)
    } else {
        Ok(item)
    }
}

enum FastHeapifyOutcome {
    Done,
    Fallback {
        position: usize,
        resume: UpSiftResume,
    },
}

fn try_fast_heapify(
    items: &mut [i64],
    owner: i64,
    len: usize,
    kind: HeapKind,
) -> Result<FastHeapifyOutcome, i64> {
    for position in (0..len / 2).rev() {
        let end = items.len();
        let Some(new_item) = items.get(position).copied() else {
            return Err(index_error());
        };
        match fast_sift_up_loop(items, owner, position, position, end, new_item, kind)? {
            FastUpOutcome::Done => {}
            FastUpOutcome::Fallback(resume) => {
                return Ok(FastHeapifyOutcome::Fallback { position, resume });
            }
        }
    }
    Ok(FastHeapifyOutcome::Done)
}

fn heapify(heap: &HeapList, kind: HeapKind, comparer: &Comparer) -> Result<(), i64> {
    let len = heap.len();
    let outcome = match value::list_items_mut(heap.value) {
        Some(mut items) => {
            try_fast_heapify(items.as_mut_slice(), heap.value, len, kind)?
        }
        None => {
            for pos in (0..len / 2).rev() {
                sift_up(heap, pos, kind, comparer)?;
            }
            return Ok(());
        }
    };
    match outcome {
        FastHeapifyOutcome::Done => Ok(()),
        FastHeapifyOutcome::Fallback { position, resume } => {
            resume_sift_up(heap, resume, kind, comparer)?;
            for pos in (0..position).rev() {
                sift_up(heap, pos, kind, comparer)?;
            }
            Ok(())
        }
    }
}

fn heap_operation(function: &str, args: &[i64]) -> i64 {
    let Some(&heap_value) = args.first() else {
        return type_error("heap argument must be a list");
    };
    if value::as_list(heap_value).is_none() {
        return type_error("heap argument must be a list");
    }
    let item = args.get(1).copied().unwrap_or(NONE);
    let heap = HeapList { value: heap_value };
    // Python 3.14 adds the max-heap spellings: `heappush_max` and friends are
    // the ordinary operations on a max-heap (`HeapKind::Max`), while
    // `heapify_max`/`heappop_max` keep their single-argument shape.
    let kind = if function.ends_with("_max") {
        HeapKind::Max
    } else {
        HeapKind::Min
    };
    let base = function.strip_suffix("_max").unwrap_or(function);
    let comparer = Comparer::resolve();
    match base {
        "heappush" => match heap_push(&heap, item, kind, &comparer) {
            Ok(()) => NONE,
            Err(error) => error,
        },
        "heappop" => match heap_pop(&heap, kind, &comparer) {
            Ok(item) => item,
            Err(error) => error,
        },
        "heapify" => match heapify(&heap, kind, &comparer) {
            Ok(()) => NONE,
            Err(error) => error,
        },
        "heappushpop" => match heap_pushpop(&heap, item, kind, &comparer) {
            Ok(item) => item,
            Err(error) => error,
        },
        "heapreplace" => match heap_replace(&heap, item, kind, &comparer) {
            Ok(item) => item,
            Err(error) => error,
        },
        _ => type_error(&format!("module 'heapq' has no attribute '{function}'")),
    }
}

/// Validates the optional `key` argument.
fn callable_key(argument: i64) -> Result<(), i64> {
    if argument == NONE
        || value::as_function(argument).is_some()
        || value::as_class(argument).is_some()
        || value::as_ext_function(argument).is_some()
        || crate::modules::extension::ext_object_is_callable(argument)
    {
        return Ok(());
    }
    Err(type_error(&format!(
        "key must be callable, not {}",
        value::type_name(argument)
    )))
}

fn keyed(key: i64, item: i64) -> Result<i64, i64> {
    if key == NONE {
        return Ok(item);
    }
    let arguments = [item];
    let result = builtins::call(key, 1, arguments.as_ptr());
    if exc::pending() {
        Err(NONE)
    } else {
        Ok(result)
    }
}

/// Materialises an iterable into a rooted list, so every element stays alive
/// while later key calls allocate.
fn collect_items(iterable: i64) -> Result<i64, i64> {
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return Err(NONE);
    }
    let result = value::list_new(Vec::new());
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            gc::write_barrier_edge(result, item);
        }
    }
    Ok(result)
}

/// Computes one key per element and roots them in a list for the same reason.
fn decorate_keys(items: &[i64], key: i64) -> Result<i64, i64> {
    let keys = value::list_new(Vec::new());
    for &item in items {
        let computed = keyed(key, item)?;
        if let Some(mut stored) = value::list_items_mut(keys) {
            stored.push(computed);
            gc::write_barrier_edge(keys, computed);
        }
    }
    Ok(keys)
}

/// Final ordering: `nlargest` descending, `nsmallest` ascending, with equal
/// keys keeping their original order.
fn output_less(a: &Entry, b: &Entry, largest: bool, comparer: &Comparer) -> Result<bool, i64> {
    match key_order(a.key, b.key, comparer)? {
        Some(Ordering::Less) => Ok(!largest),
        Some(Ordering::Greater) => Ok(largest),
        Some(Ordering::Equal) | None => Ok(a.order < b.order),
    }
}

fn merge_sort(mut entries: Vec<Entry>, largest: bool, comparer: &Comparer) -> Result<Vec<Entry>, i64> {
    let len = entries.len();
    if len <= 1 {
        return Ok(entries);
    }
    let right = entries.split_off(len / 2);
    let left = merge_sort(entries, largest, comparer)?;
    let right = merge_sort(right, largest, comparer)?;
    let mut merged = Vec::with_capacity(len);
    let (mut i, mut j) = (0usize, 0usize);
    while i < left.len() && j < right.len() {
        if output_less(&right[j], &left[i], largest, comparer)? {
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

fn n_argument(argument: i64) -> Result<i64, i64> {
    match value::as_integer(argument) {
        Some(n) => Ok(n),
        None => Err(type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(argument)
        ))),
    }
}

fn nlargest_nsmallest(args: &[i64], largest: bool) -> i64 {
    let Some(&n_arg) = args.first() else {
        return type_error("missing required argument 'n'");
    };
    let Some(&iterable) = args.get(1) else {
        return type_error("missing required argument 'iterable'");
    };
    let n = match n_argument(n_arg) {
        Ok(n) => n,
        Err(error) => return error,
    };
    if n <= 0 {
        return value::list_new(Vec::new());
    }
    let n = n as usize;
    let key = args.get(2).copied().unwrap_or(NONE);
    if let Err(error) = callable_key(key) {
        return error;
    }
    let items_value = match collect_items(iterable) {
        Ok(items) => items,
        Err(error) => return error,
    };
    let items = match value::as_list(items_value) {
        Some(items) => items.to_vec(),
        None => Vec::new(),
    };
    if items.is_empty() {
        return value::list_new(Vec::new());
    }
    let keys_value = match decorate_keys(&items, key) {
        Ok(keys) => keys,
        Err(error) => return error,
    };
    let keys = match value::as_list(keys_value) {
        Some(keys) => keys.to_vec(),
        None => Vec::new(),
    };
    let mut entries: Vec<Entry> = items
        .iter()
        .enumerate()
        .map(|(order, &item)| Entry {
            key: keys.get(order).copied().unwrap_or(item),
            order: order as i64,
            item,
        })
        .collect();
    let kind = if largest {
        HeapKind::Min
    } else {
        HeapKind::Max
    };
    let comparer = Comparer::resolve();
    if n < entries.len() {
        let mut bounded = entries[..n].to_vec();
        if let Err(error) = entry_heapify(&mut bounded, kind, &comparer) {
            return error;
        }
        for &candidate in &entries[n..] {
            let replace = match heap_less(&bounded[0], &candidate, kind, &comparer) {
                Ok(replace) => replace,
                Err(error) => return error,
            };
            if replace {
                if let Err(error) = entry_heap_replace(&mut bounded, candidate, kind, &comparer) {
                    return error;
                }
            }
        }
        entries = bounded;
    }
    let sorted = match merge_sort(entries, largest, &comparer) {
        Ok(sorted) => sorted,
        Err(error) => return error,
    };
    value::list_new(sorted.iter().map(|entry| entry.item).collect())
}

/// `merge(*iterables, key=None, reverse=False)`: one sorted stream over all
/// inputs.
///
/// CPython pulls one element at a time from each input; this runtime has no
/// general lazy iterator over arbitrary user callables, so each input is
/// materialised first (the same limitation as the `itertools` combinators) and
/// the heads are merged. Equal keys keep input order, matching the
/// `order * direction` tiebreaker of CPython's heap entries.
fn merge(args: &[i64], key: i64, reverse: bool) -> i64 {
    if let Err(error) = callable_key(key) {
        return error;
    }
    // One `(items, keys)` pair per input. Both lists are kept alive through
    // `handles` while the result grows.
    let mut sources: Vec<(i64, i64)> = Vec::with_capacity(args.len());
    let mut handles: Vec<i64> = Vec::with_capacity(args.len() * 2);
    for &iterable in args {
        let items = match collect_items(iterable) {
            Ok(items) => items,
            Err(error) => return error,
        };
        let keys = match value::as_list(items) {
            Some(list) => match decorate_keys(list, key) {
                Ok(keys) => keys,
                Err(error) => return error,
            },
            None => NONE,
        };
        handles.push(items);
        handles.push(keys);
        sources.push((items, keys));
    }
    let roots = gc::root_values(&handles);
    let mut positions = vec![0usize; sources.len()];
    let result = value::list_new(Vec::new());
    let comparer = Comparer::resolve();
    let kind = if reverse {
        HeapKind::Max
    } else {
        HeapKind::Min
    };
    loop {
        let mut best: Option<usize> = None;
        for index in 0..sources.len() {
            let (items_list, keys_list) = sources[index];
            let items = value::as_list(items_list).unwrap_or_default();
            if positions[index] >= items.len() {
                continue;
            }
            let Some(current) = best else {
                best = Some(index);
                continue;
            };
            // Each source has its own key list; read the candidate from this
            // source and the incumbent from `current`'s list. Mixing the two
            // lists compared an element against the `None` fallback whenever
            // the incumbent's position was past the candidate's length.
            let left = value::as_list(keys_list)
                .and_then(|keys| keys.get(positions[index]))
                .copied()
                .unwrap_or(NONE);
            let current_keys = value::as_list(sources[current].1).unwrap_or_default();
            let right = current_keys
                .get(positions[current])
                .copied()
                .unwrap_or(NONE);
            let less = order_less(left, right, kind, &comparer);
            match less {
                Ok(true) => best = Some(index),
                Ok(false) => {}
                Err(error) => {
                    gc::release_roots(roots);
                    return error;
                }
            }
        }
        let Some(index) = best else {
            break;
        };
        let (items_list, _) = sources[index];
        let item = value::as_list(items_list)
            .and_then(|items| items.get(positions[index]).copied())
            .unwrap_or(NONE);
        positions[index] += 1;
        if let Some(mut stored) = value::list_items_mut(result) {
            stored.push(item);
            gc::write_barrier_edge(result, item);
        }
    }
    gc::release_roots(roots);
    result
}

/// Dispatches `module.function(...)` calls for `heapq` and `_heapq`.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "heappush" | "heappop" | "heapify" | "heappushpop" | "heapreplace" | "heappush_max"
        | "heappop_max" | "heapify_max" | "heappushpop_max" | "heapreplace_max" => {
            heap_operation(function, args)
        }
        "nlargest" => nlargest_nsmallest(args, true),
        "nsmallest" => nlargest_nsmallest(args, false),
        "merge" => merge(args, NONE, false),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'heapq' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch: `merge` takes the keyword-only `key`/`reverse`
/// parameters, and the other functions declare no keyword names.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function != "merge" {
        if let Some((name, _)) = keywords.first() {
            return type_error(&format!(
                "{function}() got an unexpected keyword argument '{name}'"
            ));
        }
        return call(function, args);
    }
    let mut key = NONE;
    let mut reverse = false;
    for (name, argument) in keywords {
        match name.as_str() {
            "key" => key = *argument,
            "reverse" => {
                reverse = value::truthy(*argument);
                if exc::pending() {
                    return NONE;
                }
            }
            other => {
                return type_error(&format!(
                    "merge() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    merge(args, key, reverse)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
///
/// `heapq` is the pure-Python wrapper that re-exports `_heapq`, so its
/// functions must report `__module__ == '_heapq'`; materialise the `heapq`
/// spelling as the accelerator's function values.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    if module != "heapq" {
        return None;
    }
    // When the accelerator is blocked, importing `heapq` serves the pure
    // Python module, whose functions report `__module__ == 'heapq'`.
    let owner = if super::module_is_blocked("_heapq") {
        "heapq"
    } else {
        "_heapq"
    };
    let spec = hydro_ir::stdlib::module("_heapq")?;
    let function = spec.functions.iter().find(|item| item.name == name)?;
    Some(value::native_function_cached(
        owner,
        function.name,
        function.max_args,
    ))
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    getattr_module: Some(getattr_module),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;


//! `itertools`: CPython's iterator combinators.
//!
//! The stream combinators (`filterfalse`, `chain`/`from_iterable`, `cycle`,
//! `pairwise`, `accumulate`, `starmap`, `compress`, `batched` and
//! `zip_longest`) are lazy iterators implemented by `core::iter`; each step
//! pulls only what the caller asked for, so an infinite source stays usable
//! and `islice(count(), 3)` terminates. `tee` shares the same laziness: a
//! cursor pulls from the source only when it catches up with its saved-items
//! buffer, so `tee(count())` is created without consuming anything and one
//! source step is observed by every cursor. The bounded/combinadic helpers
//! (`permutations`, `combinations`, `product`, `groupby`, `takewhile`,
//! `dropwhile` and `islice`) materialise their result into a list.
//!
//! `repeat` is lazy in both forms: with `times` it is an iterator over one
//! pre-sized block of copies, and without `times` it recycles a one-element
//! `cycle`, so neither form walks a per-copy append loop.
//!
//! Deliberate limitations, all visible in the returned value:
//! * `islice`, `takewhile`, `dropwhile`, `groupby` and the combinadic
//!   families still return lists rather than lazy CPython objects.

use super::ModuleDef;

use crate::builtins;
use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::iter;
use crate::ops;
use crate::value::{self, ParamMeta, NONE};
use hydro_ir::{MethodKind, ParamKind};

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

fn attribute_error(name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module 'itertools' has no attribute '{name}'"),
    )
}

/// Decodes an integer argument, reporting `TypeError` on mismatch.
fn integer_argument(function: &str, position: &str, v: i64) -> Result<i64, i64> {
    match value::as_integer(v) {
        Some(n) => Ok(n),
        None => Err(type_error(&format!(
            "{function}() {position} must be an integer, not {}",
            value::type_name(v)
        ))),
    }
}

/// Decodes an optional integer argument (`None` selects the default).
fn optional_argument(function: &str, position: &str, v: i64) -> Result<Option<i64>, i64> {
    if v == NONE {
        return Ok(None);
    }
    integer_argument(function, position, v).map(Some)
}

/// Appends `item` to `list`, recording the GC edge.
fn push_item(list: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
        crate::heap::write_barrier_edge(list, item);
    }
}

/// Snapshot of a rooted list's elements.
fn snapshot(list: i64) -> Vec<i64> {
    value::as_list(list)
        .map(|items| items.to_vec())
        .unwrap_or_default()
}

/// Dispatches a native `itertools` function. Arity is enforced by the central
/// spec before this point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "islice" => islice(args),
        // Python-2 spellings kept by compatibility layers (`six`). They are
        // aliases of the Python-3 combinators.
        "imap" => iter::iter_new_map(args[0], &args[1..]),
        "izip" => builtins::zip(args.len(), args.as_ptr()),
        "izip_longest" => iter::iter_new_zip_longest(args, NONE),
        "ifilter" => iter::iter_new_filter(args[0], args[1], false),
        "ifilterfalse" | "filterfalse" => iter::iter_new_filter(args[0], args[1], true),
        "chain" => iter::iter_new_chain(args),
        "chain.from_iterable" => iter::iter_new_chain_from_iterable(args[0]),
        "zip_longest" => iter::iter_new_zip_longest(args, NONE),
        "pairwise" => iter::iter_new_pairwise(args[0]),
        "count" => count(args),
        "repeat" => repeat(args),
        "cycle" => iter::iter_new_cycle(args[0]),
        "accumulate" => accumulate_from_args(args),
        "tee" => tee(args),
        "starmap" => iter::iter_new_starmap(args[0], args[1]),
        "compress" => iter::iter_new_compress(args[0], args[1]),
        "batched" => batched_from_args(args, NONE),
        _ => attribute_error(function),
    }
}

/// Keyword-aware dispatch for the combinators whose documented extra
/// parameters are keyword-only (`batched`'s `strict`, `accumulate`'s
/// `initial`) or whose keyword form CPython rejects (`pairwise`).
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "pairwise" if !keywords.is_empty() => {
            return type_error("pairwise() takes no keyword arguments");
        }
        "accumulate" => {
            // `initial` is keyword-only, so the declared slots only cover
            // `iterable`/`func`; append it in the third position.
            let mut bound = args.to_vec();
            for (name, argument) in keywords {
                if name.as_str() != "initial" {
                    return type_error(&format!(
                        "accumulate() got an unexpected keyword argument '{name}'"
                    ));
                }
                if bound.len() > 2 {
                    return type_error("accumulate() got multiple values for argument 'initial'");
                }
                while bound.len() < 2 {
                    bound.push(NONE);
                }
                bound.push(*argument);
            }
            return accumulate_from_args(&bound);
        }
        "batched" => {
            let mut strict = false;
            for (name, argument) in keywords {
                match name.as_str() {
                    "strict" => {
                        strict = value::truthy(*argument);
                        if exc::pending() {
                            return NONE;
                        }
                    }
                    other => {
                        return type_error(&format!(
                            "batched() got an unexpected keyword argument '{other}'"
                        ))
                    }
                }
            }
            return batched_from_args(args, if strict { value::TRUE } else { value::FALSE });
        }
        _ => {}
    }
    if let Some((name, _)) = keywords.first() {
        return type_error(&format!(
            "{function}() got an unexpected keyword argument '{name}'"
        ));
    }
    itertools_call(function, args)
}

/// Runtime values of the `itertools` internals that are types, not functions:
/// `_grouper`, `_tee` and `_tee_dataobject`.
///
/// They carry no callable surface a Python caller may use (CPython's group
/// state is produced internally), but `test_itertools` imports them and checks
/// that the values are immutable, so a native function object — which the
/// runtime refuses to accept new attributes on — is the right stand-in.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "_grouper" => value::native_function_new("itertools", "_grouper", 0),
        "_tee" => value::native_function_new("itertools", "_tee", 0),
        "_tee_dataobject" => value::native_function_new("itertools", "_tee_dataobject", 0),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'itertools' has no attribute '{name}'"),
        ),
    }
}

/// `islice(iterable, stop)` / `islice(iterable, start, stop[, step])`.
///
/// `None` selects the corresponding default; only the consumed prefix is
/// materialised, so an unbounded source with a finite stop terminates.
fn islice(args: &[i64]) -> i64 {
    let (start, stop, step) = match args.len() {
        // Arity is validated by the caller; the fallback keeps the indexing
        // total for direct Rust calls.
        0 | 1 => return type_error("islice() expects 2 to 4 arguments"),
        2 => {
            let stop = match optional_argument("islice", "stop", args[1]) {
                Ok(stop) => stop,
                Err(error) => return error,
            };
            (0, stop, 1)
        }
        3 => {
            let start = match optional_argument("islice", "start", args[1]) {
                Ok(start) => start.unwrap_or(0),
                Err(error) => return error,
            };
            let stop = match optional_argument("islice", "stop", args[2]) {
                Ok(stop) => stop,
                Err(error) => return error,
            };
            (start, stop, 1)
        }
        _ => {
            let start = match optional_argument("islice", "start", args[1]) {
                Ok(start) => start.unwrap_or(0),
                Err(error) => return error,
            };
            let stop = match optional_argument("islice", "stop", args[2]) {
                Ok(stop) => stop,
                Err(error) => return error,
            };
            let step = match optional_argument("islice", "step", args[3]) {
                Ok(step) => step.unwrap_or(1),
                Err(error) => return error,
            };
            (start, stop, step)
        }
    };
    if start < 0 {
        return value_error("islice() start must not be negative");
    }
    if stop.is_some_and(|stop| stop < 0) {
        return value_error("islice() stop must not be negative");
    }
    if step <= 0 {
        return value_error("islice() step must be greater than zero");
    }

    let iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let mut index: i64 = 0;
    loop {
        if stop.is_some_and(|limit| index >= limit) {
            break;
        }
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let position = index;
        index += 1;
        if position < start || (position - start) % step != 0 {
            continue;
        }
        push_item(result, item);
    }
    result
}


/// Hidden attributes of a `count` value: the next number to yield and the
/// step added after each step (any numeric type, so a tagged-integer range
/// cannot model it).
const COUNT_CURRENT_ATTR: &str = "\u{0}count_current";
const COUNT_STEP_ATTR: &str = "\u{0}count_step";

fn count_param(name: &str, kind: ParamKind, optional: bool) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        kind,
        default: if optional { Some(NONE) } else { None },
    }
}

/// CPython's `count` accepts any number: ints (arbitrary precision), floats,
/// complex numbers and the `Decimal`/`Fraction` wrappers.
fn is_number(v: i64) -> bool {
    match value::type_name(v) {
        "int" | "bool" | "float" => true,
        // `complex`, `Decimal` and `Fraction` are instance-backed classes.
        "instance" => matches!(
            value::instance_class_name(v),
            Some("complex" | "Decimal" | "Fraction")
        ),
        _ => false,
    }
}

extern "C" fn count_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes exactly the signed parameter count.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    count_next(args[0])
}

extern "C" fn count_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes exactly the signed parameter count.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    args[0]
}

extern "C" fn count_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes exactly the signed parameter count.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    count_repr(args[0])
}

fn count_native_name(name: &str) -> &'static str {
    match name {
        "__next__" => "count.__next__",
        "__iter__" => "count.__iter__",
        "__repr__" => "count.__repr__",
        _ => "count.method",
    }
}

/// Identity-stable `itertools.count` class backing every value `count()`
/// returns, so `type(next(count(10.0)))` and `repr(count(3))` behave.
fn count_class() -> i64 {
    const KEY: &str = "itertools.count.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let self_only = || vec![count_param("self", ParamKind::Positional, false)];
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    let entries: [(&'static str, usize); 3] = [
        ("__next__", count_next_entry as *const () as usize),
        ("__iter__", count_iter_entry as *const () as usize),
        ("__repr__", count_repr_entry as *const () as usize),
    ];
    for (name, entry) in entries {
        let function = value::native_function_new("itertools", count_native_name(name), 1);
        value::function_set_signature(function, self_only());
        value::function_set_full_entry(function, entry);
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full("count".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `count(start=0, step=1)`: yields `start`, then adds `step` forever.
fn count(args: &[i64]) -> i64 {
    let start = args.first().copied().unwrap_or(NONE);
    let start = if start == NONE { ops::int_result(0) } else { start };
    let step = args.get(1).copied().unwrap_or(NONE);
    let step = if step == NONE { ops::int_result(1) } else { step };
    if !is_number(start) || !is_number(step) {
        return type_error("a number is required");
    }
    let instance = value::instance_new(count_class());
    let roots = heap::root_values(&[instance, start, step]);
    value::instance_setattr(instance, COUNT_CURRENT_ATTR.to_string(), start);
    value::instance_setattr(instance, COUNT_STEP_ATTR.to_string(), step);
    heap::release_roots(roots);
    instance
}

/// Serialises the read/advance/store of a `count` value so concurrent `next`
/// calls never lose an increment (CPython's `count` is thread-safe).
fn count_increment_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

/// `count.__next__`: returns the current number and advances by the step.
fn count_next(obj: i64) -> i64 {
    let _increment = count_increment_lock();
    let current = value::instance_attr(obj, COUNT_CURRENT_ATTR).unwrap_or(NONE);
    let step = value::instance_attr(obj, COUNT_STEP_ATTR).unwrap_or(NONE);
    if current == NONE || step == NONE {
        return type_error("'count' object is not initialized");
    }
    let roots = heap::root_values(&[obj, current, step]);
    let advanced = ops::binop(ops::OP_ADD, current, step);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    value::instance_setattr(obj, COUNT_CURRENT_ATTR.to_string(), advanced);
    heap::release_roots(roots);
    current
}

/// `count.__repr__`: `count(current)`, adding the step only when it is not
/// the integer `1` (CPython suppresses an integral unit step but shows a
/// float `1.0`).
fn count_repr(obj: i64) -> i64 {
    let current = value::instance_attr(obj, COUNT_CURRENT_ATTR).unwrap_or(NONE);
    let step = value::instance_attr(obj, COUNT_STEP_ATTR).unwrap_or(NONE);
    let text = if value::as_integer(step) == Some(1) {
        format!("count({})", value::repr(current))
    } else {
        format!("count({}, {})", value::repr(current), value::repr(step))
    };
    value::str_alloc(text)
}

/// `repeat(object, times=None)`: copies of `object`, without consuming
/// memory proportional to anything but `times`.
///
/// CPython's `repeat` is a lazy one-cell iterator. Without `times` it is
/// infinite, which a one-element `cycle` expresses exactly: its native step
/// recycles the same object and allocates nothing per copy. With `times` the
/// copies form one pre-sized list (a single allocation) instead of an
/// append-per-copy loop; the list iterator then supplies CPython's
/// `__length_hint__` remaining count.
fn repeat(args: &[i64]) -> i64 {
    let item = args[0];
    // The absence of `times` is the infinite form; an explicit `None` (or any
    // non-integer) is a TypeError, exactly like CPython's argument parser.
    let Some(&times) = args.get(1) else {
        return repeat_forever(item);
    };
    let times = match integer_argument("repeat", "times", times) {
        Ok(times) => times,
        Err(error) => return error,
    };
    if times <= 0 {
        return value::iter_new(value::list_new(Vec::new()));
    }
    let Ok(count) = usize::try_from(times) else {
        return exc::raise_with_message(
            exc::OVERFLOW_ERROR,
            "repeat() times is too large for this platform",
        );
    };
    // The copies live in a Rust `Vec`, which the collector cannot scan, and
    // `list_new` may allocate; keep `item` reachable across both steps.
    let root = heap::root_values(std::slice::from_ref(&item));
    let mut items: Vec<i64> = Vec::new();
    if items.try_reserve_exact(count).is_err() {
        heap::release_roots(root);
        return exc::raise_with_message(
            exc::MEMORY_ERROR,
            "repeat() result is too large to materialise",
        );
    }
    items.resize(count, item);
    let result = value::iter_new(value::list_new(items));
    heap::release_roots(root);
    result
}

/// `repeat(object)` (no count): an infinite iterator over one object.
fn repeat_forever(item: i64) -> i64 {
    let root = heap::root_values(std::slice::from_ref(&item));
    let seed = value::list_new(vec![item]);
    let result = iter::iter_new_cycle(seed);
    heap::release_roots(root);
    result
}

/// `accumulate(iterable[, function[, initial]])`.
///
/// Without a function the values are added with the runtime's `+` operator.
/// The returned value is the lazy [`crate::iter::iter_new_accumulate`]
/// iterator; `initial` is only meaningful when the caller supplied a
/// non-`None` third argument (CPython's keyword-only default).
fn accumulate_from_args(args: &[i64]) -> i64 {
    let Some(&iterable) = args.first() else {
        return type_error("accumulate() takes at least 1 argument (0 given)");
    };
    let function = args.get(1).copied().unwrap_or(NONE);
    let initial = match args.get(2).copied() {
        Some(initial) if initial != NONE => Some(initial),
        _ => None,
    };
    iter::iter_new_accumulate(function, iterable, initial)
}

/// Hidden per-cursor slot: the list `[shared state, next index]`.
///
/// A shallow copy (or a `type(cursor)(cursor)` call) shares the state list but
/// gets its own cell, which is exactly CPython's "same dataobject, same
/// position" copy of a `_tee` object.
const TEE_CELL_ATTR: &str = "\u{0}tee_cell";
/// The shared source iterator in a tee state list.
const TEE_SOURCE: usize = 0;
/// The shared saved-items list in a tee state list; every cursor reads from it.
const TEE_SAVED: usize = 1;
/// Whether the shared source has signalled exhaustion (no pending exception).
const TEE_DONE: usize = 2;
/// The lock held while one cursor steps the shared source.
const TEE_LOCK: usize = 3;

fn tee_param(name: &str) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        kind: ParamKind::PosOnly,
        default: None,
    }
}

/// A native callable occupying one `_tee` class slot (signature, so the shared
/// binder binds the receiver, plus the uniform full-argv entry).
fn tee_native(name: &'static str, params: &[&str], entry: usize) -> i64 {
    let function = value::native_function_new("itertools", name, params.len());
    value::function_set_signature(function, params.iter().copied().map(tee_param).collect());
    value::function_set_full_entry(function, entry);
    function
}

extern "C" fn tee_init_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return type_error("_tee.__init__() received no arguments");
    }
    // SAFETY: the binder passes one value per declared parameter (`self`,
    // `iterable`).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    tee_init(args[0], args[1])
}

extern "C" fn tee_next_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return type_error("_tee.__next__() received no arguments");
    }
    // SAFETY: the binder passes the bound receiver.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    tee_next(args[0])
}

extern "C" fn tee_iter_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return type_error("_tee.__iter__() received no arguments");
    }
    // SAFETY: the binder passes the bound receiver.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    args[0]
}

/// Identity-stable `itertools._tee` class backing every `tee()` cursor, so
/// `type(a)(iterable)`, `copy.copy(a)` and `weakref` behave like CPython's
/// `_tee` objects.
fn tee_class() -> i64 {
    const KEY: &str = "itertools._tee.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__init__".to_string(),
            tee_native(
                "_tee_init",
                &["self", "iterable"],
                tee_init_entry as *const () as usize,
            ),
            MethodKind::Normal,
        ),
        (
            "__iter__".to_string(),
            tee_native("_tee_iter", &["self"], tee_iter_entry as *const () as usize),
            MethodKind::Normal,
        ),
        (
            "__next__".to_string(),
            tee_native("_tee_next", &["self"], tee_next_entry as *const () as usize),
            MethodKind::Normal,
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full("_tee".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    // CPython's `_tee.__copy__` returns a cursor at the same position sharing
    // the saved items, which is exactly what constructing the class from a
    // cursor does (`tee_fromiterable`'s fast path). Classes are not callable
    // values the native ABI dispatches unbound, so `copy.copy`, which calls
    // `type(x).__copy__(x)`, must find the constructor itself here.
    value::class_set_attr(class, "__copy__".to_string(), class);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Reads `[state, index]` from a cursor cell.
fn tee_cell_slots(cell: i64) -> Option<(i64, i64)> {
    let items = value::as_list(cell)?;
    Some((
        items.first().copied().unwrap_or(NONE),
        items.get(1).copied().unwrap_or(NONE),
    ))
}

/// Reads `[source, saved, done, lock]` from a tee state list.
fn tee_state_slots(state: i64) -> Option<(i64, i64, i64, i64)> {
    let items = value::as_list(state)?;
    if items.len() <= TEE_LOCK {
        return None;
    }
    Some((
        items[TEE_SOURCE],
        items[TEE_SAVED],
        items[TEE_DONE],
        items[TEE_LOCK],
    ))
}

/// Overwrites one slot of a list, doing nothing when the list shrank.
fn tee_replace_slot(list: i64, position: usize, item: i64) {
    let Some(mut items) = value::list_items_mut(list) else {
        return;
    };
    let Some(slot) = items.get_mut(position) else {
        return;
    };
    *slot = item;
}

/// Stores a new cursor index in its cell, publishing the GC edge.
fn tee_store_index(cell: i64, index: usize) {
    let encoded = ops::int_result(index as i64);
    tee_replace_slot(cell, 1, encoded);
    heap::write_barrier_edge(cell, encoded);
}

/// Stores a shared-state slot (currently only the exhaustion flag).
fn tee_store_state(state: i64, slot: usize, item: i64) {
    tee_replace_slot(state, slot, item);
    heap::write_barrier_edge(state, item);
}

/// Releases the shared step lock even when a step raises or the source
/// propagates an exception back through the cursor.
struct TeeStepLock(&'static value::LockState);

impl Drop for TeeStepLock {
    fn drop(&mut self) {
        let _ = self.0.release();
    }
}

/// `_tee.__init__(iterable)`: shares an existing cursor's state (CPython's
/// `tee_fromiterable` fast path) or starts a fresh shared state over
/// `iter(iterable)` without consuming it.
fn tee_init(instance: i64, iterable: i64) -> i64 {
    let source = iter::iter_of(iterable);
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[instance, source]);
    // `iter(cursor)` is the cursor itself. CPython's `_tee(iterable)` copies a
    // `_tee` argument at its current position instead of creating a new
    // dataobject, so `type(a)(a)`, `tee(a)` and `copy.copy(a)` all see the
    // same saved items from the same index.
    let existing = value::instance_attr(source, TEE_CELL_ATTR).and_then(tee_cell_slots);
    if let Some((state, index)) = existing {
        let cell_roots = heap::root_values(&[state, index]);
        let new_cell = value::list_new(vec![state, index]);
        let new_cell_roots = heap::root_values(&[new_cell]);
        value::instance_setattr(instance, TEE_CELL_ATTR.to_string(), new_cell);
        heap::release_roots(new_cell_roots);
        heap::release_roots(cell_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let saved = value::list_new(Vec::new());
    let saved_roots = heap::root_values(&[saved]);
    let lock = value::lock_new();
    let lock_roots = heap::root_values(&[lock]);
    let state = value::list_new(vec![source, saved, value::FALSE, lock]);
    let state_roots = heap::root_values(&[state]);
    let cell = value::list_new(vec![state, ops::int_result(0)]);
    let cell_roots = heap::root_values(&[cell]);
    value::instance_setattr(instance, TEE_CELL_ATTR.to_string(), cell);
    heap::release_roots(cell_roots);
    heap::release_roots(state_roots);
    heap::release_roots(lock_roots);
    heap::release_roots(saved_roots);
    heap::release_roots(roots);
    NONE
}

/// Allocates a cursor and initialises it over `iterable`.
fn new_tee_cursor(iterable: i64) -> i64 {
    let instance = value::instance_new(tee_class());
    let roots = heap::root_values(&[instance]);
    let _ = tee_init(instance, iterable);
    heap::release_roots(roots);
    if exc::pending() {
        NONE
    } else {
        instance
    }
}

/// An independent cursor sharing `cursor`'s saved items at the same position.
///
/// `tee(iterable, n)` uses this for every cursor after the first; `_tee(cursor)`
/// and `copy.copy(cursor)` reach the same fast path through [`tee_init`].
fn tee_copy_cursor(cursor: i64) -> i64 {
    let Some(cell) = value::instance_attr(cursor, TEE_CELL_ATTR) else {
        return type_error("'_tee' object is not initialized");
    };
    let Some((state, index)) = tee_cell_slots(cell) else {
        return type_error("'_tee' object is not initialized");
    };
    let roots = heap::root_values(&[cell, state, index]);
    let instance = value::instance_new(tee_class());
    let instance_roots = heap::root_values(&[instance]);
    let new_cell = value::list_new(vec![state, index]);
    let new_cell_roots = heap::root_values(&[new_cell]);
    value::instance_setattr(instance, TEE_CELL_ATTR.to_string(), new_cell);
    heap::release_roots(new_cell_roots);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    instance
}

/// `_tee.__next__`: returns the next saved item, or pulls exactly one item
/// from the shared source when this cursor has caught up with the buffer.
///
/// The saved list grows with the *lead* cursor, so a lagging cursor is served
/// from memory and never asks the source for items another cursor already
/// consumed. A concurrent (or reentrant) step on the same tee raises
/// `RuntimeError`, matching CPython's `cannot re-enter the tee iterator`.
fn tee_next(cursor: i64) -> i64 {
    let Some(cell) = value::instance_attr(cursor, TEE_CELL_ATTR) else {
        return type_error("'_tee' object is not initialized");
    };
    let Some((state, index)) = tee_cell_slots(cell) else {
        return type_error("'_tee' object is not initialized");
    };
    let Some((source, saved, done, lock)) = tee_state_slots(state) else {
        return type_error("'_tee' object is not initialized");
    };
    let Some(lock_state) = value::as_lock(lock) else {
        return type_error("'_tee' object is not initialized");
    };
    if !lock_state.acquire(false) {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot re-enter the tee iterator");
    }
    let _step = TeeStepLock(lock_state);
    let index = value::as_integer(index).unwrap_or(0).max(0) as usize;
    // One borrow of the append-only saved buffer serves both the replay and
    // the caught-up test. This step must stay allocation-free: it is the hot
    // path of `any(tee(repeat(None, 20_000_000)))` in `test_itertools`.
    let saved_items = value::as_list(saved).unwrap_or(&[]);
    if let Some(&item) = saved_items.get(index) {
        tee_store_index(cell, index + 1);
        return item;
    }
    if done == value::TRUE {
        exc::raise_stop_iteration(NONE);
        return NONE;
    }
    let mut item = NONE;
    if iter::iter_next(source, &mut item) == 0 {
        if exc::pending() {
            return NONE;
        }
        tee_store_state(state, TEE_DONE, value::TRUE);
        exc::raise_stop_iteration(NONE);
        return NONE;
    }
    push_item(saved, item);
    tee_store_index(cell, index + 1);
    item
}

/// `tee(iterable, n=2)`: `n` independent lazy cursors sharing one source.
///
/// Nothing is pulled from `iterable` here; each cursor pulls on demand, so an
/// unbounded source is usable (`tee(count())`) and a source whose `__next__`
/// blocks is only touched by the cursor being advanced.
fn tee(args: &[i64]) -> i64 {
    let count = match args.get(1) {
        Some(&count) => match optional_argument("tee", "n", count) {
            Ok(count) => count.unwrap_or(2),
            Err(error) => return error,
        },
        None => 2,
    };
    if count < 0 {
        return value_error("n must be >= 0");
    }
    let cursors = value::list_new(Vec::new());
    let roots = heap::root_values(&[cursors]);
    // `n == 0` does not validate the iterable in CPython, so build no cursor.
    let mut first = None;
    for _ in 0..count {
        let cursor = match first {
            Some(previous) => tee_copy_cursor(previous),
            None => new_tee_cursor(args[0]),
        };
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if first.is_none() {
            first = Some(cursor);
        }
        push_item(cursors, cursor);
    }
    let result = value::tuple_new(snapshot(cursors));
    heap::release_roots(roots);
    result
}

/// `batched(iterable, n, *, strict=False)`: validates `n` and builds the lazy
/// iterator.
///
/// With `strict` the last batch must be complete; a shorter trailing batch
/// raises `ValueError`, like CPython.
fn batched_from_args(args: &[i64], strict: i64) -> i64 {
    let Some(n) = value::as_integer(args[1]) else {
        return type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(args[1])
        ));
    };
    if n < 1 {
        return value_error("n must be at least one");
    }
    let strict = strict != NONE && value::truthy(strict);
    if exc::pending() {
        return NONE;
    }
    iter::iter_new_batched(args[0], n, strict)
}

fn itertools_collect(iterable: i64) -> Result<i64, i64> {
    let iterator = iter::iter_of(iterable);
    if exc::pending() {
        return Err(NONE);
    }
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(roots);
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        container::list_append(result, item);
        if exc::pending() {
            heap::release_roots(roots);
            return Err(NONE);
        }
    }
    heap::release_roots(roots);
    Ok(result)
}

fn itertools_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "permutations" => itertools_permutations(args),
        "combinations" => itertools_combinations(args),
        "combinations_with_replacement" => itertools_combinations_with_replacement(args),
        "product" => itertools_product(args, 1),
        "takewhile" => itertools_takewhile(args),
        "dropwhile" => itertools_dropwhile(args),
        "groupby" => itertools_groupby(args),
        _ => call(function, args),
    }
}

/// Keyword-aware `itertools` dispatch: `product` is the only combinator with
/// a keyword-only parameter (`repeat`).
fn itertools_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function == "groupby" {
        let mut bound = args.to_vec();
        for (name, item) in keywords {
            if name.as_str() != "key" {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("groupby() got an unexpected keyword argument '{name}'"),
                );
            }
            if bound.len() > 1 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "groupby() got multiple values for argument 'key'",
                );
            }
            bound.push(*item);
        }
        return itertools_groupby(&bound);
    }
    if function == "zip_longest" {
        let mut fill = NONE;
        for (name, argument) in keywords {
            if name.as_str() != "fillvalue" {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("zip_longest() got an unexpected keyword argument '{name}'"),
                );
            }
            fill = *argument;
        }
        return iter::iter_new_zip_longest(args, fill);
    }
    if function != "product" {
        return call_kw(function, args, keywords);
    }
    let mut repeat = 1i64;
    for (name, argument) in keywords {
        if name.as_str() != "repeat" {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("product() got an unexpected keyword argument '{name}'"),
            );
        }
        match value::as_integer(*argument) {
            Some(value) => repeat = value,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got {}",
                        value::type_name(*argument)
                    ),
                )
            }
        }
    }
    itertools_product(args, repeat)
}

/// `permutations(iterable, r=None)`: every length-`r` arrangement of the input
/// positions, in the lexicographic order `itertools.permutations` yields.
///
/// The index/cycle scheme is CPython's documented recipe: `indices` always
/// holds `n` positions ordered by their current selection priority, so the
/// first `r` entries are the emitted selection, and `cycles` counts how many
/// swaps remain for each of those slots. Rotating the tail reselects a fresh
/// combination once a slot is exhausted, which is what keeps `r < n` results
/// lexicographic instead of cycling through the initial `r` positions only.
fn itertools_permutations(args: &[i64]) -> i64 {
    let source = match itertools_collect(args[0]) {
        Ok(source) => source,
        Err(error) => return error,
    };
    let roots = heap::root_values(&[source]);
    let items: Vec<i64> = value::as_list(source)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let n = items.len();
    let r = match args.get(1).copied() {
        None | Some(NONE) => n,
        Some(argument) => match value::as_integer(argument) {
            Some(r) if r >= 0 => usize::try_from(r).unwrap_or(usize::MAX),
            Some(_) => {
                heap::release_roots(roots);
                return exc::raise_with_message(VALUE_ERROR, "r must be non-negative");
            }
            None => {
                heap::release_roots(roots);
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got {}",
                        value::type_name(argument)
                    ),
                );
            }
        },
    };
    let result = value::list_new(Vec::new());
    if r > n {
        // CPython yields nothing when `r` exceeds the pool; no tuple is built.
        heap::release_roots(roots);
        return result;
    }
    let result_roots = heap::root_values(&[result]);
    // `indices` holds every pool position, so a slot that runs out of swaps can
    // be refilled from the tail; only its first `r` entries are emitted.
    let mut indices: Vec<usize> = (0..n).collect();
    let mut cycles: Vec<usize> = (0..r).map(|offset| n - offset).collect();
    loop {
        let tuple = value::tuple_new(
            indices[..r]
                .iter()
                .map(|index| items[*index])
                .collect::<Vec<i64>>(),
        );
        container::list_append(result, tuple);
        // Advance to the next arrangement. Exhausting the leftmost slot ends
        // the sequence; `r == 0` emits the single empty tuple above and then
        // finds no slot to advance.
        let mut advanced = false;
        for slot in (0..r).rev() {
            cycles[slot] -= 1;
            if cycles[slot] == 0 {
                // Every rotation of this slot is used up: rotate the tail so
                // the slot's position takes the next pool value.
                indices[slot..].rotate_left(1);
                cycles[slot] = n - slot;
            } else {
                let swap = n - cycles[slot];
                indices.swap(slot, swap);
                advanced = true;
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    result
}

/// `combinations(iterable, r)`: the length-`r` subsets of the input positions,
/// in the lexicographic order `itertools.combinations` yields.
fn itertools_combinations(args: &[i64]) -> i64 {
    itertools_combinations_impl(args, false)
}

/// `combinations_with_replacement(iterable, r)`: the length-`r` selections that
/// may reuse a position, in lexicographic order.
fn itertools_combinations_with_replacement(args: &[i64]) -> i64 {
    itertools_combinations_impl(args, true)
}

/// Shared implementation of the two combination combinators.
///
/// `indices` holds the pool positions currently selected. Emitting is simply
/// reading them; advancing finds the rightmost slot that still has room and
/// refills the tail with the smallest legal positions, which is exactly the
/// lexicographic successor of the current selection. Without replacement a
/// slot `i` stops at `n - r + i` (it must leave room for the slots after it),
/// with replacement at `n - 1` (the tail repeats the advanced position).
fn itertools_combinations_impl(args: &[i64], replacement: bool) -> i64 {
    let source = match itertools_collect(args[0]) {
        Ok(source) => source,
        Err(error) => return error,
    };
    let roots = heap::root_values(&[source]);
    let items: Vec<i64> = value::as_list(source)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let n = items.len();
    let r = match value::as_integer(args[1]) {
        Some(r) if r >= 0 => usize::try_from(r).unwrap_or(usize::MAX),
        Some(_) => {
            heap::release_roots(roots);
            return exc::raise_with_message(VALUE_ERROR, "r must be non-negative");
        }
        None => {
            heap::release_roots(roots);
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "integer argument expected, got {}",
                    value::type_name(args[1])
                ),
            );
        }
    };
    let result = value::list_new(Vec::new());
    // Without replacement `r > n` yields nothing; with replacement the empty
    // pool is the only pool that cannot supply `r` positions.
    if (r > n && !replacement) || (n == 0 && r > 0) {
        heap::release_roots(roots);
        return result;
    }
    let result_roots = heap::root_values(&[result]);
    // `r == 0` starts (and ends) with the empty selection below, emitting the
    // single empty tuple CPython yields.
    let mut indices: Vec<usize> = if replacement {
        vec![0; r]
    } else {
        (0..r).collect()
    };
    loop {
        let tuple = value::tuple_new(
            indices
                .iter()
                .map(|index| items[*index])
                .collect::<Vec<i64>>(),
        );
        container::list_append(result, tuple);
        let mut advanced = false;
        for slot in (0..r).rev() {
            if replacement {
                if indices[slot] + 1 < n {
                    indices[slot] += 1;
                    let start = indices[slot];
                    for tail in &mut indices[slot + 1..] {
                        *tail = start;
                    }
                    advanced = true;
                    break;
                }
            } else if indices[slot] < n - r + slot {
                indices[slot] += 1;
                let start = indices[slot] + 1;
                for (offset, tail) in indices[slot + 1..].iter_mut().enumerate() {
                    *tail = start + offset;
                }
                advanced = true;
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    result
}

/// Upper bound on the number of components (arguments times `repeat`) in one
/// `product` row.
///
/// CPython's `product` materialises one pointer per component when the
/// iterator is created and raises `MemoryError` when that allocation fails;
/// matching the failure keeps `product(*(['ab'] * 2**5), repeat=2**25)` from
/// trying to build a multi-gigabyte row.
const MAX_PRODUCT_COMPONENTS: usize = 1 << 24;

/// `product(*iterables, repeat=1)`: the lazy Cartesian product, with the
/// rightmost pool varying fastest (the order `itertools.product` yields).
///
/// Each argument is materialised once, exactly like CPython's iterator, but
/// the product of those pools is streamed one tuple per step. That keeps an
/// enormous product (the pure-Python reference implementations in
/// `test_itertools` build `product(range(n), repeat=r)` rows) inside
/// `islice` instead of materialising every row up front.
fn itertools_product(args: &[i64], repeat: i64) -> i64 {
    if repeat < 0 {
        return exc::raise_with_message(VALUE_ERROR, "repeat argument cannot be negative");
    }
    let repeat = usize::try_from(repeat).unwrap_or(usize::MAX);
    match args.len().checked_mul(repeat) {
        Some(count) if count <= MAX_PRODUCT_COMPONENTS => {}
        _ => {
            return exc::raise_with_message(
                exc::MEMORY_ERROR,
                "product() result has too many components",
            )
        }
    }
    let mut sources = Vec::with_capacity(args.len());
    let mut source_roots = Vec::with_capacity(args.len());
    for &argument in args {
        match itertools_collect(argument) {
            Ok(source) => {
                // Each source must stay reachable while the next iterable is
                // materialised (which allocates and may collect).
                source_roots.push(heap::root_values(&[source]));
                sources.push(source);
            }
            Err(error) => {
                for start in source_roots.into_iter().rev() {
                    heap::release_roots(start);
                }
                return error;
            }
        }
    }
    let pools = value::list_new(sources);
    let pools_roots = heap::root_values(&[pools]);
    for start in source_roots.into_iter().rev() {
        heap::release_roots(start);
    }
    let result = iter::iter_new_product(pools, repeat);
    heap::release_roots(pools_roots);
    result
}

/// `takewhile(predicate, iterable)`: the longest prefix the predicate accepts.
fn itertools_takewhile(args: &[i64]) -> i64 {
    let predicate = args[0];
    let iterator = iter::iter_of(args[1]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if status == 0 {
            break;
        }
        let keep = crate::builtins::call(predicate, 1, [item].as_ptr());
        if exc::pending() {
            heap::release_roots(roots);
            return keep;
        }
        if !value::truthy(keep) {
            break;
        }
        container::list_append(result, item);
    }
    heap::release_roots(roots);
    result
}

/// `dropwhile(predicate, iterable)`: everything after the longest prefix the
/// predicate accepts.
///
/// The predicate is consulted only until it first rejects an element; that
/// element and the whole remaining stream are emitted without further calls,
/// as CPython's lazy iterator does when it is consumed.
fn itertools_dropwhile(args: &[i64]) -> i64 {
    let predicate = args[0];
    let iterator = iter::iter_of(args[1]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let mut dropping = true;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if status == 0 {
            break;
        }
        if dropping {
            let keep = crate::builtins::call(predicate, 1, [item].as_ptr());
            if exc::pending() {
                heap::release_roots(roots);
                return keep;
            }
            dropping = value::truthy(keep);
        }
        if !dropping {
            container::list_append(result, item);
        }
    }
    heap::release_roots(roots);
    result
}

/// Builds one `(key, group)` result: the group is itself an iterator over the
/// consecutive run of equal keys.
fn itertools_group_pair(key: i64, items: &mut Vec<i64>) -> i64 {
    let members = value::list_new(std::mem::take(items));
    let group = iter::iter_of(members);
    if exc::pending() {
        return NONE;
    }
    value::tuple_new(vec![key, group])
}

/// `groupby(iterable, key=None)`: consecutive runs of equal keys.
///
/// The runtime materialises the grouping eagerly (Hydro iterators are not
/// user-subclassable); every group is a real iterator over its members, so
/// `for key, group in groupby(...)` and `list(group)` match CPython's values.
fn itertools_groupby(args: &[i64]) -> i64 {
    let iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let key_function = args.get(1).copied().unwrap_or(NONE);
    // Root every produced key/member explicitly: the bookkeeping vectors live
    // on the Rust heap and are invisible to the conservative scanner.
    let mark = heap::root_values(&[]);
    let result = value::list_new(Vec::new());
    heap::push_scoped_root(result);
    let mut current_key = NONE;
    let mut group: Vec<i64> = Vec::new();
    let mut open = false;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        if status == 0 {
            break;
        }
        heap::push_scoped_root(item);
        let key = if key_function == NONE {
            item
        } else {
            let produced = crate::builtins::call(key_function, 1, [item].as_ptr());
            if exc::pending() {
                heap::release_roots(mark);
                return produced;
            }
            heap::push_scoped_root(produced);
            produced
        };
        let same = if open {
            let equal = ops::binop(ops::OP_EQ, current_key, key);
            if exc::pending() {
                heap::release_roots(mark);
                return NONE;
            }
            value::truthy(equal)
        } else {
            false
        };
        if open && !same {
            let pair = itertools_group_pair(current_key, &mut group);
            if exc::pending() {
                heap::release_roots(mark);
                return NONE;
            }
            container::list_append(result, pair);
        }
        if !open || !same {
            current_key = key;
            open = true;
        }
        group.push(item);
    }
    if open {
        let pair = itertools_group_pair(current_key, &mut group);
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        container::list_append(result, pair);
    }
    heap::release_roots(mark);
    iter::iter_of(result)
}

mod specs;

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(itertools_call),
    call_kw: Some(itertools_call_kw),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;


//! `itertools`: the iterator combinators used by the supported corpus.
//!
//! The runtime has no lazy general-purpose iterator protocol for arbitrary
//! user callables, so every combinator here materialises finite iterables into
//! lists (or returns an iterator over a range for `count`). The results are
//! ordinary lists, which are iterable, indexable and `list(...)`-convertible,
//! matching what the callers in `rich` observe.
//!
//! Deliberate limitations, all visible in the returned value:
//! * `chain`, `cycle`, `repeat`, `accumulate` and `tee` return lists (a single
//!   pass for `cycle`; `repeat` without a count is capped at
//!   [`REPEAT_WITHOUT_TIMES`] items);
//! * `zip_longest` fills shorter iterables with `None` and does not accept the
//!   keyword-only `fillvalue`;
//! * `count` returns an iterator over a range with an effectively unbounded
//!   stop, so repeated `next()` calls advance normally;
//! * `pairwise` returns a list of adjacent 2-tuples (CPython returns a lazy
//!   iterator), so an unbounded source is not streamed.
//!
//! `islice`, `filterfalse`, `chain` and `zip_longest` are the combinators
//! `rich` imports; the rest exist so the module surface matches CPython's.

use super::ModuleDef;

use crate::builtins;
use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::iter;
use crate::ops;
use crate::value::{self, ParamMeta, NONE};
use hydro_ir::{MethodKind, ParamKind};

/// Number of copies produced by `repeat(value)` when no count is given.
///
/// Python's `repeat` is infinite; a list cannot be, so the materialised result
/// is capped instead of exhausting memory.
const REPEAT_WITHOUT_TIMES: i64 = 4096;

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

/// Materialises an iterable into a rooted list.
///
/// Every element is appended through [`push_item`], so a collection triggered
/// by a later step still traces the elements accumulated so far.
fn collect(iterable: i64) -> Result<i64, i64> {
    let iterator = iter::iter_of(iterable);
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
        push_item(result, item);
    }
    Ok(result)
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
        "imap" => builtins::map_many(args[0], &args[1..]),
        "izip" => builtins::zip(args.len(), args.as_ptr()),
        "izip_longest" => zip_longest(args, NONE),
        "ifilter" | "ifilterfalse" => builtins::filter(args[0], args[1]),
        "filterfalse" => filterfalse(args),
        "chain" => chain(args),
        "chain.from_iterable" => chain_from_iterable(args[0]),
        "zip_longest" => zip_longest(args, NONE),
        "pairwise" => pairwise(args),
        "count" => count(args),
        "repeat" => repeat(args),
        "cycle" => cycle(args),
        "accumulate" => accumulate(args),
        "tee" => tee(args),
        "starmap" => starmap(args),
        "compress" => compress(args),
        "batched" => batched(args, NONE),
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
            return accumulate(&bound);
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
            return batched(args, if strict { value::TRUE } else { value::FALSE });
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

/// `filterfalse(predicate, iterable)`: keeps the elements the predicate
/// rejects. A `None` predicate keeps false-y elements, like CPython.
fn filterfalse(args: &[i64]) -> i64 {
    let predicate = args[0];
    let iterator = iter::iter_of(args[1]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let keep = if predicate == NONE {
            !value::truthy(item)
        } else {
            let argument = item;
            let outcome = builtins::call(predicate, 1, &argument);
            if exc::pending() {
                return NONE;
            }
            !value::truthy(outcome)
        };
        if keep {
            push_item(result, item);
        }
    }
    result
}

/// `chain(*iterables)`: concatenates every argument in order.
fn chain(args: &[i64]) -> i64 {
    let result = value::list_new(Vec::new());
    for &iterable in args {
        let iterator = iter::iter_of(iterable);
        if exc::pending() {
            return NONE;
        }
        loop {
            let mut item = NONE;
            let status = iter::iter_next(iterator, &mut item);
            if exc::pending() {
                return NONE;
            }
            if status == 0 {
                break;
            }
            push_item(result, item);
        }
    }
    result
}

/// `chain.from_iterable(iterable)`: flattens one level of nested iterables.
fn chain_from_iterable(iterable: i64) -> i64 {
    let collected = match collect(iterable) {
        Ok(collected) => collected,
        Err(error) => return error,
    };
    let roots = crate::heap::root_values(&[collected]);
    let result = chain(&snapshot(collected));
    crate::heap::release_roots(roots);
    result
}

/// `zip_longest(*iterables)`: zips to the longest input, filling with `None`.
///
/// `fillvalue` is the keyword-only fill; callers that cannot pass keywords use
/// `None`, matching CPython's default.
pub(crate) fn zip_longest(args: &[i64], fill: i64) -> i64 {
    // Root the per-iterable snapshots while the remaining ones are collected.
    let sources = value::list_new(Vec::new());
    for &iterable in args {
        let collected = match collect(iterable) {
            Ok(collected) => collected,
            Err(error) => return error,
        };
        push_item(sources, collected);
    }
    let handles = snapshot(sources);
    let mut longest = 0usize;
    for &handle in &handles {
        if let Some(items) = value::as_list(handle) {
            longest = longest.max(items.len());
        }
    }
    let result = value::list_new(Vec::new());
    for index in 0..longest {
        let mut row = Vec::with_capacity(handles.len());
        for &handle in &handles {
            let item = value::as_list(handle)
                .and_then(|items| items.get(index).copied())
                .unwrap_or(fill);
            row.push(item);
        }
        let tuple = value::tuple_new(row);
        push_item(result, tuple);
    }
    result
}

/// `pairwise(iterable)`: adjacent overlapping pairs as 2-tuples.
///
/// CPython returns a lazy iterator; like the other combinators the pairs are
/// materialised into a list. The previous element is carried in a one-slot
/// list so the collector can trace it across allocations while the source is
/// advanced.
fn pairwise(args: &[i64]) -> i64 {
    let iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let carry = value::list_new(vec![NONE]);
    let mut has_previous = false;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        if has_previous {
            let previous = value::as_list(carry)
                .and_then(|items| items.first().copied())
                .unwrap_or(NONE);
            let pair = value::tuple_new(vec![previous, item]);
            push_item(result, pair);
        }
        if let Some(mut items) = value::list_items_mut(carry) {
            items[0] = item;
        }
        crate::heap::write_barrier_edge(carry, item);
        has_previous = true;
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

/// `repeat(value, times=None)`: `times` copies of `value`, as an iterator so
/// `next()` and `__length_hint__` track the remaining count.
fn repeat(args: &[i64]) -> i64 {
    let times = match args.get(1) {
        Some(&times) => match optional_argument("repeat", "times", times) {
            Ok(times) => times.unwrap_or(REPEAT_WITHOUT_TIMES),
            Err(error) => return error,
        },
        None => REPEAT_WITHOUT_TIMES,
    };
    let result = value::list_new(Vec::new());
    for _ in 0..times.max(0) {
        push_item(result, args[0]);
    }
    value::iter_new(result)
}

/// `cycle(iterable)`: a list holding one pass over `iterable`.
fn cycle(args: &[i64]) -> i64 {
    match collect(args[0]) {
        Ok(result) => result,
        Err(error) => error,
    }
}

/// `accumulate(iterable[, function[, initial]])`: the running combinations.
///
/// Without a function the values are added with the runtime's `+` operator.
fn accumulate(args: &[i64]) -> i64 {
    if args.is_empty() {
        return type_error("accumulate() takes at least 1 argument (0 given)");
    }
    let function = args.get(1).copied().unwrap_or(NONE);
    let initial = args.get(2).copied().unwrap_or(NONE);
    let iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let mut accumulator = NONE;
    let mut has_accumulator = false;
    if args.len() > 2 && initial != NONE {
        accumulator = initial;
        has_accumulator = true;
        push_item(result, accumulator);
    }
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        if has_accumulator {
            accumulator = if function == NONE {
                ops::binop(ops::OP_ADD, accumulator, item)
            } else {
                let pair = [accumulator, item];
                builtins::call(function, 2, pair.as_ptr())
            };
            if exc::pending() {
                return NONE;
            }
        } else {
            accumulator = item;
            has_accumulator = true;
        }
        push_item(result, accumulator);
    }
    result
}

/// `tee(iterable, n=2)`: `n` independent iterators over a shared snapshot.
fn tee(args: &[i64]) -> i64 {
    let snapshot_list = match collect(args[0]) {
        Ok(snapshot_list) => snapshot_list,
        Err(error) => return error,
    };
    let count = match args.get(1) {
        Some(&count) => match optional_argument("tee", "n", count) {
            Ok(count) => count.unwrap_or(2),
            Err(error) => return error,
        },
        None => 2,
    };
    if count < 0 {
        return value_error("tee() n must not be negative");
    }
    let iterators = value::list_new(Vec::new());
    for _ in 0..count {
        let iterator = iter::iter_of(snapshot_list);
        if exc::pending() {
            return NONE;
        }
        push_item(iterators, iterator);
    }
    value::tuple_new(snapshot(iterators))
}

/// `starmap(function, iterable)`: calls `function(*row)` for every row.
///
/// Each row is unpacked through the runtime's iterator protocol, so any
/// iterable of arguments works, exactly like CPython's `function(*args)`.
fn starmap(args: &[i64]) -> i64 {
    let function = args[0];
    let iterator = iter::iter_of(args[1]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[result]);
    loop {
        let mut row = NONE;
        let status = iter::iter_next(iterator, &mut row);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        if status == 0 {
            break;
        }
        let row_iterator = iter::iter_of(row);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        let mut arguments: Vec<i64> = Vec::new();
        loop {
            let mut item = NONE;
            let status = iter::iter_next(row_iterator, &mut item);
            if exc::pending() {
                crate::heap::release_roots(roots);
                return NONE;
            }
            if status == 0 {
                break;
            }
            arguments.push(item);
        }
        let argument_roots = crate::heap::root_values(&arguments);
        let outcome = builtins::call(function, arguments.len(), arguments.as_ptr());
        crate::heap::release_roots(argument_roots);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        push_item(result, outcome);
    }
    crate::heap::release_roots(roots);
    result
}

/// `compress(data, selectors)`: keeps the elements of `data` whose matching
/// selector is true, stopping at the shorter of the two inputs.
fn compress(args: &[i64]) -> i64 {
    let data_iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let selector_iterator = iter::iter_of(args[1]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[result]);
    loop {
        let mut item = NONE;
        let data_status = iter::iter_next(data_iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        if data_status == 0 {
            break;
        }
        let mut selector = NONE;
        let selector_status = iter::iter_next(selector_iterator, &mut selector);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        if selector_status == 0 {
            break;
        }
        let keep = value::truthy(selector);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        if keep {
            push_item(result, item);
        }
    }
    crate::heap::release_roots(roots);
    result
}

/// `batched(iterable, n, *, strict=False)`: tuples of at most `n` elements.
///
/// With `strict` the last batch must be complete; a shorter trailing batch
/// raises `ValueError`, like CPython.
fn batched(args: &[i64], strict: i64) -> i64 {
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
    let iterator = iter::iter_of(args[0]);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::new());
    let batch = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[result, batch]);
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        if status == 0 {
            break;
        }
        push_item(batch, item);
        let full = value::as_list(batch).is_some_and(|items| items.len() as i64 >= n);
        if full {
            let tuple = value::tuple_new(snapshot(batch));
            if let Some(mut items) = value::list_items_mut(batch) {
                items.clear();
            }
            push_item(result, tuple);
        }
    }
    let remainder = snapshot(batch);
    if !remainder.is_empty() {
        if strict {
            crate::heap::release_roots(roots);
            return value_error("batched(): incomplete batch");
        }
        let tuple = value::tuple_new(remainder);
        push_item(result, tuple);
    }
    crate::heap::release_roots(roots);
    result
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
        return zip_longest(args, fill);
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

/// `product(*iterables, repeat=1)`: the Cartesian product, with the rightmost
/// pool varying fastest (the order `itertools.product` yields).
fn itertools_product(args: &[i64], repeat: i64) -> i64 {
    if repeat < 0 {
        return exc::raise_with_message(VALUE_ERROR, "repeat argument cannot be negative");
    }
    let repeat = usize::try_from(repeat).unwrap_or(usize::MAX);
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
    let pools: Vec<Vec<i64>> = sources
        .iter()
        .map(|&source| {
            value::as_list(source)
                .map(|items| items.to_vec())
                .unwrap_or_default()
        })
        .collect();
    let result = value::list_new(Vec::new());
    let result_roots = heap::root_values(&[result]);
    let count = pools.len().saturating_mul(repeat);
    let empty_pool = pools.iter().any(|pool| pool.is_empty());
    if count == 0 {
        // `product()` and `product(..., repeat=0)` both yield one empty tuple.
        let tuple = value::tuple_new(Vec::new());
        container::list_append(result, tuple);
    } else if !empty_pool {
        let mut indices = vec![0usize; count];
        loop {
            let tuple = value::tuple_new(
                indices
                    .iter()
                    .enumerate()
                    .map(|(slot, index)| {
                        let pool = &pools[slot % pools.len()];
                        pool[*index]
                    })
                    .collect(),
            );
            container::list_append(result, tuple);
            let mut slot = count;
            let mut done = false;
            while slot > 0 {
                slot -= 1;
                let length = pools[slot % pools.len()].len();
                indices[slot] += 1;
                if indices[slot] < length {
                    break;
                }
                indices[slot] = 0;
                if slot == 0 {
                    done = true;
                }
            }
            if done {
                break;
            }
        }
    }
    heap::release_roots(result_roots);
    for start in source_roots.into_iter().rev() {
        heap::release_roots(start);
    }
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


//! Runtime iterators for `for ... in` over lists, strings, dicts, tuples,
//! sets, ranges, text files and `csv.reader` snapshots (ARCHITECTURE §3.2),
//! plus the callable iterator built by `iter(callable, sentinel)`.
//!
//! Container iterators are index-based: the target is not copied, so mutations
//! made during the loop are observed. Iterating a string yields one-character
//! strings by Unicode scalar value; dicts yield keys in insertion order.
//! Iterating a file yields its lines (each value keeps its trailing `\n`:
//! `str` for a text file, `bytes` for a binary file), reading one line per
//! step through the file's own cursor. A CSV reader yields a freshly built
//! list (or dict for `DictReader`) per parsed row. A callable iterator invokes
//! its zero-argument callable once per step and stops as soon as the result
//! equals the sentinel (`==`).
//!
//! A user class with no `__iter__` but a `__getitem__` is iterated through the
//! legacy sequence protocol: each step calls `__getitem__(0)`, `__getitem__(1)`,
//! ... and iteration stops at `IndexError`. `__len__` is not consulted, so a
//! class defining only `__getitem__` is iterable too.

use crate::exc::{self, TYPE_ERROR};
use crate::value;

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
                if value::as_instance(result).is_some() {
                    return value::iter_new(result);
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "iter() returned non-iterator of type '{}'",
                        value::type_name(result)
                    ),
                );
            }
        }
    }
    if let Some(instance) = value::as_instance(obj) {
        if let Some(value::ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
            value::class_lookup(instance.class, "__iter__")
        {
            // A native method (`typing.TypeVarTuple.__iter__`, for example)
            // carries parameter metadata and a uniform full-argv trampoline
            // instead of a callable body, so `builtins::call` would dispatch it
            // through the module table and miss the trampoline. Bind it through
            // the shared method binder like every other native method.
            let result = if !value::function_signature(function).is_empty()
                && value::function_full_entry(function) != 0
            {
                crate::core::methods::call_user_method(
                    obj,
                    instance.class,
                    hydro_ir::MethodKind::Normal,
                    function,
                    "__iter__",
                    &[],
                    &[],
                )
            } else {
                let arguments = [obj];
                crate::core::builtins::call(function, 1, arguments.as_ptr())
            };
            if exc::pending() {
                return value::NONE;
            }
            if value::as_iter(result).is_some() || value::as_fiber(result).is_some() {
                return result;
            }
            // An instance returned by `__iter__` is already an iterator when
            // it defines `__next__`; return it unchanged (CPython's
            // `iter(obj) is obj` for self-returning iterators).
            if let Some(inner) = value::as_instance(result) {
                if value::class_lookup(inner.class, "__next__").is_some() {
                    return result;
                }
                return value::iter_new(result);
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "iter() returned non-iterator of type '{}'",
                    value::type_name(result)
                ),
            );
        }
    }
    if let Some(values) = value::namedtuple_values(obj) {
        return value::iter_new(value::list_new(values));
    }
    // Legacy sequence protocol: without `__iter__`, a class that defines
    // `__getitem__` is iterated by indexing from zero until `IndexError`
    // (CPython's `PySeqIter`). The wrapper records the next index; `iter_next`
    // performs the calls. `__len__` is intentionally not required.
    if let Some(instance) = value::as_instance(obj) {
        if value::class_lookup(instance.class, "__iter__").is_none()
            && matches!(
                value::class_lookup(instance.class, "__getitem__"),
                Some(value::ClassEntry::Method(..))
            )
        {
            return value::iter_new(obj);
        }
    }
    let generator = value::as_fiber(obj)
        .map(|fiber| fiber.kind == crate::fiber::FiberKind::Generator)
        .unwrap_or(false);
    if value::as_list(obj).is_some()
        || value::as_str(obj).is_some()
        || value::as_bytes(obj).is_some()
        || value::as_memoryview(obj).is_some()
        || value::as_dict_view(obj).is_some()
        || value::as_dict(obj).is_some()
        || value::as_defaultdict(obj).is_some()
        || value::as_tuple(obj).is_some()
        || value::as_set(obj).is_some()
        || value::as_namespace(obj).is_some()
        || value::as_range(obj).is_some()
        || value::as_file(obj).is_some()
        || value::as_csv_reader(obj).is_some()
        || value::as_template(obj).is_some()
        || generator
    {
        value::iter_new(obj)
    } else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not iterable", value::type_name(obj)),
        )
    }
}

/// `iter(obj)`: returns an existing iterator or generator unchanged (CPython
/// semantics), otherwise creates an iterator like [`iter_new`].
pub(crate) fn iter_of(obj: i64) -> i64 {
    let generator = value::as_fiber(obj)
        .map(|fiber| fiber.kind == crate::fiber::FiberKind::Generator)
        .unwrap_or(false);
    if generator || value::as_iter(obj).is_some() {
        obj
    } else {
        iter_new(obj)
    }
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
    let target = state.target;
    let len = if let Some(items) = value::as_list(target) {
        items.len()
    } else if let Some(items) = value::as_tuple(target) {
        items.len()
    } else if let Some(text) = value::as_str(target) {
        text.chars().count()
    } else if let Some(bytes) = value::as_bytes(target) {
        bytes.len()
    } else if let Some(view) = value::as_memoryview(target) {
        view.len()
    } else if let Some(view) = value::as_dict_view(target) {
        crate::core::container::dict_view_len(view)
    } else if let Some(pairs) = value::as_dict(target) {
        pairs.len()
    } else if let Some((pairs, _)) = value::as_defaultdict(target) {
        pairs.len()
    } else if let Some(items) = value::as_set(target) {
        items.len()
    } else if let Some(pairs) = value::as_namespace(target) {
        pairs.len()
    } else if let Some((start, stop, step)) = value::as_range(target) {
        value::range_len(start, stop, step) as usize
    } else {
        return None;
    };
    Some(len.saturating_sub(state.index))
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

/// One step of the legacy sequence protocol (`__getitem__`).
enum GetItemStep {
    /// `__getitem__(index)` produced a value.
    Item(i64),
    /// `__getitem__` raised `IndexError`, which ends iteration.
    Exhausted,
    /// `__getitem__` raised another exception, which is pending.
    Failed,
}

/// Steps a non-native instance through `obj[index]`, the legacy sequence
/// protocol used when the class defines `__getitem__` but no `__iter__`.
///
/// Returns `None` when `obj` is not an instance or its class supplies no
/// `__getitem__`; callers then fall back to the ordinary iterator protocol.
/// CPython stops sequence iteration only at `IndexError`; every other
/// exception propagates.
fn instance_getitem(obj: i64, index: usize) -> Option<GetItemStep> {
    let class = value::as_instance(obj)?.class;
    if !matches!(
        value::class_lookup(class, "__getitem__"),
        Some(value::ClassEntry::Method(..))
    ) {
        return None;
    }
    // CPython's sequence iterator keeps a `Py_ssize_t` counter; an index that
    // does not fit reports exhaustion rather than wrapping.
    let Ok(position) = i64::try_from(index) else {
        return Some(GetItemStep::Exhausted);
    };
    let key = crate::ops::int_result(position);
    // The index may be a freshly allocated integer; the user call can collect.
    let roots = crate::heap::root_values(&[key]);
    let args = [key];
    let item =
        crate::core::methods::call(obj, b"__getitem__".as_ptr(), 11, args.len(), args.as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        return Some(if exc::pending_tag() == i64::from(exc::INDEX_ERROR) {
            GetItemStep::Exhausted
        } else {
            GetItemStep::Failed
        });
    }
    Some(GetItemStep::Item(item))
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
pub(crate) fn next_value(obj: i64, default: i64, has_default: bool) -> i64 {
    let generator = value::as_fiber(obj)
        .map(|fiber| fiber.kind == crate::fiber::FiberKind::Generator)
        .unwrap_or(false);
    if !generator && value::as_iter(obj).is_none() {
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
    let produced = if generator {
        generator_next(obj, &mut out) == 1
    } else {
        iter_next(obj, &mut out) == 1
    };
    if produced {
        return out;
    }
    // A pending exception (from the iterator itself or a generator body) is
    // the result; it must not be swallowed by a default.
    if exc::pending() {
        return value::NONE;
    }
    if has_default {
        default
    } else if generator {
        // CPython's `gen_iternext` raises `StopIteration` carrying the
        // generator's return value (`_PyGen_SetStopIterationValue`), so
        // `next(g)` exposes it as `StopIteration.value`.
        let result = value::as_fiber(obj)
            .map(|fiber| fiber.result)
            .unwrap_or(value::NONE);
        exc::raise_stop_iteration(result)
    } else {
        exc::raise_with_message(exc::STOP_ITERATION, "")
    }
}

/// `hydro_iter_next`: writes the next element to `out` and returns `1`, or
/// returns `0` at the end (no pending exception). A non-native instance whose
/// class defines `__next__` is stepped through that method, like `next()`.
/// An invalid iterator or a `NULL` out-pointer raises `TypeError` and
/// returns `0`.
pub(crate) fn iter_next(iter: i64, out: *mut i64) -> i64 {
    if out.is_null() {
        exc::raise_with_message(TYPE_ERROR, "iteration output pointer is NULL");
        return 0;
    }
    if value::as_fiber(iter)
        .map(|fiber| fiber.kind == crate::fiber::FiberKind::Generator)
        .unwrap_or(false)
    {
        return generator_next(iter, out);
    }
    // `iter()` returns a self-iterating user object unchanged, so the native
    // ABI can receive a plain instance whose class defines `__next__`.
    if value::as_iter(iter).is_none() {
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
    }
    let (target, from_callable, from_filter, exhausted) = match value::as_iter(iter) {
        Some(state) => (
            state.target,
            state.from_callable,
            state.from_filter,
            state.exhausted,
        ),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("'{}' object is not an iterator", value::type_name(iter)),
            );
            return 0;
        }
    };
    if from_callable {
        return callable_next(iter, target, exhausted, out);
    }
    if from_filter {
        return filter_next(iter, target, out);
    }
    // A generator target runs user code on resume, so no iterator borrow is
    // held across the switch.
    if value::as_fiber(target).is_some() {
        return generator_next(target, out);
    }
    let Some(state) = value::iter_state_mut(iter) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not an iterator", value::type_name(iter)),
        );
        return 0;
    };

    let target = state.target;
    // Read from the target before updating the index so a failed step never
    // advances the iterator. Files and CSV readers keep their own cursor in
    // the target; that cursor advances with each yielded line/row.
    let next = if let Some(items) = value::as_list(target) {
        items.get(state.index).copied()
    } else if let Some(s) = value::as_str(target) {
        s.chars()
            .nth(state.index)
            .map(|ch| value::str_alloc(ch.to_string()))
    } else if let Some(view) = value::as_memoryview(target) {
        if view.released {
            exc::raise_with_message(exc::VALUE_ERROR, value::MEMORYVIEW_RELEASED);
            return 0;
        }
        match value::memoryview_get(view, state.index) {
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
        match pairs.get(state.index) {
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
            .get(state.index)
            .map(|byte| crate::ops::int_result(*byte as i64))
    } else if let Some(pairs) = value::as_namespace(target) {
        // A native namespace iterates its attribute names (its `__dict__`
        // keys), like `vars(namespace)`.
        pairs
            .get(state.index)
            .map(|(name, _)| value::str_alloc(name.clone()))
    } else if let Some(pairs) = value::as_dict(target) {
        pairs.get(state.index).map(|(key, _)| *key)
    } else if let Some((pairs, _)) = value::as_defaultdict(target) {
        pairs.get(state.index).map(|(key, _)| *key)
    } else if let Some(items) = value::as_tuple(target) {
        items.get(state.index).copied()
    } else if let Some(items) = value::as_set(target) {
        items.get(state.index).copied()
    } else if let Some((start, stop, step)) = value::as_range(target) {
        value::range_item(start, stop, step, state.index).and_then(value::encode_int)
    } else if let Some(file) = value::as_file(target) {
        // `for line in f` yields each line including its trailing newline:
        // `bytes` for a binary file, `str` for a text file.
        let line = if file.binary() {
            file.readline_bytes(None)
                .map(|line| line.map(value::bytes_new))
        } else {
            file.readline(None).map(|line| line.map(value::str_alloc))
        };
        match line {
            Ok(Some(item)) => Some(item),
            Ok(None) => None,
            Err(error) => {
                value::raise_file_error(error);
                return 0;
            }
        }
    } else if value::as_csv_reader(target).is_some() {
        // The snapshot is native; a fresh list/dict is built per yielded row.
        crate::csv::reader_item(target)
    } else if let Some(template) = value::as_template(target) {
        // A template iterates its literal parts and interpolations in source
        // order, skipping empty literal parts (CPython's template iterator).
        crate::core::template::template_item(template, state.index)
    } else if value::as_instance(target).is_some() {
        // A wrapper built for the legacy sequence protocol indexes the target
        // with `__getitem__(index)` until `IndexError`; a wrapper around a
        // user iterator delegates to its `__next__` instead.
        if let Some(step) = instance_getitem(target, state.index) {
            return match step {
                GetItemStep::Item(item) => {
                    state.index += 1;
                    // SAFETY: the caller supplied a writable `i64` slot.
                    unsafe { *out = item };
                    1
                }
                // The ABI reports exhaustion as `0` with no pending
                // exception; the `IndexError` was the end-of-sequence signal.
                GetItemStep::Exhausted => {
                    exc::clear();
                    0
                }
                GetItemStep::Failed => 0,
            };
        }
        // With the same exhaustion/exception rules as the direct instance
        // path.
        let Some(step) = instance_next(target) else {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("'{}' object is not iterable", value::type_name(target)),
            );
            return 0;
        };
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
    } else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not iterable", value::type_name(target)),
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
        None => 0,
    }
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

/// Resumes a generator object for `for` loops. The yielded value becomes the
/// next element; a finished generator ends iteration; a pending exception
/// inside the body is re-raised to the caller.
fn generator_next(generator: i64, out: *mut i64) -> i64 {
    // One payload lookup for the whole step. The previous shape checked
    // `done`, resumed (another lookup), then checked error and fetched the
    // yielded value through the tagged object again: four kind checks per
    // yielded item.
    let Some(ptr) = value::fiber_raw(generator) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not an iterator",
                value::type_name(generator)
            ),
        );
        return 0;
    };
    // SAFETY: the caller holds a reference to `generator` for this call, so
    // the fiber payload is live.
    unsafe {
        if (*ptr).done {
            if (*ptr).error != value::NONE {
                crate::fiber::raise_error(generator);
            }
            return 0;
        }
        crate::fiber::resume_raw(ptr, value::NONE);
        if (*ptr).error != value::NONE {
            crate::fiber::raise_error(generator);
            return 0;
        }
        if (*ptr).done {
            return 0;
        }
        // SAFETY: `out` is checked by the public entry points.
        *out = (*ptr).yielded;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::encode_int;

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
    extern "C" fn sequence_getitem_entry(argv: *const i64) -> i64 {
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
                getitem_method(sequence_getitem_entry, "__getitem__"),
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
}

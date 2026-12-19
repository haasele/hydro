//! `asyncio`: cooperative event loop over stackful coroutine fibers.
//!
//! * `asyncio.run(coro)` drives the root coroutine on a persistent,
//!   thread-local loop: ready tasks run until one suspends in
//!   `asyncio.sleep`, in which case the loop sleeps until the earliest timer
//!   and resumes it. The loop state (queues and the heap list that roots every
//!   scheduled task) survives between `run` calls; `reset()` drops it during a
//!   runtime reset.
//! * `asyncio.create_task(coro)` schedules a coroutine on the running loop and
//!   returns it; a task is a coroutine fiber with `cancel`, `done`,
//!   `cancelled`, `result` and `exception` methods.
//! * `asyncio.current_task()` returns the task whose body is running.
//! * `asyncio.TaskGroup()` is a native class: `async with TaskGroup() as tg`
//!   waits for every `tg.create_task(...)` at exit, propagates the first
//!   failure and cancels the remaining tasks (including when the body raises).
//! * `asyncio.sleep(secs)` suspends only the calling fiber with an internal
//!   sleep request; the loop keeps running other tasks. Outside a fiber (and
//!   outside `asyncio.run`) it keeps the historical blocking behaviour.
//! * `asyncio.gather(*awaitables)` starts every coroutine in the iterable as a
//!   concurrent task, suspends the caller until all finish and returns the
//!   results in input order. The first failing task aborts the gather and its
//!   exception propagates.
//! * `asyncio.wait_for(awaitable, timeout)` schedules the awaitable and polls
//!   it until it finishes or the deadline passes (then cancels it and raises
//!   `TimeoutError`).
//! * `asyncio.timeout(delay)` is a native async context manager whose
//!   `__aexit__` raises `TimeoutError` once the deadline has passed.
//! * `asyncio.Runner()` wraps `run`/`close` and the synchronous context
//!   manager protocol over the thread's loop.
//! * `asyncio.new_event_loop()` returns a native loop handle:
//!   `run_until_complete(coro)` drives a coroutine on the thread's loop,
//!   `create_task(coro)` queues a task even while the loop is not running,
//!   `call_later(delay, callback, *args)` queues a timed callback, and
//!   `close()`/`is_closed()`/`is_running()` report and drop the loop state.
//!   `asyncio.set_event_loop`, `get_event_loop` and `get_running_loop`
//!   manage the current/running loop handles, while
//!   `asyncio.events._set_event_loop_policy` is accepted (there is no
//!   pluggable policy).
//! * `asyncio.staggered.staggered_race(coro_fns, delay)` runs the candidate
//!   coroutine functions in order and returns `(winner, index, exceptions)`.
//!
//! Known deviations: failures inside a `TaskGroup` propagate as the first
//! exception rather than as an `ExceptionGroup`; `Timeout` reports expiry when
//! the body returns instead of cancelling every suspension;
//! `staggered_race` starts its candidates sequentially (the driver has no
//! select-style wait) while keeping the result contract; and every loop handle
//! names the one single-threaded loop of its thread, so `shutdown_asyncgens()`
//! has no loop-held finalizer queue to drain (async generators are finalized
//! when their fiber is collected).
//!
//! Everything else resolves to `AttributeError` through the spec table. There
//! is one single-threaded loop with no GIL: tasks interleave only at explicit
//! suspension points.

use super::ModuleDef;

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::core::{globals, methods};
use crate::exc::{
    self, ATTRIBUTE_ERROR, BLOCKING_IO_ERROR, CANCELLED_ERROR, INTERRUPTED_ERROR,
    KEYBOARD_INTERRUPT, NOT_IMPLEMENTED_ERROR, OVERFLOW_ERROR, RUNTIME_ERROR, SYSTEM_EXIT,
    TIMEOUT_ERROR, TYPE_ERROR, VALUE_ERROR,
};
use crate::fiber::{self, FiberKind, WaitRequest};
use crate::heap;
use crate::iter;
use crate::value::{self, FALSE, NONE, TRUE};
use hydro_ir::MethodKind;

pub(crate) mod future;
pub(crate) mod stream_await;
pub(crate) mod sync;
pub(crate) mod task;

/// Failure path for a member that exists in the spec table but not here.
fn missing_attribute(function: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module 'asyncio' has no attribute '{function}'"),
    )
}

// -------------------------------------------------------------------------
// Stock Python loop fast-path callbacks
// -------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct LoopFastCache {
    generation: u64,
    class_epoch: u64,
    loop_class: i64,
    call_soon_ok: bool,
    get_debug_ok: bool,
    create_task_ok: bool,
    check_closed_ok: bool,
    base_class: i64,
    stock_call_soon: i64,
    stock_get_debug: i64,
    stock_create_task: i64,
    stock_check_closed: i64,
    handle_class: i64,
    empty_tuple: i64,
}

const LOOP_FAST_EMPTY: LoopFastCache = LoopFastCache {
    generation: u64::MAX,
    class_epoch: u64::MAX,
    loop_class: NONE,
    call_soon_ok: false,
    get_debug_ok: false,
    create_task_ok: false,
    check_closed_ok: false,
    base_class: NONE,
    stock_call_soon: NONE,
    stock_get_debug: NONE,
    stock_create_task: NONE,
    stock_check_closed: NONE,
    handle_class: NONE,
    empty_tuple: NONE,
};

thread_local! {
    static LOOP_FAST: Cell<LoopFastCache> = const { Cell::new(LOOP_FAST_EMPTY) };
    static CONTEXT_KEYWORD_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
    static LOOP_STATE_CACHE: Cell<LoopStateCacheEntry> =
        const { Cell::new(LOOP_STATE_CACHE_EMPTY) };
}

/// Cached fast-path facts about a stock loop instance's `_closed`/`_debug`/
/// `_ready` attributes. Cleared whenever the heap generation, class epoch,
/// loop identity or per-instance attribute version changes, and never cached
/// for a loop with a live `__dict__` (whose direct mutations do not bump the
/// attribute version).
#[derive(Clone, Copy)]
struct LoopStateValues {
    closed_false: bool,
    debug_present: bool,
    debug_false: bool,
    debug_value: i64,
    ready: i64,
    ready_kind: u8,
}

#[derive(Clone, Copy)]
struct LoopStateCacheEntry {
    valid: bool,
    generation: u64,
    class_epoch: u64,
    attr_version: u64,
    loop_obj: i64,
    loop_class: i64,
    values: LoopStateValues,
}

const LOOP_STATE_CACHE_EMPTY: LoopStateCacheEntry = LoopStateCacheEntry {
    valid: false,
    generation: u64::MAX,
    class_epoch: u64::MAX,
    attr_version: u64::MAX,
    loop_obj: NONE,
    loop_class: NONE,
    values: LoopStateValues {
        closed_false: false,
        debug_present: false,
        debug_false: false,
        debug_value: NONE,
        ready: NONE,
        ready_kind: 0,
    },
};

/// Reads the loop state under the attribute-table lock. Used on cache misses
/// and for loops with a live `__dict__`.
fn loop_state_read_locked(loop_obj: i64) -> LoopStateValues {
    let mut out = [None, None, None];
    value::instance_get_attrs(loop_obj, &["_closed", "_debug", "_ready"], &mut out);
    let debug_value = out[1].unwrap_or(NONE);
    let ready = match out[2] {
        Some(ready) if ready != NONE => ready,
        _ => NONE,
    };
    // `BaseEventLoop._ready` is a `collections.deque`; accept a plain list or
    // an exact deque whose `append` is the stock method so the direct append
    // below keeps Python semantics for custom containers.
    let ready_kind = if ready == NONE {
        0
    } else if value::as_list(ready).is_some() && value::as_instance(ready).is_none() {
        1
    } else if crate::modules::collections::deque_instance(ready)
        && crate::modules::collections::deque_plain_method(ready, "append")
    {
        2
    } else {
        0
    };
    LoopStateValues {
        closed_false: out[0] == Some(FALSE),
        debug_present: out[1].is_some(),
        debug_false: out[1] == Some(FALSE),
        debug_value,
        ready,
        ready_kind,
    }
}

/// Returns the cached loop state for `loop_obj` when the heap generation,
/// class epoch, loop class and attribute version still match; otherwise
/// re-reads the attributes under the table lock and refreshes the cache.
fn loop_state_values(
    loop_obj: i64,
    class: i64,
    attrs: &value::Attributes,
) -> LoopStateValues {
    let generation = crate::heap::generation();
    let epoch = value::class_epoch();
    let version = attrs.generation();
    let cached = LOOP_STATE_CACHE.with(Cell::get);
    if cached.valid
        && cached.generation == generation
        && cached.class_epoch == epoch
        && cached.loop_obj == loop_obj
        && cached.loop_class == class
        && cached.attr_version == version
    {
        return cached.values;
    }
    let values = loop_state_read_locked(loop_obj);
    // A loop with a live `__dict__` can change its visible attributes without
    // bumping the attribute-table version, so only cache the ordinary case.
    // Creating the live dictionary bumps the version and invalidates any
    // earlier entry.
    if attrs.live_dict().is_none()
        && value::class_epoch() == epoch
        && crate::heap::generation() == generation
        && attrs.generation() == version
    {
        LOOP_STATE_CACHE.with(|cell| {
            cell.set(LoopStateCacheEntry {
                valid: true,
                generation,
                class_epoch: epoch,
                attr_version: version,
                loop_obj,
                loop_class: class,
                values,
            })
        });
    }
    values
}

/// Resolves the stock loop state needed by the fast schedulers. Returns `None`
/// for custom loops/subclasses, debug loops, closed loops or non-container
/// `_ready` values so the Python `call_soon` path runs instead.
fn loop_prepare_fast_schedule(
    loop_obj: i64,
    cache: &mut LoopFastCache,
) -> Option<LoopStateValues> {
    let state = value::as_instance(loop_obj)?;
    let class = state.class;
    let (call_soon_ok, get_debug_ok, create_task_ok, check_closed_ok) =
        loop_class_capabilities(cache, class);
    let _ = (create_task_ok, check_closed_ok);
    if !(call_soon_ok && get_debug_ok) {
        return None;
    }
    let values = loop_state_values(loop_obj, class, &state.attrs);
    if !(values.closed_false && values.debug_false && values.ready_kind != 0) {
        return None;
    }
    Some(values)
}

/// Generation-keyed `asyncio.events.Handle` class for the direct fast path.
fn loop_handle_class(cache: &mut LoopFastCache) -> i64 {
    if cache.handle_class == NONE {
        if let Some(class) = globals::lookup("asyncio.events", "Handle") {
            if class != NONE && value::as_class(class).is_some() {
                cache.handle_class = class;
                crate::heap::add_thread_root(class);
            }
        }
    }
    cache.handle_class
}

/// Shared cached empty `_args` tuple for zero-argument fast handles.
fn loop_empty_args_tuple(cache: &mut LoopFastCache) -> i64 {
    if cache.empty_tuple != NONE {
        return cache.empty_tuple;
    }
    const EMPTY_ARGS_KEY: &str = "asyncio._asyncio.empty_args_tuple";
    let existing = match globals::registry_get(EMPTY_ARGS_KEY) {
        Some(existing) if existing != NONE => existing,
        _ => {
            let created = value::tuple_new(Vec::new());
            crate::heap::add_thread_root(created);
            globals::registry_set(EMPTY_ARGS_KEY, created);
            created
        }
    };
    cache.empty_tuple = existing;
    loop_fast_store(*cache);
    existing
}

fn loop_fast_load() -> LoopFastCache {
    let generation = crate::heap::generation();
    LOOP_FAST.with(|cell| {
        let mut cache = cell.get();
        if cache.generation != generation {
            cache = LoopFastCache {
                generation,
                ..LOOP_FAST_EMPTY
            };
            cell.set(cache);
        }
        cache
    })
}

fn loop_fast_store(cache: LoopFastCache) {
    LOOP_FAST.with(|cell| cell.set(cache));
}

/// Fills the stock `BaseEventLoop.call_soon`/`get_debug` function values from
/// the class once per heap generation; module absence leaves them unset so a
/// later load can still enable the fast path.
fn resolve_loop_fast_stock(cache: &mut LoopFastCache) -> bool {
    if cache.base_class == NONE {
        if let Some(class) = globals::lookup("asyncio.base_events", "BaseEventLoop") {
            if class != NONE && value::as_class(class).is_some() {
                cache.base_class = class;
                crate::heap::add_thread_root(class);
            }
        }
    }
    if cache.base_class == NONE {
        return false;
    }
    if cache.stock_call_soon == NONE {
        if let Some(function) = value::class_own_function(cache.base_class, "call_soon") {
            if value::as_function(function).is_some() {
                cache.stock_call_soon = function;
                crate::heap::add_thread_root(function);
            }
        }
    }
    if cache.stock_get_debug == NONE {
        if let Some(function) = value::class_own_function(cache.base_class, "get_debug") {
            if value::as_function(function).is_some() {
                cache.stock_get_debug = function;
                crate::heap::add_thread_root(function);
            }
        }
    }
    if cache.stock_create_task == NONE {
        if let Some(function) = value::class_own_function(cache.base_class, "create_task") {
            if value::as_function(function).is_some() {
                cache.stock_create_task = function;
                crate::heap::add_thread_root(function);
            }
        }
    }
    if cache.stock_check_closed == NONE {
        if let Some(function) = value::class_own_function(cache.base_class, "_check_closed") {
            if value::as_function(function).is_some() {
                cache.stock_check_closed = function;
                crate::heap::add_thread_root(function);
            }
        }
    }
    cache.stock_call_soon != NONE
        && cache.stock_get_debug != NONE
        && cache.stock_create_task != NONE
        && cache.stock_check_closed != NONE
}

/// Looks up a bound class method as a function value, including an ordinary
/// function stored through `Cls.name = fn` (`ClassEntry::Attr`).
fn class_callable(class: i64, name: &str) -> Option<i64> {
    match value::class_lookup(class, name)? {
        value::ClassEntry::Method(kind, function) if kind != MethodKind::Property => Some(function),
        value::ClassEntry::Method(_, function) => Some(function),
        value::ClassEntry::Attr(item) if value::as_function(item).is_some() => Some(item),
        value::ClassEntry::Attr(_) => None,
    }
}

fn loop_class_capabilities(cache: &mut LoopFastCache, class: i64) -> (bool, bool, bool, bool) {
    let epoch = value::class_epoch();
    if cache.loop_class == class && cache.class_epoch == epoch {
        return (
            cache.call_soon_ok,
            cache.get_debug_ok,
            cache.create_task_ok,
            cache.check_closed_ok,
        );
    }
    if !resolve_loop_fast_stock(cache) {
        return (false, false, false, false);
    }
    let subclass = value::is_subclass_of(class, cache.base_class);
    let call_soon_ok = subclass
        && matches!(
            value::class_lookup(class, "call_soon"),
            Some(value::ClassEntry::Method(MethodKind::Normal, function))
                if function == cache.stock_call_soon
        );
    let get_debug_ok = subclass
        && matches!(
            value::class_lookup(class, "get_debug"),
            Some(value::ClassEntry::Method(MethodKind::Normal, function))
                if function == cache.stock_get_debug
        );
    let create_task_ok =
        subclass && class_callable(class, "create_task") == Some(cache.stock_create_task);
    let check_closed_ok =
        subclass && class_callable(class, "_check_closed") == Some(cache.stock_check_closed);
    cache.loop_class = class;
    cache.class_epoch = value::class_epoch();
    cache.call_soon_ok = call_soon_ok;
    cache.get_debug_ok = get_debug_ok;
    cache.create_task_ok = create_task_ok;
    cache.check_closed_ok = check_closed_ok;
    (call_soon_ok, get_debug_ok, create_task_ok, check_closed_ok)
}

/// Whether `loop_obj` is a stock, open, non-debug loop whose
/// `create_task`/`_check_closed` are the shipped implementations. The native
/// create-task helper still checks `_task_factory` and the current Task class
/// itself before bypassing the Python path.
pub(crate) fn loop_create_task_fast_ready(loop_obj: i64) -> bool {
    let mut cache = loop_fast_load();
    let Some(state) = loop_prepare_fast_schedule(loop_obj, &mut cache) else {
        loop_fast_store(cache);
        return false;
    };
    let class = value::as_instance(loop_obj).map(|s| s.class).unwrap_or(NONE);
    let (_, _, create_task_ok, check_closed_ok) = loop_class_capabilities(&mut cache, class);
    loop_fast_store(cache);
    create_task_ok && check_closed_ok && state.closed_false && state.debug_false
}

/// Cached Hydro string value for the `context` keyword name used by the
/// Python `call_soon` fallback.
pub(crate) fn context_keyword_value() -> i64 {
    const KEY: &str = "asyncio._asyncio.context_keyword";
    let generation = crate::heap::generation();
    let (cached_generation, cached) = CONTEXT_KEYWORD_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return cached;
    }
    let keyword = match globals::registry_get(KEY) {
        Some(existing) if existing != NONE => existing,
        _ => {
            let created = value::str_alloc("context".to_string());
            crate::heap::add_thread_root(created);
            globals::registry_set(KEY, created);
            created
        }
    };
    CONTEXT_KEYWORD_CACHE.with(|cell| cell.set((generation, keyword)));
    keyword
}

/// Builds an `asyncio.events.Handle` directly and appends it to `loop._ready`
/// when the loop is a stock non-debug `BaseEventLoop`. Returns `None` when the
/// Python `call_soon` path must run instead.
fn fast_schedule_handle(
    loop_obj: i64,
    callback: i64,
    args: &[i64],
    context: i64,
) -> Option<i64> {
    let mut cache = loop_fast_load();
    let Some(state) = loop_prepare_fast_schedule(loop_obj, &mut cache) else {
        loop_fast_store(cache);
        return None;
    };
    let ready = state.ready;
    let ready_is_list = state.ready_kind == 1;
    let handle_class = loop_handle_class(&mut cache);
    if handle_class == NONE {
        loop_fast_store(cache);
        return None;
    }
    let empty_tuple = cache.empty_tuple;
    loop_fast_store(cache);

    let mut slots = [NONE; 7];
    slots[0] = loop_obj;
    slots[1] = callback;
    slots[2] = context;
    slots[3] = ready;
    let _root = future::StackRootGuard::push(&slots);
    let _args_root = (!args.is_empty()).then(|| future::StackRootGuard::push(args));
    let context_value = if context == NONE {
        let copied = crate::modules::contextvars::copy_context_internal();
        if exc::pending() {
            return Some(NONE);
        }
        _root.put(4, copied);
        copied
    } else {
        _root.put(4, context);
        context
    };
    let handle = value::instance_new(handle_class);
    _root.put(5, handle);
    let args_value = if args.is_empty() {
        if empty_tuple != NONE {
            empty_tuple
        } else {
            loop_empty_args_tuple(&mut cache)
        }
    } else {
        value::tuple_new(args.to_vec())
    };
    _root.put(6, args_value);
    value::instance_set_attrs_str(
        handle,
        &[
            ("_context", context_value),
            ("_loop", loop_obj),
            ("_callback", callback),
            ("_args", args_value),
            ("_cancelled", FALSE),
            ("_source_traceback", NONE),
            ("_repr", NONE),
        ],
    );
    let result = append_ready_item(ready, ready_is_list, handle);
    if exc::pending() {
        let _ = result;
        Some(NONE)
    } else {
        let _ = result;
        Some(handle)
    }
}

fn append_ready_item(ready: i64, ready_is_list: bool, handle: i64) -> i64 {
    if ready_is_list {
        crate::container::list_append(ready, handle)
    } else if let Some(appended) =
        crate::modules::collections::deque_try_call(ready, "append", 1, &handle)
    {
        appended
    } else {
        methods::call(ready, b"append".as_ptr(), 6, 1, &handle)
    }
}

/// Schedules an exact Task's no-argument `__step` callback, reusing one cached
/// `Handle` per Task on stock non-debug loops. Returns `None` when the loop or
/// task needs the generic python `call_soon` path.
pub(crate) fn schedule_cached_task_step(
    loop_obj: i64,
    task: i64,
    callback: i64,
    context: i64,
) -> Option<i64> {
    if !task::is_exact_task(task) {
        return None;
    }
    let mut cache = loop_fast_load();
    let Some(state) = loop_prepare_fast_schedule(loop_obj, &mut cache) else {
        loop_fast_store(cache);
        return None;
    };
    let ready = state.ready;
    let ready_is_list = state.ready_kind == 1;
    let cached = value::instance_attr(task, task::TASK_STEP_HANDLE).unwrap_or(NONE);
    if cached != NONE {
        loop_fast_store(cache);
        let slots = [loop_obj, task, ready, cached];
        let _root = future::StackRootGuard::push(&slots);
        let _ = append_ready_item(ready, ready_is_list, cached);
        if exc::pending() {
            return Some(NONE);
        }
        return Some(cached);
    }
    let handle_class = loop_handle_class(&mut cache);
    if handle_class == NONE {
        loop_fast_store(cache);
        return None;
    }
    let empty_tuple = cache.empty_tuple;
    loop_fast_store(cache);
    let mut slots = [NONE; 8];
    slots[0] = loop_obj;
    slots[1] = task;
    slots[2] = callback;
    slots[3] = context;
    slots[4] = ready;
    let _root = future::StackRootGuard::push(&slots);
    let context_value = if context == NONE {
        let copied = crate::modules::contextvars::copy_context_internal();
        if exc::pending() {
            return Some(NONE);
        }
        _root.put(5, copied);
        copied
    } else {
        _root.put(5, context);
        context
    };
    let args_value = if empty_tuple != NONE {
        empty_tuple
    } else {
        loop_empty_args_tuple(&mut cache)
    };
    _root.put(7, args_value);
    let handle = value::instance_new(handle_class);
    _root.put(6, handle);
    value::instance_set_attrs_str(
        handle,
        &[
            ("_context", context_value),
            ("_loop", loop_obj),
            ("_callback", callback),
            ("_args", args_value),
            ("_cancelled", FALSE),
            ("_source_traceback", NONE),
            ("_repr", NONE),
        ],
    );
    value::instance_setattr_str(task, task::TASK_STEP_HANDLE, handle);
    let _ = append_ready_item(ready, ready_is_list, handle);
    if exc::pending() {
        return Some(NONE);
    }
    Some(handle)
}

/// Schedules a Task's wakeup turn for a completed Future on stock non-debug
/// loops. Exact Tasks share one cached `Handle` and zero-argument dispatcher
/// callback for both step and wakeup turns; the native dispatcher reads the
/// Task's `_fut_waiter`, so no per-wakeup argument list is allocated.
pub(crate) fn schedule_cached_wakeup_handle(
    loop_obj: i64,
    task: i64,
    callback: i64,
    context: i64,
) -> Option<i64> {
    if !task::is_exact_task(task) {
        return None;
    }
    let mut cache = loop_fast_load();
    let Some(state) = loop_prepare_fast_schedule(loop_obj, &mut cache) else {
        loop_fast_store(cache);
        return None;
    };
    let ready = state.ready;
    let ready_is_list = state.ready_kind == 1;
    let cached = value::instance_attr(task, task::TASK_STEP_HANDLE).unwrap_or(NONE);
    if cached != NONE {
        loop_fast_store(cache);
        let slots = [loop_obj, task, ready, cached];
        let _root = future::StackRootGuard::push(&slots);
        let _ = append_ready_item(ready, ready_is_list, cached);
        if exc::pending() {
            return Some(NONE);
        }
        return Some(cached);
    }
    let handle_class = loop_handle_class(&mut cache);
    if handle_class == NONE {
        loop_fast_store(cache);
        return None;
    }
    if cache.empty_tuple == NONE && loop_empty_args_tuple(&mut cache) == NONE {
        loop_fast_store(cache);
        return None;
    }
    let empty_tuple = cache.empty_tuple;
    loop_fast_store(cache);
    let mut slots = [NONE; 8];
    slots[0] = loop_obj;
    slots[1] = task;
    slots[2] = callback;
    slots[3] = context;
    slots[4] = ready;
    let _root = future::StackRootGuard::push(&slots);
    let context_value = if context == NONE {
        let copied = crate::modules::contextvars::copy_context_internal();
        if exc::pending() {
            return Some(NONE);
        }
        _root.put(5, copied);
        copied
    } else {
        _root.put(5, context);
        context
    };
    let args_value = if empty_tuple != NONE {
        empty_tuple
    } else {
        loop_empty_args_tuple(&mut cache)
    };
    _root.put(7, args_value);
    let handle = value::instance_new(handle_class);
    if handle == NONE || exc::pending() {
        return Some(NONE);
    }
    _root.put(6, handle);
    value::instance_set_attrs_str(
        handle,
        &[
            ("_context", context_value),
            ("_loop", loop_obj),
            ("_callback", callback),
            ("_args", args_value),
            ("_cancelled", FALSE),
            ("_source_traceback", NONE),
            ("_repr", NONE),
        ],
    );
    value::instance_setattr_str(task, task::TASK_STEP_HANDLE, handle);
    let _ = append_ready_item(ready, ready_is_list, handle);
    if exc::pending() {
        return Some(NONE);
    }
    Some(handle)
}

fn call_soon_via_python(loop_obj: i64, callback: i64, args: &[i64], context: i64) -> i64 {
    let mark = crate::heap::root_values(&[loop_obj, callback, context]);
    crate::heap::root_values(args);
    let key = context_keyword_value();
    let pairs = [key, context];
    let result = if args.is_empty() {
        let argv = [callback];
        methods::call_kw(
            loop_obj,
            b"call_soon".as_ptr(),
            9,
            1,
            argv.as_ptr(),
            1,
            pairs.as_ptr(),
        )
    } else if args.len() == 1 {
        let argv = [callback, args[0]];
        methods::call_kw(
            loop_obj,
            b"call_soon".as_ptr(),
            9,
            2,
            argv.as_ptr(),
            1,
            pairs.as_ptr(),
        )
    } else {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(callback);
        argv.extend_from_slice(args);
        methods::call_kw(
            loop_obj,
            b"call_soon".as_ptr(),
            9,
            argv.len(),
            argv.as_ptr(),
            1,
            pairs.as_ptr(),
        )
    };
    crate::heap::release_roots(mark);
    result
}

fn schedule_soon_args(loop_obj: i64, callback: i64, args: &[i64], context: i64) -> i64 {
    if let Some(result) = fast_schedule_handle(loop_obj, callback, args, context) {
        return result;
    }
    call_soon_via_python(loop_obj, callback, args, context)
}

/// `loop.call_soon(callback, arg, context=context)` through the stock-loop
/// fast path, falling back to Python.
pub(crate) fn schedule_soon(loop_obj: i64, callback: i64, arg: i64, context: i64) -> i64 {
    let args = [arg];
    schedule_soon_args(loop_obj, callback, &args, context)
}

/// `loop.call_soon(callback, context=context)` (no positional argument).
pub(crate) fn schedule_soon_empty(loop_obj: i64, callback: i64, context: i64) -> i64 {
    schedule_soon_args(loop_obj, callback, &[], context)
}

/// Fast `loop.get_debug()` for stock loops; direct `_debug` read when the
/// loop's resolved `get_debug` is `BaseEventLoop.get_debug`.
pub(crate) fn loop_get_debug(loop_obj: i64) -> i64 {
    let mut cache = loop_fast_load();
    let state = value::as_instance(loop_obj).and_then(|instance| {
        let class = instance.class;
        let (_, get_debug_ok, _, _) = loop_class_capabilities(&mut cache, class);
        get_debug_ok.then(|| loop_state_values(loop_obj, class, &instance.attrs))
    });
    loop_fast_store(cache);
    if let Some(values) = state {
        if values.debug_present {
            return values.debug_value;
        }
    }
    methods::call(loop_obj, b"get_debug".as_ptr(), 9, 0, std::ptr::null())
}

/// Cooperative scheduler state.
///
/// Every value scheduled on the driver is also appended to `roots`, a heap
/// list that keeps it reachable for the collector while it sits in a Rust
/// `Vec` (whose buffer the collector does not scan). While the loop is alive
/// that list is registered as a persistent heap root, so a suspended task is
/// never collected between driver steps.
struct Driver {
    roots: i64,
    ready: VecDeque<i64>,
    timers: BinaryHeap<Reverse<(Instant, u64, i64)>>,
    /// Active timer sequence per task; stale heap entries are discarded lazily.
    timer_tokens: HashMap<i64, u64>,
    live_timers: usize,
    joins: HashMap<usize, JoinRecord>,
    join_by_caller: HashMap<i64, usize>,
    join_by_dependency: HashMap<i64, Vec<(usize, usize)>>,
    next_join_id: usize,
    /// `loop.call_later` callbacks waiting for their deadline.
    calls: BinaryHeap<Reverse<ScheduledCall>>,
    /// Callbacks whose deadline passed. Drained by the loop driver *outside*
    /// the thread-local borrow, because a callback may re-enter an asyncio API
    /// (`task.cancel()` wakes the scheduler).
    due_calls: Vec<(i64, Vec<i64>)>,
    next_seq: u64,
}

struct JoinRecord {
    caller: i64,
    dependencies: Vec<i64>,
    remaining: usize,
}

struct ScheduledCall {
    when: Instant,
    seq: u64,
    callback: i64,
    args: Vec<i64>,
}

impl PartialEq for ScheduledCall {
    fn eq(&self, other: &Self) -> bool {
        self.when == other.when && self.seq == other.seq
    }
}

impl Eq for ScheduledCall {}

impl PartialOrd for ScheduledCall {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScheduledCall {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.when
            .cmp(&other.when)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

impl Driver {
    fn new() -> Driver {
        Driver::with_roots(value::list_new(Vec::new()))
    }

    fn with_roots(roots: i64) -> Driver {
        Driver {
            roots,
            ready: VecDeque::new(),
            timers: BinaryHeap::new(),
            timer_tokens: HashMap::new(),
            live_timers: 0,
            joins: HashMap::new(),
            join_by_caller: HashMap::new(),
            join_by_dependency: HashMap::new(),
            next_join_id: 0,
            calls: BinaryHeap::new(),
            due_calls: Vec::new(),
            next_seq: 0,
        }
    }

    fn root(&mut self, task: i64) {
        if let Some(mut items) = value::list_items_mut(self.roots) {
            items.push(task);
        }
        crate::heap::write_barrier_edge(self.roots, task);
    }

    fn next_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    fn push_ready(&mut self, task: i64) {
        if fiber::is_scheduled(task) {
            return;
        }
        fiber::set_scheduled(task, true);
        self.root(task);
        self.ready.push_back(task);
    }

    fn push_timer(&mut self, when: Instant, task: i64) {
        if fiber::is_scheduled(task) {
            return;
        }
        fiber::set_scheduled(task, true);
        self.root(task);
        let seq = self.next_seq();
        if self.timer_tokens.insert(task, seq).is_none() {
            self.live_timers += 1;
        }
        self.timers.push(Reverse((when, seq, task)));
    }

    fn cancel_timer(&mut self, task: i64) {
        if self.timer_tokens.remove(&task).is_some() {
            self.live_timers = self.live_timers.saturating_sub(1);
        }
    }

    /// Queues a `loop.call_later` callback. Both the callback and its extra
    /// arguments are rooted in the loop's root list: they wait in a Rust
    /// vector that the collector does not scan.
    fn push_call(&mut self, when: Instant, callback: i64, args: &[i64]) {
        self.root(callback);
        for &argument in args {
            self.root(argument);
        }
        let seq = self.next_seq();
        self.calls.push(Reverse(ScheduledCall {
            when,
            seq,
            callback,
            args: args.to_vec(),
        }));
    }

    fn add_join(&mut self, caller: i64, dependencies: Vec<i64>) {
        if let Some(existing) = self.join_by_caller.get(&caller).copied() {
            self.remove_join(existing);
        }
        let id = self.next_join_id;
        self.next_join_id += 1;
        let remaining = dependencies.len();
        for &dependency in &dependencies {
            let list = self.join_by_dependency.entry(dependency).or_default();
            match list.iter_mut().find(|(existing, _)| *existing == id) {
                Some((_, count)) => *count += 1,
                None => list.push((id, 1)),
            }
        }
        self.join_by_caller.insert(caller, id);
        self.joins.insert(
            id,
            JoinRecord {
                caller,
                dependencies,
                remaining,
            },
        );
    }

    fn remove_join(&mut self, id: usize) -> Option<JoinRecord> {
        let join = self.joins.remove(&id)?;
        if self.join_by_caller.get(&join.caller) == Some(&id) {
            self.join_by_caller.remove(&join.caller);
        }
        for dependency in &join.dependencies {
            let mut empty = false;
            if let Some(list) = self.join_by_dependency.get_mut(dependency) {
                if let Some(position) = list.iter().position(|&(existing, _)| existing == id) {
                    list.remove(position);
                }
                empty = list.is_empty();
            }
            if empty {
                self.join_by_dependency.remove(dependency);
            }
        }
        Some(join)
    }

    /// Forces `task` onto the ready queue, cancelling stale timer/ready/join
    /// entries first. Used by `Task.cancel()` to interrupt a sleep.
    fn wake(&mut self, task: i64) {
        self.cancel_timer(task);
        self.ready.retain(|&queued| queued != task);
        if let Some(id) = self.join_by_caller.get(&task).copied() {
            self.remove_join(id);
        }
        fiber::set_scheduled(task, false);
        self.push_ready(task);
    }

    /// Discards stale/done timer entries at the heap top and returns the next
    /// live deadline.
    fn peek_live_timer(&mut self) -> Option<Instant> {
        if self.live_timers == 0 {
            self.timers.clear();
            return None;
        }
        loop {
            let (when, seq, task) = match self.timers.peek() {
                Some(Reverse(entry)) => *entry,
                None => return None,
            };
            if self.timer_tokens.get(&task) != Some(&seq) {
                self.timers.pop();
                continue;
            }
            if fiber::is_done(task) {
                self.timers.pop();
                self.timer_tokens.remove(&task);
                self.live_timers = self.live_timers.saturating_sub(1);
                continue;
            }
            return Some(when);
        }
    }

    /// Pops the next runnable task, parking until the earliest timer when the
    /// ready queue is empty. `None` means the loop has no work left.
    fn next_task(&mut self) -> Option<i64> {
        loop {
            while let Some(task) = self.ready.pop_front() {
                fiber::set_scheduled(task, false);
                if fiber::is_done(task) {
                    // A cancelled-before-start task never runs; wake joins.
                    self.complete(task);
                    continue;
                }
                return Some(task);
            }
            if self.peek_live_timer().is_none() && self.calls.is_empty() {
                return None;
            }
            self.wait_for_timer();
        }
    }

    /// Advances one task by one suspension interval.
    fn step(&mut self, task: i64) {
        if fiber::is_done(task) {
            self.complete(task);
            return;
        }
        fiber::resume_value(task);
        self.settle(task);
    }

    /// Schedules work after one resume: a sleep becomes a timer, a join waits
    /// for its dependencies, a bare suspension is immediately runnable.
    fn settle(&mut self, task: i64) {
        if fiber::is_done(task) {
            self.complete(task);
            return;
        }
        match fiber::take_request(task) {
            Some(WaitRequest::Sleep(duration)) => {
                let when = Instant::now() + duration;
                self.push_timer(when, task);
            }
            Some(WaitRequest::Join(tasks)) => {
                // The request was moved out of the fiber, so root the
                // dependencies while scheduling them (which may collect).
                let token = crate::heap::root_values(&tasks);
                let mut pending = Vec::new();
                for &dependency in &tasks {
                    if fiber::is_done(dependency) {
                        continue;
                    }
                    self.push_ready(dependency);
                    pending.push(dependency);
                }
                // A dependency that already failed wakes the caller
                // immediately; it may cancel or re-join the rest.
                let failed = pending.iter().any(|&item| fiber::has_error(item));
                if pending.is_empty() || failed {
                    self.push_ready(task);
                } else {
                    // Managed by the loop while it waits: a join dependency
                    // must not be treated as an unscheduled coroutine.
                    fiber::set_scheduled(task, true);
                    self.root(task);
                    self.add_join(task, pending);
                }
                crate::heap::release_roots(token);
            }
            // A bare suspension (a gathered generator yielding): treat it as
            // runnable again so iteration makes progress.
            None => self.push_ready(task),
        }
    }

    /// Records a finished task and wakes every join that was waiting for it.
    fn complete(&mut self, task: i64) {
        self.cancel_timer(task);
        if let Some(id) = self.join_by_caller.get(&task).copied() {
            self.remove_join(id);
        }
        let failed = fiber::has_error(task);
        let ids = self
            .join_by_dependency
            .remove(&task)
            .unwrap_or_default();
        for (id, count) in ids {
            let (caller, wake) = match self.joins.get_mut(&id) {
                Some(join) => {
                    let wake = if failed {
                        // Abort the gather as soon as one of its tasks fails.
                        true
                    } else {
                        join.remaining = join.remaining.saturating_sub(count);
                        join.remaining == 0
                    };
                    (join.caller, wake)
                }
                None => continue,
            };
            if fiber::is_done(caller) {
                self.remove_join(id);
                continue;
            }
            if wake {
                if let Some(join) = self.remove_join(id) {
                    fiber::set_scheduled(join.caller, false);
                    self.push_ready(join.caller);
                }
            }
        }
    }

    /// Pops the next *already runnable* task without waiting for a timer.
    /// Used to make progress on queued work while a `run_until_complete`
    /// future is already complete under the eager await model.
    fn next_ready(&mut self) -> Option<i64> {
        while let Some(task) = self.ready.pop_front() {
            fiber::set_scheduled(task, false);
            if fiber::is_done(task) {
                self.complete(task);
                continue;
            }
            return Some(task);
        }
        None
    }

    /// Moves every callback whose deadline already passed to `due_calls`.
    fn expire_calls(&mut self) {
        let now = Instant::now();
        loop {
            let due = match self.calls.peek() {
                Some(Reverse(call)) => call.when <= now,
                None => false,
            };
            if !due {
                break;
            }
            if let Some(Reverse(call)) = self.calls.pop() {
                self.due_calls.push((call.callback, call.args));
            }
        }
    }

    /// Sleeps until the earliest timer (or `call_later` deadline), parking the
    /// thread for the collector, then moves every due timer back to the ready
    /// queue and every due callback to `due_calls` for the caller to invoke.
    fn wait_for_timer(&mut self) {
        let next_timer = self.peek_live_timer();
        let next_call = self.calls.peek().map(|Reverse(call)| call.when);
        let Some(when) = next_timer.into_iter().chain(next_call).min() else {
            return;
        };
        let now = Instant::now();
        if when > now {
            fiber::blocking_sleep(when - now);
        }
        let now = Instant::now();
        loop {
            let due = match self.peek_live_timer() {
                Some(timer_when) if timer_when <= now => true,
                Some(_) => false,
                None => break,
            };
            if !due {
                break;
            }
            if let Some(Reverse((_, _, task))) = self.timers.pop() {
                self.timer_tokens.remove(&task);
                self.live_timers = self.live_timers.saturating_sub(1);
                self.ready.push_back(task);
            }
        }
        self.expire_calls();
    }

    /// Runs this (non-persistent) driver until `finished` or no work is left.
    fn run_local(&mut self, finished: &dyn Fn() -> bool) {
        loop {
            if finished() {
                return;
            }
            let Some(task) = self.next_task() else {
                return;
            };
            self.step(task);
        }
    }
}

// -------------------------------------------------------------------------
// Persistent loop
// -------------------------------------------------------------------------

/// Thread-local loop state shared by every `asyncio.run` on this thread.
struct LoopState {
    driver: Driver,
    /// Task whose body is running (`NONE` outside a step).
    current: i64,
    running: bool,
    /// Persistent heap-root slot holding `driver.roots`.
    root_slot: usize,
}

impl LoopState {
    fn new() -> LoopState {
        let driver = Driver::new();
        let root_slot = crate::heap::add_persistent_root(driver.roots);
        LoopState {
            driver,
            current: NONE,
            running: false,
            root_slot,
        }
    }

    /// Drops queued work but keeps the loop (and its persistent-root slot)
    /// alive for the next `run`.
    fn reset_work(&mut self) {
        let roots = value::list_new(Vec::new());
        // `usize::MAX` is the "no thread registration" sentinel; outside the
        // runtime there is no collector to root the driver's queue for.
        if self.root_slot != usize::MAX {
            crate::heap::set_persistent_root(self.root_slot, roots);
        }
        self.driver = Driver::with_roots(roots);
        self.current = NONE;
    }
}

thread_local! {
    static LOOP: RefCell<Option<Box<LoopState>>> = const { RefCell::new(None) };
}

/// Ensures the thread-local loop exists. The driver's roots list becomes a
/// persistent heap root at creation.
fn ensure_loop() {
    LOOP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Box::new(LoopState::new()));
        }
    });
}

fn with_loop<R>(f: impl FnOnce(&mut LoopState) -> R) -> Option<R> {
    LOOP.with(|cell| cell.borrow_mut().as_mut().map(|state| f(state)))
}

fn loop_running() -> bool {
    with_loop(|state| state.running).unwrap_or(false)
}

/// Drops the loop state. Called by `gc::heap::reset` before the heap is
/// freed; the persistent root itself is cleared by the heap reset.
pub(crate) fn reset() {
    LOOP.with(|cell| *cell.borrow_mut() = None);
    LOOP_FAST.with(|cell| cell.set(LOOP_FAST_EMPTY));
    LOOP_STATE_CACHE.with(|cell| cell.set(LOOP_STATE_CACHE_EMPTY));
    CONTEXT_KEYWORD_CACHE.with(|cell| cell.set((u64::MAX, NONE)));
    task::reset();
}

/// Wakes a task whose cancellation was requested while it sat in a timer or
/// join. Outside a running loop this is a no-op; the cancellation stays
/// queued in the fiber and is delivered on its next resume.
pub(crate) fn wake_task(task: i64) {
    LOOP.with(|cell| {
        if let Some(state) = cell.borrow_mut().as_mut() {
            if state.running {
                state.driver.wake(task);
            }
        }
    });
}

/// Resumes one task with the loop's current-task field pointing at it.
fn step_task(task: i64) {
    with_loop(|state| state.current = task);
    fiber::resume_value(task);
    with_loop(|state| {
        if state.current == task {
            state.current = NONE;
        }
        state.driver.settle(task);
    });
}

// -------------------------------------------------------------------------
// asyncio.run
// -------------------------------------------------------------------------

/// Drives the loop until `root` finishes. Returns whether it finished.
fn drive_root(root: i64) -> bool {
    loop {
        if fiber::is_done(root) {
            return true;
        }
        let Some(task) = with_loop(|state| state.driver.next_task()).flatten() else {
            // No runnable fiber: run `call_later` callbacks whose deadline
            // passed (a callback may wake a task), otherwise the loop is
            // quiescent.
            if drain_due_callbacks() {
                continue;
            }
            return fiber::is_done(root);
        };
        step_task(task);
    }
}

/// Runs the `call_later` callbacks whose deadlines passed, outside the
/// thread-local loop borrow. Returns whether any callback ran.
fn drain_due_callbacks() -> bool {
    let pending =
        with_loop(|state| std::mem::take(&mut state.driver.due_calls)).unwrap_or_default();
    if pending.is_empty() {
        return false;
    }
    for (callback, arguments) in pending {
        // Both values stay reachable through the driver's root list until the
        // loop resets, so no extra root is needed across the call.
        crate::builtins::call(callback, arguments.len(), arguments.as_ptr());
        if exc::pending() {
            let raised = exc::pending_value();
            let _ = exc::clear();
            eprintln!("Exception in callback: {}", value::to_string(raised));
        }
    }
    true
}

/// Every fiber scheduled on this loop that has not finished yet.
fn unfinished_tasks() -> Vec<i64> {
    with_loop(|state| {
        value::as_list(state.driver.roots)
            .map(|items| {
                items
                    .iter()
                    .copied()
                    .filter(|&task| fiber::is_fiber(task) && !fiber::is_done(task))
                    .collect()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Cancels every task still scheduled when `run` returns, then drives the
/// loop until they have all observed the cancellation. This mirrors CPython's
/// `asyncio.run` shutdown.
fn shutdown_leftovers(root: i64) {
    let leftovers: Vec<i64> = unfinished_tasks()
        .into_iter()
        .filter(|&task| task != root)
        .collect();
    if leftovers.is_empty() {
        return;
    }
    let token = crate::heap::root_values(&leftovers);
    for &task in &leftovers {
        fiber::cancel_value(task);
    }
    loop {
        let pending: Vec<i64> = unfinished_tasks()
            .into_iter()
            .filter(|&task| task != root)
            .collect();
        if pending.is_empty() {
            break;
        }
        let Some(task) = with_loop(|state| state.driver.next_task()).flatten() else {
            if drain_due_callbacks() {
                continue;
            }
            break;
        };
        step_task(task);
    }
    crate::heap::release_roots(token);
}

/// `asyncio.run(value)`: drives a coroutine to completion and returns its
/// result. Non-fiber values are returned unchanged (historical eager mode).
fn run(args: &[i64]) -> i64 {
    let value = args[0];
    if !fiber::is_fiber(value) {
        return value;
    }
    if fiber::kind(value) != Some(FiberKind::Coroutine) {
        return exc::raise_with_message(TYPE_ERROR, "asyncio.run() requires a coroutine");
    }
    ensure_loop();
    if loop_running() {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            "asyncio.run() cannot be called from a running event loop",
        );
    }
    with_loop(|state| {
        state.running = true;
        state.current = NONE;
        state.driver.push_ready(value);
    });
    publish_running_loop(ensure_running_loop_instance());
    let finished = drive_root(value);
    if !finished {
        with_loop(|state| {
            state.running = false;
            state.current = NONE;
            state.reset_work();
        });
        clear_running_loop();
        return exc::raise_with_message(RUNTIME_ERROR, "event loop has no runnable tasks");
    }
    // The root finished; cancel whatever it left behind before tearing down.
    shutdown_leftovers(value);
    with_loop(|state| {
        state.running = false;
        state.current = NONE;
        state.reset_work();
    });
    clear_running_loop();
    // The driver queues were reset, so root the finished task while
    // `finish_value` possibly allocates the pending exception copy.
    let token = crate::heap::root_values(&[value]);
    let result = fiber::finish_value(value);
    crate::heap::release_roots(token);
    result
}

// -------------------------------------------------------------------------
// Tasks
// -------------------------------------------------------------------------

/// `asyncio.create_task(coro)`: schedules a coroutine on the running loop.
fn create_task(args: &[i64]) -> i64 {
    let coro = args[0];
    if fiber::kind(coro) != Some(FiberKind::Coroutine) {
        return exc::raise_with_message(TYPE_ERROR, "create_task() requires a coroutine");
    }
    if !loop_running() {
        return exc::raise_with_message(RUNTIME_ERROR, "no running event loop");
    }
    let token = crate::heap::root_values(&[coro]);
    fiber::mark_owned(coro);
    with_loop(|state| state.driver.push_ready(coro));
    crate::heap::release_roots(token);
    coro
}

/// `asyncio.current_task()`: the task whose body is running, or `None`.
fn current_task() -> i64 {
    with_loop(|state| if state.running { state.current } else { NONE }).unwrap_or(NONE)
}

// -------------------------------------------------------------------------
// TaskGroup
// -------------------------------------------------------------------------

/// Marker attribute identifying the native `TaskGroup` class.
pub(crate) const TASK_GROUP_MARKER: &str = "__asyncio_task_group__";
const TASK_GROUP_TASKS: &str = "_tasks";

/// `asyncio.TaskGroup()`: the native class's zero-argument constructor.
/// Returning an instance (rather than the class) keeps both
/// `asyncio.TaskGroup()` and `from asyncio import TaskGroup` immediately
/// usable as an async context manager.
fn task_group_new() -> i64 {
    let class = task_group_class();
    let token = crate::heap::root_values(&[class]);
    let instance = value::instance_new(class);
    crate::heap::release_roots(token);
    instance
}

/// `asyncio.TaskGroup`: a native class carrying only the marker attribute.
/// State lives in instance attributes (`_tasks`), which the collector traces.
pub(crate) fn task_group_class() -> i64 {
    value::class_new_full(
        "TaskGroup".to_string(),
        NONE,
        Vec::new(),
        vec![(TASK_GROUP_MARKER.to_string(), TRUE)],
    )
}

/// Whether `obj` is an instance of the native `TaskGroup` class.
pub(crate) fn is_task_group(obj: i64) -> bool {
    let Some(state) = value::as_instance(obj) else {
        return false;
    };
    matches!(
        value::class_lookup(state.class, TASK_GROUP_MARKER),
        Some(value::ClassEntry::Attr(marker)) if marker == TRUE
    )
}

fn attribute_error(obj: i64, method: &str) -> i64 {
    let _ = obj;
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'TaskGroup' object has no attribute '{method}'"),
    )
}

/// Positional arity check for the native TaskGroup methods.
fn check_arity(recv: &str, method: &str, argc: usize, min: usize, max: usize) -> Option<i64> {
    if argc >= min && argc <= max {
        return None;
    }
    let expected = if min == max {
        format!("{min}")
    } else {
        format!("{min} to {max}")
    };
    Some(exc::raise_with_message(
        TYPE_ERROR,
        &format!("{recv}.{method}() takes {expected} arguments ({argc} given)"),
    ))
}

/// Lazily creates the `_tasks` list on `obj`.
fn ensure_tasks(obj: i64) -> i64 {
    if let Some(tasks) = value::instance_attr(obj, TASK_GROUP_TASKS) {
        return tasks;
    }
    let token = crate::heap::root_values(&[obj]);
    let tasks = value::list_new(Vec::new());
    let list_token = crate::heap::root_values(&[tasks]);
    value::instance_setattr_str(obj, TASK_GROUP_TASKS, tasks);
    crate::heap::release_roots(list_token);
    crate::heap::release_roots(token);
    tasks
}

fn tasks_of(obj: i64) -> Vec<i64> {
    value::instance_attr(obj, TASK_GROUP_TASKS)
        .and_then(value::as_list)
        .map(|tasks| tasks.to_vec())
        .unwrap_or_default()
}

fn append_task(obj: i64, task: i64) {
    let tasks = ensure_tasks(obj);
    if let Some(mut items) = value::list_items_mut(tasks) {
        items.push(task);
    }
    crate::heap::write_barrier_edge(tasks, task);
}

/// Suspends the calling fiber until every task in `tasks` is done. Reissues
/// the join after a failure wakes the caller early, so the group always
/// observes all of its tasks before reporting.
fn join_tasks(tasks: &[i64]) -> i64 {
    loop {
        let pending: Vec<i64> = tasks
            .iter()
            .copied()
            .filter(|&task| !fiber::is_done(task))
            .collect();
        if pending.is_empty() {
            return NONE;
        }
        let token = crate::heap::root_values(&pending);
        if fiber::current_value().is_some() {
            fiber::suspend_current(Some(WaitRequest::Join(pending)));
        } else {
            drive_join_tasks(&pending);
        }
        crate::heap::release_roots(token);
        if exc::pending() {
            return NONE;
        }
    }
}

/// First task that failed, in completion order.
fn first_failed(tasks: &[i64]) -> Option<i64> {
    tasks
        .iter()
        .copied()
        .filter(|&task| fiber::is_fiber(task) && fiber::has_error(task))
        .min_by_key(|&task| fiber::finish_sequence(task))
}

fn task_group_enter(obj: i64, args: &[i64]) -> i64 {
    if let Some(err) = check_arity("TaskGroup", "__aenter__", args.len(), 0, 0) {
        return err;
    }
    ensure_tasks(obj);
    // `async with` awaits `__aenter__`'s result; the group itself is the
    // awaited value, so wrap it in an already-resolved awaitable.
    resolved_awaitable_new(obj)
}

/// Waits until all `tasks` are done or one fails. Used before a `TaskGroup`
/// decides whether to cancel its remaining tasks.
fn join_until_failure(tasks: &[i64]) -> i64 {
    loop {
        if tasks.iter().any(|&task| fiber::has_error(task)) {
            return NONE;
        }
        let pending: Vec<i64> = tasks
            .iter()
            .copied()
            .filter(|&task| !fiber::is_done(task))
            .collect();
        if pending.is_empty() {
            return NONE;
        }
        let token = crate::heap::root_values(&pending);
        if fiber::current_value().is_some() {
            fiber::suspend_current(Some(WaitRequest::Join(pending)));
        } else {
            drive_join_tasks(&pending);
        }
        crate::heap::release_roots(token);
        if exc::pending() {
            return NONE;
        }
    }
}

fn task_group_exit(obj: i64, args: &[i64]) -> i64 {
    if let Some(err) = check_arity("TaskGroup", "__aexit__", args.len(), 3, 3) {
        return err;
    }
    let body_error = args[1];
    let tasks = tasks_of(obj);
    let mut rooted = tasks.clone();
    rooted.push(obj);
    rooted.push(body_error);
    let token = crate::heap::root_values(&rooted);

    if body_error != NONE {
        // The body failed: cancel every remaining task, then wait for them so
        // no work outlives the `async with` block.
        for &task in &tasks {
            if !fiber::is_done(task) {
                fiber::cancel_value(task);
            }
        }
    } else {
        // Wait for the group; the first failing task aborts the wait so the
        // remaining siblings can be cancelled, like CPython.
        join_until_failure(&tasks);
        if exc::pending() {
            crate::heap::release_roots(token);
            return NONE;
        }
    }
    if first_failed(&tasks).is_some() {
        for &task in &tasks {
            if !fiber::is_done(task) {
                fiber::cancel_value(task);
            }
        }
    }
    join_tasks(&tasks);

    let mut result = FALSE;
    if !exc::pending() {
        if body_error != NONE {
            // Do not suppress the body exception.
            result = FALSE;
        } else if let Some(failed) = first_failed(&tasks) {
            let result = fiber::raise_error(failed);
            crate::heap::release_roots(token);
            return result;
        }
    }
    crate::heap::release_roots(token);
    // `async with` awaits `__aexit__`'s result; expose the suppression flag
    // through an already-resolved awaitable.
    resolved_awaitable_new(result)
}

fn task_group_create(obj: i64, args: &[i64]) -> i64 {
    if let Some(err) = check_arity("TaskGroup", "create_task", args.len(), 1, 1) {
        return err;
    }
    let coro = args[0];
    if fiber::kind(coro) != Some(FiberKind::Coroutine) {
        return exc::raise_with_message(TYPE_ERROR, "create_task() requires a coroutine");
    }
    if !loop_running() {
        return exc::raise_with_message(RUNTIME_ERROR, "no running event loop");
    }
    let token = crate::heap::root_values(&[obj, coro]);
    append_task(obj, coro);
    fiber::mark_owned(coro);
    with_loop(|state| state.driver.push_ready(coro));
    crate::heap::release_roots(token);
    coro
}

/// Dispatch for the native `TaskGroup` class methods.
pub(crate) fn task_group_method(obj: i64, method: &str, argc: usize, argv: *const i64) -> i64 {
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("TaskGroup.{method}() received {argc} argument(s) without a buffer"),
        );
    }
    let args = if argc == 0 {
        Vec::new()
    } else {
        // SAFETY: ABI contract: `argv..argv+argc` is readable; checked above.
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    match method {
        "__aenter__" => task_group_enter(obj, &args),
        "__aexit__" => task_group_exit(obj, &args),
        "create_task" => task_group_create(obj, &args),
        _ => attribute_error(obj, method),
    }
}

// -------------------------------------------------------------------------
// Sleep and gather
// -------------------------------------------------------------------------

/// `asyncio.sleep(seconds)`: suspends the running fiber, or blocks the thread
/// when called outside a fiber.
fn sleep(args: &[i64]) -> i64 {
    match crate::modules::number(args[0]) {
        Ok(seconds) => {
            if seconds.is_nan() || seconds < 0.0 {
                exc::raise_with_message(VALUE_ERROR, "sleep length must be non-negative")
            } else if !seconds.is_finite() || seconds >= u64::MAX as f64 {
                exc::raise_with_message(OVERFLOW_ERROR, "sleep length is too large")
            } else {
                let duration = Duration::from_secs_f64(seconds);
                if fiber::current_value().is_some() {
                    fiber::suspend_current(Some(WaitRequest::Sleep(duration)))
                } else {
                    // Park for the collector while sleeping; no runtime lock
                    // is held across the block.
                    fiber::blocking_sleep(duration);
                    NONE
                }
            }
        }
        Err(err) => err,
    }
}

const HYDRO_SLEEP_FN_KEY: &str = "asyncio._asyncio.fn._hydro_sleep";

thread_local! {
    static HYDRO_SLEEP_CLASS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
    static SLEEP_RESULT_CALLBACK_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
    static ZERO_SLEEP_AWAITABLE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
}

/// Shared immutable awaitable returned by `asyncio.sleep(0)` with the default
/// result. The native await path recognizes it by identity and yields without
/// mutating any per-await state, so a sleep(0) round trip allocates no heap
/// object. Other delays, explicit results and non-zero invalid values keep the
/// ordinary stateful `_HydroSleepAwaitable` instance.
fn zero_sleep_awaitable() -> Option<i64> {
    let generation = crate::heap::generation();
    let (cached_generation, cached) = ZERO_SLEEP_AWAITABLE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let class = hydro_sleep_class()?;
    let obj = value::instance_new(class);
    if obj == NONE || exc::pending() {
        return None;
    }
    let roots = crate::heap::root_values(&[obj]);
    value::instance_set_attrs_str(
        obj,
        &[("delay", crate::ops::int_result(0)), ("result", NONE)],
    );
    if exc::pending() {
        crate::heap::release_roots(roots);
        return None;
    }
    crate::heap::add_thread_root(obj);
    ZERO_SLEEP_AWAITABLE.with(|cell| cell.set((generation, obj)));
    crate::heap::release_roots(roots);
    Some(obj)
}

fn is_zero_sleep_awaitable(obj: i64) -> bool {
    let generation = crate::heap::generation();
    let (cached_generation, cached) = ZERO_SLEEP_AWAITABLE.with(Cell::get);
    cached_generation == generation && cached != NONE && cached == obj
}

fn hydro_sleep_class() -> Option<i64> {
    let generation = crate::heap::generation();
    let (cached_generation, cached) = HYDRO_SLEEP_CLASS_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let class = globals::lookup("asyncio.tasks", "_HydroSleepAwaitable")?;
    if class == NONE || value::as_class(class).is_none() {
        return None;
    }
    crate::heap::add_thread_root(class);
    HYDRO_SLEEP_CLASS_CACHE.with(|cell| cell.set((generation, class)));
    Some(class)
}

/// Whether `obj` is an exact `asyncio.tasks._HydroSleepAwaitable` instance.
pub(crate) fn is_hydro_sleep_awaitable(obj: i64) -> bool {
    let Some(state) = value::as_instance(obj) else {
        return false;
    };
    hydro_sleep_class().is_some_and(|class| state.class == class)
}

/// Whether `obj` is a `_HydroSleepAwaitable` instance or subclass instance.
pub(crate) fn is_hydro_sleep_awaitable_subclass(obj: i64) -> bool {
    let Some(state) = value::as_instance(obj) else {
        return false;
    };
    let Some(class) = hydro_sleep_class() else {
        return false;
    };
    value::is_subclass_of(state.class, class)
}

fn hydro_sleep_function() -> i64 {
    if let Some(cached) = globals::registry_get(HYDRO_SLEEP_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("asyncio.tasks", "sleep", usize::MAX);
    value::function_set_signature(
        function,
        vec![
            value::ParamMeta {
                name: "delay".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "result".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(function, hydro_sleep_new_entry as *const () as usize);
    crate::heap::add_thread_root(function);
    globals::registry_set(HYDRO_SLEEP_FN_KEY, function);
    function
}

extern "C" fn hydro_sleep_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[delay, result]`.
    let (delay, result) = unsafe { (*argv, *argv.add(1)) };
    hydro_sleep_new(delay, result)
}

fn hydro_sleep_new(delay: i64, result: i64) -> i64 {
    if result == NONE {
        let is_zero = match value::as_integer(delay) {
            Some(0) => true,
            _ => value::as_float(delay).is_some_and(|seconds| seconds == 0.0),
        };
        if is_zero {
            if let Some(singleton) = zero_sleep_awaitable() {
                return singleton;
            }
        }
    }
    let mark = crate::heap::root_values(&[delay, result]);
    let Some(class) = hydro_sleep_class() else {
        crate::heap::release_roots(mark);
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "module 'asyncio.tasks' has no attribute '_HydroSleepAwaitable'",
        );
    };
    let obj = value::instance_new(class);
    if obj == NONE || exc::pending() {
        crate::heap::release_roots(mark);
        return if exc::pending() { NONE } else { obj };
    }
    crate::heap::push_scoped_root(obj);
    value::instance_set_attrs_str(obj, &[("delay", delay), ("result", result)]);
    let outcome = if exc::pending() { NONE } else { obj };
    crate::heap::release_roots(mark);
    outcome
}

fn sleep_result_callback() -> i64 {
    let generation = crate::heap::generation();
    let (cached_generation, cached) = SLEEP_RESULT_CALLBACK_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return cached;
    }
    let Some(callback) = globals::lookup("asyncio.futures", "_set_result_unless_cancelled") else {
        return NONE;
    };
    if callback == NONE || value::as_function(callback).is_none() {
        return NONE;
    }
    crate::heap::add_thread_root(callback);
    SLEEP_RESULT_CALLBACK_CACHE.with(|cell| cell.set((generation, callback)));
    callback
}

fn sleep_running_loop() -> i64 {
    let task = task::running_task_state();
    if task != NONE && value::as_instance(task).is_some() {
        let (task_loop, _) = future::future_loop_and_blocking(task);
        if task_loop != NONE {
            return task_loop;
        }
    }
    task::running_loop_state()
}

fn set_sleep_state(obj: i64, state: i64) {
    value::instance_setattr_str(obj, "_state", crate::ops::int_result(state));
}

/// Cancels a sleep timer without clobbering an already pending exception.
fn cancel_sleep_timer(timer: i64) {
    if timer == NONE {
        return;
    }
    let pending = if exc::pending() {
        let previous = exc::take_pending_value();
        Some((previous, crate::heap::root_values(&[previous])))
    } else {
        None
    };
    let _ = methods::call(
        timer,
        b"cancel".as_ptr(),
        6,
        0,
        std::ptr::null(),
    );
    if let Some((previous, token)) = pending {
        if exc::pending() {
            exc::clear();
        }
        exc::restore_pending_value(previous);
        crate::heap::release_roots(token);
    }
}

fn await_hydro_sleep_inner(obj: i64) -> i64 {
    let mut attrs = [None; 5];
    value::instance_get_attrs(
        obj,
        &["delay", "result", "_state", "_future", "_timer"],
        &mut attrs,
    );
    let delay = attrs[0].unwrap_or(NONE);
    let result_value = attrs[1].unwrap_or(NONE);
    let state = attrs[2].and_then(value::as_integer).unwrap_or(0);
    let future_value = attrs[3].unwrap_or(NONE);
    let timer_value = attrs[4].unwrap_or(NONE);
    match state {
        0 => {
            let seconds = match crate::modules::number(delay) {
                Ok(seconds) => seconds,
                Err(err) => {
                    set_sleep_state(obj, 2);
                    return err;
                }
            };
            if seconds <= 0.0 {
                let _ = fiber::await_yield(NONE);
                if exc::pending() {
                    set_sleep_state(obj, 2);
                    return NONE;
                }
                set_sleep_state(obj, 2);
                return result_value;
            }
            if seconds.is_nan() {
                set_sleep_state(obj, 2);
                return exc::raise_with_message(VALUE_ERROR, "Invalid delay: NaN (not a number)");
            }
            if !seconds.is_finite() {
                set_sleep_state(obj, 2);
                return exc::raise_with_message(OVERFLOW_ERROR, "sleep length is too large");
            }
            let loop_value = sleep_running_loop();
            if loop_value == NONE {
                set_sleep_state(obj, 2);
                return exc::raise_with_message(RUNTIME_ERROR, "no running event loop");
            }
            let setup_mark = crate::heap::root_values(&[loop_value]);
            let class = future::future_class();
            if class == NONE || exc::pending() {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return if exc::pending() {
                    NONE
                } else {
                    exc::raise_with_message(RUNTIME_ERROR, "could not create Future")
                };
            }
            crate::heap::push_scoped_root(class);
            let fut = value::instance_new(class);
            if fut == NONE || exc::pending() {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return if exc::pending() {
                    NONE
                } else {
                    exc::raise_with_message(RUNTIME_ERROR, "could not create Future")
                };
            }
            crate::heap::push_scoped_root(fut);
            let _ = future::future_init_internal(fut, loop_value);
            if exc::pending() {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return NONE;
            }
            let callback = sleep_result_callback();
            if callback == NONE {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    "module 'asyncio.futures' has no attribute '_set_result_unless_cancelled'",
                );
            }
            let args = [delay, callback, fut, result_value];
            let timer = methods::call(loop_value, b"call_later".as_ptr(), 10, 4, args.as_ptr());
            if exc::pending() {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return NONE;
            }
            crate::heap::push_scoped_root(timer);
            value::instance_set_attrs_str(
                obj,
                &[
                    ("_future", fut),
                    ("_timer", timer),
                    ("_state", crate::ops::int_result(1)),
                ],
            );
            future::future_blocking_set(fut, TRUE);
            if exc::pending() {
                set_sleep_state(obj, 2);
                crate::heap::release_roots(setup_mark);
                return NONE;
            }
            crate::heap::release_roots(setup_mark);
            let _ = fiber::await_yield(fut);
            if exc::pending() {
                cancel_sleep_timer(timer);
                set_sleep_state(obj, 2);
                return NONE;
            }
            let outcome = future::future_get_result_internal(fut);
            if exc::pending() {
                cancel_sleep_timer(timer);
                set_sleep_state(obj, 2);
                return NONE;
            }
            let outcome_token = crate::heap::root_values(&[outcome]);
            cancel_sleep_timer(timer);
            set_sleep_state(obj, 2);
            let failed = exc::pending();
            crate::heap::release_roots(outcome_token);
            if failed {
                return NONE;
            }
            outcome
        }
        1 => {
            set_sleep_state(obj, 2);
            let outcome = if future_value != NONE {
                future::future_get_result_internal(future_value)
            } else {
                result_value
            };
            if exc::pending() {
                cancel_sleep_timer(timer_value);
                return NONE;
            }
            let outcome_token = crate::heap::root_values(&[outcome]);
            cancel_sleep_timer(timer_value);
            let failed = exc::pending();
            crate::heap::release_roots(outcome_token);
            if failed {
                return NONE;
            }
            outcome
        }
        _ => exc::raise_with_message(RUNTIME_ERROR, "cannot reuse already awaited coroutine"),
    }
}

const DEQUE_POPLEFT_FN_KEY: &str = "asyncio._asyncio.fn._hydro_deque_popleft";
const RUN_READY_BATCH_FN_KEY: &str = "asyncio._asyncio.fn._hydro_run_ready_batch";
const RUN_ONCE_IO_FN_KEY: &str = "asyncio._asyncio.fn._hydro_run_once_io";
const RUN_FOREVER_IO_FN_KEY: &str = "asyncio._asyncio.fn._hydro_run_forever_io";
const STREAM_FEED_DATA_FN_KEY: &str = "asyncio._asyncio.fn._hydro_stream_feed_data";
const PROTOCOL_DATA_RECEIVED_FN_KEY: &str =
    "asyncio._asyncio.fn._hydro_protocol_data_received";
const TRANSPORT_READ_READY_FN_KEY: &str =
    "asyncio._asyncio.fn._hydro_transport_read_ready";
const TRANSPORT_WRITE_FN_KEY: &str = "asyncio._asyncio.fn._hydro_transport_write";
const GATHER_SCHEDULE_FN_KEY: &str = "asyncio._asyncio.fn._hydro_gather_schedule";
const GATHER_COLLECT_FN_KEY: &str = "asyncio._asyncio.fn._hydro_gather_collect";
const GATHER_STATE_FN_KEY: &str = "asyncio._asyncio.fn._hydro_gather_state";
const GATHER_STATE_CLASS_KEY: &str = "asyncio._asyncio.gather_state_class";

fn gather_state_function() -> i64 {
    if let Some(cached) = globals::registry_get(GATHER_STATE_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_gather_state", 3);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("children"),
            positional_parameter("cur_task"),
            positional_parameter("return_exceptions"),
        ],
    );
    value::function_set_full_entry(function, gather_state_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(GATHER_STATE_FN_KEY, function);
    function
}

fn gather_state_class() -> i64 {
    if let Some(cached) = globals::registry_get(GATHER_STATE_CLASS_KEY) {
        return cached;
    }
    let methods = vec![native_method(
        "_done",
        "_asyncio_gather_done",
        gather_done_entry,
        vec![self_parameter(), positional_parameter("fut")],
    )];
    let class = value::class_new_full("_GatherState".to_string(), NONE, methods, Vec::new());
    heap::add_thread_root(class);
    globals::registry_set(GATHER_STATE_CLASS_KEY, class);
    class
}

extern "C" fn gather_state_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has three positional slots.
    let children = unsafe { *argv };
    let cur_task = unsafe { *argv.add(1) };
    let return_exceptions = unsafe { *argv.add(2) };
    let class = gather_state_class();
    let state = value::instance_new(class);
    if state == NONE || exc::pending() {
        return NONE;
    }
    let slots = [state, children, cur_task, return_exceptions];
    let _roots = future::StackRootGuard::push(&slots);
    value::instance_set_attrs_str(
        state,
        &[
            ("children", children),
            ("cur_task", cur_task),
            ("return_exceptions", value::bool_value(value::truthy(return_exceptions))),
            ("nfinished", crate::ops::int_result(0)),
            ("nfuts", NONE),
            ("outer", NONE),
        ],
    );
    if exc::pending() {
        return NONE;
    }
    state
}

extern "C" fn gather_done_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, fut]`.
    let state = unsafe { *argv };
    let child = unsafe { *argv.add(1) };
    gather_done(state, child)
}

fn gather_discard_awaited(children: i64, cur_task: i64) -> bool {
    if cur_task == NONE {
        return true;
    }
    let Some(items) = value::as_list(children) else {
        return false;
    };
    for &item in items.iter() {
        let _ = future::future_awaited_by_discard_internal(item, cur_task);
        if exc::pending() {
            return false;
        }
    }
    true
}

/// Native completion callback for gather's all-coroutine fast path. Mirrors
/// the Python `_done_callback`: records completion progress, propagates the
/// first failure/cancellation to `outer`, and on the last child builds the
/// input-ordered result list natively.
fn gather_done(state: i64, child: i64) -> i64 {
    let slots = [state, child, NONE, NONE, NONE, NONE, NONE, NONE];
    let roots = future::StackRootGuard::push(&slots);
    let mut out = [None, None, None, None, None, None];
    value::instance_get_attrs(
        state,
        &[
            "outer",
            "children",
            "nfuts",
            "nfinished",
            "return_exceptions",
            "cur_task",
        ],
        &mut out,
    );
    let outer = out[0].unwrap_or(NONE);
    let children = out[1].unwrap_or(NONE);
    let nfuts = out[2].and_then(value::as_integer).unwrap_or(0);
    let nfinished = out[3].and_then(value::as_integer).unwrap_or(0) + 1;
    let return_exceptions = out[4].is_some_and(value::truthy);
    let cur_task = out[5].unwrap_or(NONE);
    if outer == NONE || children == NONE {
        return NONE;
    }
    roots.put(2, outer);
    roots.put(3, children);
    roots.put(4, cur_task);
    if future::future_state(outer) != future::FUTURE_PENDING {
        if future::future_state(child) == future::FUTURE_FINISHED {
            let _ = future::future_get_exception_internal(child);
            if exc::pending() {
                return NONE;
            }
        }
        return NONE;
    }
    value::instance_setattr_str(state, "nfinished", crate::ops::int_result(nfinished));
    if exc::pending() {
        return NONE;
    }
    if !gather_discard_awaited_for(child, cur_task) {
        return NONE;
    }
    let child_state = future::future_state(child);
    if !return_exceptions {
        if child_state == future::FUTURE_CANCELLED {
            let error = future::future_make_cancelled_error_internal(child);
            if exc::pending() || error == NONE {
                return NONE;
            }
            roots.put(5, error);
            if exc::pending() || !gather_discard_awaited(children, cur_task) {
                return NONE;
            }
            let value = future::future_set_exception_internal(outer, error);
            if exc::pending() {
                return NONE;
            }
            let _ = value;
            return NONE;
        }
        if child_state == future::FUTURE_FINISHED {
            let error = future::future_get_exception_internal(child);
            if exc::pending() {
                return NONE;
            }
            if error != NONE {
                roots.put(5, error);
                if !gather_discard_awaited(children, cur_task) {
                    return NONE;
                }
                let _ = future::future_set_exception_internal(outer, error);
                if exc::pending() {
                    return NONE;
                }
                return NONE;
            }
        }
    }
    if nfinished == nfuts {
        let Some(items) = value::as_list(children) else {
            return NONE;
        };
        let results = value::list_new(Vec::new());
        if results == NONE || exc::pending() {
            return NONE;
        }
        roots.put(6, results);
        let cancelled_class = globals::lookup("asyncio.exceptions", "CancelledError").unwrap_or(NONE);
        for &item in items.iter() {
            if return_exceptions && future::future_state(item) == future::FUTURE_CANCELLED {
                let msg = future::future_cancel_message(item);
                let msg = if msg == NONE {
                    value::str_alloc(String::new())
                } else {
                    msg
                };
                roots.put(7, msg);
                if exc::pending() {
                    return NONE;
                }
                let args = [msg];
                let error = if cancelled_class != NONE {
                    crate::builtins::call(cancelled_class, 1, args.as_ptr())
                } else {
                    exc::exception_value_from_call(CANCELLED_ERROR, &args, &[])
                };
                if error == NONE || exc::pending() {
                    return NONE;
                }
                roots.put(7, error);
                let _ = crate::core::container::list_append(results, error);
            } else {
                let error = future::future_get_exception_internal(item);
                if exc::pending() {
                    return NONE;
                }
                let value = if error == NONE {
                    future::future_result_value(item)
                } else {
                    error
                };
                roots.put(7, value);
                let _ = crate::core::container::list_append(results, value);
            }
            if exc::pending() {
                return NONE;
            }
        }
        let cancelled_outer = value::instance_attr(outer, "_cancel_requested").unwrap_or(NONE);
        if value::truthy(cancelled_outer) {
            let last = items.last().copied().unwrap_or(child);
            let error = future::future_make_cancelled_error_internal(last);
            if error == NONE || exc::pending() {
                return NONE;
            }
            roots.put(5, error);
            let _ = future::future_set_exception_internal(outer, error);
        } else {
            let _ = future::future_set_result_internal(outer, results);
        }
        if exc::pending() {
            return NONE;
        }
    }
    NONE
}

fn gather_discard_awaited_for(child: i64, cur_task: i64) -> bool {
    if cur_task == NONE {
        return true;
    }
    let _ = future::future_awaited_by_discard_internal(child, cur_task);
    !exc::pending()
}

fn gather_collect_function() -> i64 {
    if let Some(cached) = globals::registry_get(GATHER_COLLECT_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_gather_collect", 3);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("children"),
            positional_parameter("task_class"),
            positional_parameter("future_class"),
        ],
    );
    value::function_set_full_entry(function, gather_collect_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(GATHER_COLLECT_FN_KEY, function);
    function
}

extern "C" fn gather_collect_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has three positional slots.
    let children = unsafe { *argv };
    let task_class = unsafe { *argv.add(1) };
    let future_class = unsafe { *argv.add(2) };
    gather_collect(children, task_class, future_class)
}

/// Collects results for an all-successful exact Task/Future gather. Returns
/// `None` when any child is not an exact Task/Future or is not finished, so
/// the Python fallback handles cancellation/exception reporting.
fn gather_collect(children: i64, task_class: i64, future_class: i64) -> i64 {
    let Some(items) = value::as_list(children) else {
        return NONE;
    };
    let slots = [children, NONE];
    let roots = future::StackRootGuard::push(&slots);
    let result = value::list_new(Vec::new());
    if result == NONE || exc::pending() {
        return NONE;
    }
    roots.put(1, result);
    for &child in items.iter() {
        let Some(class) = value::instance_class_value(child) else {
            return NONE;
        };
        if class != task_class && class != future_class {
            return NONE;
        }
        if future::future_state(child) != future::FUTURE_FINISHED {
            return NONE;
        }
        let item = future::future_get_result_internal(child);
        if exc::pending() {
            return NONE;
        }
        let _ = crate::core::container::list_append(result, item);
        if exc::pending() {
            return NONE;
        }
    }
    result
}

fn gather_schedule_function() -> i64 {
    if let Some(cached) = globals::registry_get(GATHER_SCHEDULE_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_gather_schedule", 6);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("coros"),
            positional_parameter("children"),
            positional_parameter("loop"),
            positional_parameter("cur_task"),
            positional_parameter("callback"),
            positional_parameter("context"),
        ],
    );
    value::function_set_full_entry(function, gather_schedule_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(GATHER_SCHEDULE_FN_KEY, function);
    function
}

extern "C" fn gather_schedule_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has six positional slots.
    let coros = unsafe { *argv };
    let children = unsafe { *argv.add(1) };
    let loop_obj = unsafe { *argv.add(2) };
    let cur_task = unsafe { *argv.add(3) };
    let callback = unsafe { *argv.add(4) };
    let context = unsafe { *argv.add(5) };
    gather_schedule(coros, children, loop_obj, cur_task, callback, context)
}

/// Schedules `gather(*coroutines)` on the stock running loop without a Python
/// loop over every coroutine. Returns the number of unique tasks scheduled, or
/// `None` (leaving `children` untouched) when any argument or loop shape needs
/// the generic Python path.
fn gather_schedule(
    coros: i64,
    children: i64,
    loop_obj: i64,
    cur_task: i64,
    callback: i64,
    context: i64,
) -> i64 {
    let Some(items) = value::as_tuple(coros) else {
        return NONE;
    };
    if items.is_empty()
        || loop_obj == NONE
        || callback == NONE
        || context == NONE
        || value::as_list(children).is_none()
    {
        return NONE;
    }
    if !task::gather_loop_supported(loop_obj) {
        return NONE;
    }
    if !items
        .iter()
        .all(|&coro| task::gather_coro_supported(coro))
    {
        return NONE;
    }
    let slots = [coros, children, loop_obj, cur_task, callback, context, NONE, NONE];
    let roots = future::StackRootGuard::push(&slots);
    let mut seen: HashMap<i64, i64> = HashMap::with_capacity(items.len());
    let mut nfuts: i64 = 0;
    for &coro in items {
        let fut = if let Some(&existing) = seen.get(&coro) {
            existing
        } else {
            let Some(created) = task::gather_create_coro_task(coro, loop_obj) else {
                return NONE;
            };
            if created == NONE || exc::pending() {
                return NONE;
            }
            roots.put(6, created);
            value::instance_setattr_str(created, task::TASK_LOG_DESTROY_PENDING, FALSE);
            if exc::pending() {
                return NONE;
            }
            if cur_task != NONE {
                let _ = future::future_awaited_by_add_internal(created, cur_task);
                if exc::pending() {
                    return NONE;
                }
            }
            let _ = future::future_add_done_callback_internal(created, callback, context);
            if exc::pending() {
                return NONE;
            }
            seen.insert(coro, created);
            nfuts += 1;
            created
        };
        roots.put(7, fut);
        let _ = crate::core::container::list_append(children, fut);
        if exc::pending() {
            return NONE;
        }
    }
    crate::ops::int_result(nfuts)
}

fn run_ready_batch_function() -> i64 {
    if let Some(cached) = globals::registry_get(RUN_READY_BATCH_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_run_ready_batch", 3);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("ready"),
            positional_parameter("handle_class"),
            positional_parameter("timer_handle_class"),
        ],
    );
    value::function_set_full_entry(function, run_ready_batch_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(RUN_READY_BATCH_FN_KEY, function);
    function
}

extern "C" fn run_ready_batch_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has three positional slots.
    let ready = unsafe { *argv };
    let handle_class = unsafe { *argv.add(1) };
    let timer_class = unsafe { *argv.add(2) };
    run_ready_batch(ready, handle_class, timer_class)
}

fn is_fatal_callback_exception(error: i64) -> bool {
    value::exception_data(error).is_some_and(|data| {
        data.tag == exc::KEYBOARD_INTERRUPT || data.tag == exc::SYSTEM_EXIT
    })
}

/// Pops and runs one ready batch for the stock non-debug event loop without
/// entering Python bytecode per Handle. Mirrors ``BaseEventLoop._run_once``:
/// snapshot the current ready count, skip cancelled handles, execute exact
/// Handle/TimerHandle callbacks inside their Context, and report ordinary
/// exceptions through Handle._run_exception while propagating SystemExit and
/// KeyboardInterrupt.
fn run_ready_batch(ready: i64, handle_class: i64, timer_class: i64) -> i64 {
    let len_value = crate::builtins::len(ready);
    if exc::pending() {
        return NONE;
    }
    let Some(ntodo) = value::as_integer(len_value) else {
        return exc::raise_with_message(TYPE_ERROR, "ready queue length is not an integer");
    };
    let slots = [
        ready,
        handle_class,
        timer_class,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
    ];
    let roots = future::StackRootGuard::push(&slots);
    let mut executed = 0;
    while executed < ntodo {
        executed += 1;
        let handle = match crate::modules::collections::deque_try_call(
            ready,
            "popleft",
            0,
            std::ptr::null(),
        ) {
            Some(item) => item,
            None => methods::call(ready, b"popleft".as_ptr(), 7, 0, std::ptr::null()),
        };
        if exc::pending() {
            return NONE;
        }
        roots.put(3, handle);
        roots.put(4, NONE);
        roots.put(5, NONE);
        roots.put(6, NONE);
        let mut out = [None, None, None, None];
        value::instance_get_attrs(
            handle,
            &["_cancelled", "_context", "_callback", "_args"],
            &mut out,
        );
        if exc::pending() {
            return NONE;
        }
        if out[0].is_some_and(value::truthy) {
            continue;
        }
        let context = out[1].unwrap_or(NONE);
        let callback = out[2].unwrap_or(NONE);
        let args = out[3].unwrap_or(NONE);
        roots.put(4, context);
        roots.put(5, callback);
        roots.put(6, args);
        let exact = value::instance_class_value(handle).is_some_and(|class| {
            class == handle_class || class == timer_class
        });
        if !exact {
            let _ = methods::call(handle, b"_run".as_ptr(), 4, 0, std::ptr::null());
            if exc::pending() {
                return NONE;
            }
            continue;
        }
        let Some(items) = value::as_list(args).or_else(|| value::as_tuple(args)) else {
            // Preserve generic Handle._run's iterable *args fallback.
            let _ = methods::call(handle, b"_run".as_ptr(), 4, 0, std::ptr::null());
            if exc::pending() {
                return NONE;
            }
            continue;
        };
        if callback == NONE {
            let _ = methods::call(handle, b"_run".as_ptr(), 4, 0, std::ptr::null());
            if exc::pending() {
                return NONE;
            }
            continue;
        }
        let mut task_callback = None;
        let mut gather_callback = None;
        if let Some(func) = value::as_function(callback) {
            if let value::FunctionBody::BoundMethod {
                receiver,
                function,
                ..
            } = &func.body
            {
                if *function != NONE {
                    match value::function_native_name(*function) {
                        Some("_asyncio_task_dispatch") => task_callback = Some(*receiver),
                        Some("_asyncio_gather_done") if items.len() == 1 => {
                            gather_callback = Some(*receiver)
                        }
                        _ => {}
                    }
                }
            }
        }
        if crate::modules::contextvars::is_context(context)
            && (task_callback.is_some() || gather_callback.is_some())
        {
            if let Some(task) = task_callback {
                let future = items.first().copied().unwrap_or(NONE);
                let _ = crate::modules::contextvars::run_in_context_direct(context, || {
                    task::dispatch_task(task, future)
                });
            } else if let Some(state) = gather_callback {
                let child = items[0];
                let _ = crate::modules::contextvars::run_in_context_direct(context, || {
                    gather_done(state, child)
                });
            }
        } else {
            let _ = crate::modules::contextvars::run_with_context(context, callback, items);
        }
        if exc::pending() {
            let error = exc::take_pending_value();
            if is_fatal_callback_exception(error) {
                exc::restore_pending_value(error);
                return NONE;
            }
            roots.put(7, error);
            let args = [error];
            let _ = methods::call(
                handle,
                b"_run_exception".as_ptr(),
                14,
                1,
                args.as_ptr(),
            );
            if exc::pending() {
                return NONE;
            }
            roots.put(7, NONE);
        }
    }
    NONE
}

// -------------------------------------------------------------------------
// Native asyncio selector/stream I/O fast paths
// -------------------------------------------------------------------------

/// Cached stock stream/transport class identities and canonical hooks.
///
/// The cache is refreshed on heap-generation or class-epoch changes; every
/// cached heap value is registered as a persistent thread root so a collection
/// cannot reclaim it while it sits in the Rust-side cache.
#[derive(Clone, Copy)]
struct IoFastCache {
    generation: u64,
    class_epoch: u64,
    stream_reader_class: i64,
    stream_protocol_class: i64,
    socket_transport_class: i64,
    read_ready_data_fn: i64,
    max_size: i64,
}

const IO_FAST_EMPTY: IoFastCache = IoFastCache {
    generation: u64::MAX,
    class_epoch: u64::MAX,
    stream_reader_class: NONE,
    stream_protocol_class: NONE,
    socket_transport_class: NONE,
    read_ready_data_fn: NONE,
    max_size: 0,
};

thread_local! {
    static IO_FAST: Cell<IoFastCache> = const { Cell::new(IO_FAST_EMPTY) };
}

fn io_class(module: &str, name: &str) -> i64 {
    match globals::lookup(module, name) {
        Some(class) if class != NONE && value::as_class(class).is_some() => {
            heap::add_thread_root(class);
            class
        }
        _ => NONE,
    }
}

fn io_fast_load() -> IoFastCache {
    let generation = heap::generation();
    let epoch = value::class_epoch();
    let cached = IO_FAST.with(Cell::get);
    if cached.generation == generation
        && cached.class_epoch == epoch
        && cached.stream_reader_class != NONE
        && cached.stream_protocol_class != NONE
        && cached.socket_transport_class != NONE
    {
        return cached;
    }
    let mut cache = IoFastCache {
        generation,
        class_epoch: epoch,
        ..IO_FAST_EMPTY
    };
    cache.stream_reader_class = io_class("asyncio.streams", "StreamReader");
    cache.stream_protocol_class = io_class("asyncio.streams", "StreamReaderProtocol");
    cache.socket_transport_class =
        io_class("asyncio.selector_events", "_SelectorSocketTransport");
    if cache.socket_transport_class != NONE {
        if let Some(function) = value::class_own_function(
            cache.socket_transport_class,
            "_read_ready__data_received",
        ) {
            // Once resolved, a changed class method disables the fast path
            // instead of silently adopting the new implementation.
            let changed = cached.generation == generation
                && cached.read_ready_data_fn != NONE
                && function != cached.read_ready_data_fn;
            if !changed && value::as_function(function).is_some() {
                heap::add_thread_root(function);
                cache.read_ready_data_fn = function;
            }
        }
        if let Some(value::ClassEntry::Attr(item)) =
            value::class_lookup(cache.socket_transport_class, "max_size")
        {
            if let Some(size) = value::as_integer(item) {
                cache.max_size = size;
            }
        }
    }
    IO_FAST.with(|cell| cell.set(cache));
    cache
}

/// Calls `obj.<name>(*args)` through the normal Python method dispatch path.
fn call_named(obj: i64, name: &[u8], args: &[i64]) -> i64 {
    let argv = if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    };
    methods::call(obj, name.as_ptr(), name.len(), args.len(), argv)
}

/// Bool/int truthiness without invoking user `__bool__`/`__len__` hooks.
fn simple_truth(item: i64) -> Option<bool> {
    if item == TRUE {
        return Some(true);
    }
    if item == FALSE || item == NONE {
        return Some(false);
    }
    value::as_integer(item).map(|number| number != 0)
}

/// Debug loops keep the pure-Python I/O path, preserving debug logging and
/// slow-callback accounting. An unknown loop shape also falls back.
fn loop_debug_enabled(loop_value: i64) -> bool {
    if loop_value == NONE {
        return false;
    }
    value::instance_attr(loop_value, "_debug")
        .and_then(simple_truth)
        .unwrap_or(true)
}

/// Whether the loop's ready queue currently holds callbacks, using the direct
/// deque/list length when available instead of Python's `__len__` dispatch.
fn ready_has_items(ready: i64) -> bool {
    if let Some(length) = crate::modules::collections::deque_exact_len(ready) {
        return value::as_integer(length).is_some_and(|count| count != 0);
    }
    if let Some(items) = value::as_list(ready) {
        return !items.is_empty();
    }
    value::truthy(ready)
}

/// Length of a plain (non-subclass) bytes/bytearray value, optionally accepting
/// a one-byte-item `memoryview`. Returns `None` for anything the canonical
/// Python path should handle instead.
fn plain_bytes_like_len(data: i64, allow_memoryview: bool) -> Option<usize> {
    if value::as_instance(data).is_some() {
        return None;
    }
    if let Some(bytes) = value::as_bytes(data) {
        return Some(bytes.len());
    }
    if allow_memoryview {
        if let Some(view) = value::as_memoryview(data) {
            if !view.released && view.itemsize == 1 {
                return Some(view.len());
            }
        }
    }
    None
}

/// Exact non-subclass `bytes` payload. `value::as_bytes` also accepts
/// bytearrays and subclass payloads; returns `None` for those so callers keep
/// the generic path (and never hold a bytearray borrow across Python calls).
fn exact_bytes(data: i64) -> Option<&'static [u8]> {
    if value::as_instance(data).is_some() || value::as_bytearray(data).is_some() {
        return None;
    }
    value::as_bytes(data)
}

fn pending_matches(tag: u32) -> bool {
    exc::matches_handler(tag) != 0
}

fn pending_is_fatal() -> bool {
    pending_matches(KEYBOARD_INTERRUPT) || pending_matches(SYSTEM_EXIT)
}

fn pending_is_would_block() -> bool {
    pending_matches(BLOCKING_IO_ERROR) || pending_matches(INTERRUPTED_ERROR)
}

fn bound_method_parts(item: i64) -> Option<(i64, i64)> {
    let function = value::as_function(item)?;
    if let value::FunctionBody::BoundMethod {
        receiver, function, ..
    } = &function.body
    {
        Some((*receiver, *function))
    } else {
        None
    }
}

/// Calls `transport._fatal_error(error, message)` while keeping both values
/// rooted across the message allocation and the Python call.
fn call_transport_fatal_error(transport: i64, error: i64, message: &str) -> i64 {
    let slots = [transport, error, NONE];
    let roots = future::StackRootGuard::push(&slots);
    let message_value = value::str_alloc(message.to_string());
    roots.put(2, message_value);
    if exc::pending() {
        return NONE;
    }
    let args = [error, message_value];
    call_named(transport, b"_fatal_error", &args)
}

fn fail_data_received(transport: i64) -> bool {
    if !exc::pending() {
        return false;
    }
    if pending_is_fatal() {
        return true;
    }
    let error = exc::take_pending_value();
    let _ = call_transport_fatal_error(
        transport,
        error,
        "Fatal error: protocol.data_received() call failed.",
    );
    true
}

fn append_transport_buffer(buffer: i64, payload: i64) -> bool {
    if crate::modules::collections::deque_try_call(
        buffer,
        "append",
        1,
        &payload as *const i64,
    )
    .is_none()
    {
        let args = [payload];
        let _ = call_named(buffer, b"append", &args);
    }
    !exc::pending()
}

/// Registers the transport's write callback, buffers `payload` (the original
/// data on `BlockingIOError`, or the unsent memoryview slice after a partial
/// send), and notifies flow control, matching `_SelectorSocketTransport.write`.
fn finish_write_buffered(
    transport: i64,
    loop_value: i64,
    sock_fd: i64,
    write_ready: i64,
    buffer: i64,
    payload: i64,
) -> i64 {
    let fd_value = crate::ops::int_result(sock_fd);
    let args = [fd_value, write_ready];
    let _ = call_named(loop_value, b"_add_writer", &args);
    if exc::pending() {
        return TRUE;
    }
    if !append_transport_buffer(buffer, payload) {
        return TRUE;
    }
    let _ = call_named(transport, b"_maybe_pause_protocol", &[]);
    TRUE
}

enum FeedOutcome {
    Handled,
    Unhandled,
    Raised,
}

/// Natively performs `StreamReader.feed_data` for exact stock readers.
fn feed_stream_reader(reader: i64, data: i64, cache: &IoFastCache) -> FeedOutcome {
    let mut slots = [NONE; 10];
    slots[0] = reader;
    slots[1] = data;
    let roots = future::StackRootGuard::push(&slots);

    let Some(class) = value::instance_class_value(reader) else {
        return FeedOutcome::Unhandled;
    };
    if cache.stream_reader_class == NONE || class != cache.stream_reader_class {
        return FeedOutcome::Unhandled;
    }
    let Some(data_len) = plain_bytes_like_len(data, false) else {
        return FeedOutcome::Unhandled;
    };

    let mut out = [None; 9];
    value::instance_get_attrs(
        reader,
        &[
            "_eof",
            "_buffer",
            "_waiter",
            "_paused",
            "_transport",
            "_limit",
            "_loop",
            "feed_data",
            "_wakeup_waiter",
        ],
        &mut out,
    );
    let (Some(eof_value), Some(buffer), Some(waiter), Some(paused_value), Some(transport), Some(limit_value), Some(loop_value)) =
        (out[0], out[1], out[2], out[3], out[4], out[5], out[6])
    else {
        return FeedOutcome::Unhandled;
    };
    if loop_debug_enabled(loop_value) || out[7].is_some() || out[8].is_some() {
        return FeedOutcome::Unhandled;
    }
    roots.put(2, eof_value);
    roots.put(3, buffer);
    roots.put(4, waiter);
    roots.put(5, paused_value);
    roots.put(6, transport);
    roots.put(7, limit_value);

    let Some(eof) = simple_truth(eof_value) else {
        return FeedOutcome::Unhandled;
    };
    if eof {
        // Let Python raise the stock AssertionError.
        return FeedOutcome::Unhandled;
    }
    if data_len == 0 {
        return FeedOutcome::Handled;
    }
    if value::as_instance(buffer).is_some()
        || value::as_bytearray(buffer).is_none()
        || buffer == data
    {
        return FeedOutcome::Unhandled;
    }
    let Some(limit) = value::as_integer(limit_value) else {
        return FeedOutcome::Unhandled;
    };
    let Some(paused) = simple_truth(paused_value) else {
        return FeedOutcome::Unhandled;
    };
    let Some(data_bytes) = value::as_bytes(data) else {
        return FeedOutcome::Unhandled;
    };
    let Some(target) = value::bytearray_bytes_mut(buffer) else {
        return FeedOutcome::Unhandled;
    };
    target.extend_from_slice(data_bytes);

    if waiter != NONE {
        value::instance_setattr_str(reader, "_waiter", NONE);
        if future::is_exact_future(waiter) {
            if future::future_state(waiter) != future::FUTURE_CANCELLED {
                let _ = future::future_set_result_internal(waiter, NONE);
                if exc::pending() {
                    return FeedOutcome::Raised;
                }
            }
        } else {
            let cancelled = call_named(waiter, b"cancelled", &[]);
            if exc::pending() {
                return FeedOutcome::Raised;
            }
            let cancelled_flag = value::truthy_value(cancelled);
            if exc::pending() {
                return FeedOutcome::Raised;
            }
            if cancelled_flag != TRUE {
                let args = [NONE];
                let _ = call_named(waiter, b"set_result", &args);
                if exc::pending() {
                    return FeedOutcome::Raised;
                }
            }
        }
    }

    if transport != NONE && !paused {
        let buffered = value::as_bytearray(buffer).map_or(0, |bytes| bytes.len()) as i128;
        if buffered > 2i128 * i128::from(limit) {
            let _ = call_named(transport, b"pause_reading", &[]);
            if exc::pending() {
                let error = exc::take_pending_value();
                roots.put(8, error);
                let class = exc::exception_class(NOT_IMPLEMENTED_ERROR);
                roots.put(9, class);
                if exc::pending() {
                    exc::restore_pending_value(error);
                    return FeedOutcome::Raised;
                }
                let is_not_implemented = crate::builtins::isinstance(error, class);
                if exc::pending() {
                    return FeedOutcome::Raised;
                }
                if is_not_implemented == TRUE {
                    value::instance_setattr_str(reader, "_transport", NONE);
                } else {
                    exc::restore_pending_value(error);
                    return FeedOutcome::Raised;
                }
            } else {
                value::instance_setattr_str(reader, "_paused", TRUE);
            }
        }
    }
    FeedOutcome::Handled
}

fn stream_feed_data_function() -> i64 {
    if let Some(cached) = globals::registry_get(STREAM_FEED_DATA_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_stream_feed_data", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("reader"),
            positional_parameter("data"),
        ],
    );
    value::function_set_full_entry(function, stream_feed_data_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(STREAM_FEED_DATA_FN_KEY, function);
    function
}

extern "C" fn stream_feed_data_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let reader = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let cache = io_fast_load();
    match feed_stream_reader(reader, data, &cache) {
        FeedOutcome::Handled => TRUE,
        FeedOutcome::Unhandled => FALSE,
        FeedOutcome::Raised => TRUE,
    }
}

fn protocol_data_received_function() -> i64 {
    if let Some(cached) = globals::registry_get(PROTOCOL_DATA_RECEIVED_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_protocol_data_received", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("protocol"),
            positional_parameter("data"),
        ],
    );
    value::function_set_full_entry(
        function,
        protocol_data_received_entry as *const () as usize,
    );
    heap::add_thread_root(function);
    globals::registry_set(PROTOCOL_DATA_RECEIVED_FN_KEY, function);
    function
}

extern "C" fn protocol_data_received_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let protocol = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let cache = io_fast_load();
    let mut slots = [NONE; 8];
    slots[0] = protocol;
    slots[1] = data;
    let roots = future::StackRootGuard::push(&slots);

    let Some(class) = value::instance_class_value(protocol) else {
        return FALSE;
    };
    if cache.stream_protocol_class == NONE || class != cache.stream_protocol_class {
        return FALSE;
    }
    let mut out = [None; 2];
    value::instance_get_attrs(
        protocol,
        &["_stream_reader_wr", "data_received"],
        &mut out,
    );
    let Some(wr) = out[0] else {
        return FALSE;
    };
    // `_loop` is an inherited `_FlowControlMixin.__slots__` attribute stored
    // under a hidden key because the concrete protocol class has a `__dict__`.
    let Some(loop_value) = value::instance_attr(protocol, "_loop") else {
        return FALSE;
    };
    if out[1].is_some() || loop_debug_enabled(loop_value) {
        return FALSE;
    }
    if wr == NONE {
        return TRUE;
    }
    roots.put(2, wr);
    let Some(raw_target) = heap::weakref_target_raw(wr) else {
        return FALSE;
    };
    if raw_target == NONE {
        return TRUE;
    }
    let reader = heap::weakref_target(wr);
    if reader == NONE {
        return TRUE;
    }
    roots.put(3, reader);
    let Some(reader_class) = value::instance_class_value(reader) else {
        return FALSE;
    };
    if cache.stream_reader_class == NONE || reader_class != cache.stream_reader_class {
        return FALSE;
    }
    match feed_stream_reader(reader, data, &cache) {
        FeedOutcome::Handled => TRUE,
        FeedOutcome::Unhandled => FALSE,
        FeedOutcome::Raised => TRUE,
    }
}

fn transport_read_ready_function() -> i64 {
    if let Some(cached) = globals::registry_get(TRANSPORT_READ_READY_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_transport_read_ready", 1);
    value::function_set_signature(function, vec![positional_parameter("transport")]);
    value::function_set_full_entry(
        function,
        transport_read_ready_entry as *const () as usize,
    );
    heap::add_thread_root(function);
    globals::registry_set(TRANSPORT_READ_READY_FN_KEY, function);
    function
}

extern "C" fn transport_read_ready_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has one positional slot.
    let transport = unsafe { *argv };
    let cache = io_fast_load();
    let mut slots = [NONE; 10];
    slots[0] = transport;
    let roots = future::StackRootGuard::push(&slots);

    let Some(class) = value::instance_class_value(transport) else {
        return FALSE;
    };
    if cache.socket_transport_class == NONE
        || class != cache.socket_transport_class
        || cache.read_ready_data_fn == NONE
    {
        return FALSE;
    }
    let mut out = [None; 5];
    value::instance_get_attrs(
        transport,
        &[
            "_protocol",
            "_sock",
            "_read_ready_cb",
            "_conn_lost",
            "max_size",
        ],
        &mut out,
    );
    let Some(loop_value) = value::instance_attr(transport, "_loop") else {
        return FALSE;
    };
    let (Some(protocol), Some(sock), Some(read_cb), Some(conn_lost_value)) =
        (out[0], out[1], out[2], out[3])
    else {
        return FALSE;
    };
    roots.put(1, protocol);
    roots.put(2, sock);
    roots.put(3, read_cb);
    roots.put(4, conn_lost_value);
    let Some((receiver, function)) = bound_method_parts(read_cb) else {
        return FALSE;
    };
    if receiver != transport
        || function != cache.read_ready_data_fn
        || loop_debug_enabled(loop_value)
    {
        return FALSE;
    }
    let Some(conn_lost) = simple_truth(conn_lost_value) else {
        return FALSE;
    };
    if conn_lost {
        return TRUE;
    }
    let Some(protocol_class) = value::instance_class_value(protocol) else {
        return FALSE;
    };
    if cache.stream_protocol_class == NONE || protocol_class != cache.stream_protocol_class {
        return FALSE;
    }
    if value::as_socket(sock).is_none() {
        return FALSE;
    }
    let mut protocol_out = [None; 2];
    value::instance_get_attrs(
        protocol,
        &["_stream_reader_wr", "data_received"],
        &mut protocol_out,
    );
    let Some(wr) = protocol_out[0] else {
        return FALSE;
    };
    if protocol_out[1].is_some() || wr == NONE {
        return FALSE;
    }
    roots.put(5, wr);
    let Some(raw_target) = heap::weakref_target_raw(wr) else {
        return FALSE;
    };
    if raw_target == NONE {
        return FALSE;
    }
    let reader = heap::weakref_target(wr);
    if reader == NONE {
        return FALSE;
    }
    roots.put(6, reader);
    let Some(reader_class) = value::instance_class_value(reader) else {
        return FALSE;
    };
    if cache.stream_reader_class == NONE || reader_class != cache.stream_reader_class {
        return FALSE;
    }
    let max_size = match out[4] {
        Some(item) => match value::as_integer(item) {
            Some(size) if size > 0 => size,
            _ => return FALSE,
        },
        None => cache.max_size,
    };
    if max_size <= 0 {
        return FALSE;
    }
    let Ok(recv_size) = usize::try_from(max_size) else {
        return FALSE;
    };

    const MAX_READS_PER_TURN: usize = 32;
    for _ in 0..MAX_READS_PER_TURN {
        let data = match crate::modules::socket::transport_recv(sock, recv_size) {
            crate::modules::socket::TransportRecv::WouldBlock => return TRUE,
            crate::modules::socket::TransportRecv::Error => {
                if !exc::pending() {
                    return TRUE;
                }
                NONE
            }
            crate::modules::socket::TransportRecv::Fallback => {
                let size_value = crate::ops::int_result(max_size);
                roots.put(8, size_value);
                let args = [size_value];
                crate::modules::socket::method(sock, "recv", &args)
            }
            crate::modules::socket::TransportRecv::Ready(buffer) => {
                if buffer.is_empty() {
                    let _ = call_named(transport, b"_read_ready__on_eof", &[]);
                    return TRUE;
                }
                value::bytes_new(buffer)
            }
        };
        roots.put(8, data);
        if exc::pending() {
            if pending_is_would_block() {
                exc::clear();
                return TRUE;
            }
            if pending_is_fatal() {
                return TRUE;
            }
            let error = exc::take_pending_value();
            roots.put(9, error);
            let _ = call_transport_fatal_error(
                transport,
                error,
                "Fatal read error on socket transport",
            );
            return TRUE;
        }
        let Some(data_len) = plain_bytes_like_len(data, false) else {
            let args = [data];
            let _ = call_named(protocol, b"data_received", &args);
            if fail_data_received(transport) {
                return TRUE;
            }
            continue;
        };
        if data_len == 0 {
            let _ = call_named(transport, b"_read_ready__on_eof", &[]);
            return TRUE;
        }
        match feed_stream_reader(reader, data, &cache) {
            FeedOutcome::Handled => {}
            FeedOutcome::Unhandled => {
                let args = [data];
                let _ = call_named(protocol, b"data_received", &args);
                if fail_data_received(transport) {
                    return TRUE;
                }
            }
            FeedOutcome::Raised => {
                if fail_data_received(transport) {
                    return TRUE;
                }
            }
        }
        if value::instance_attr(transport, "_paused")
            .and_then(simple_truth)
            == Some(true)
        {
            break;
        }
    }
    TRUE
}

fn transport_write_function() -> i64 {
    if let Some(cached) = globals::registry_get(TRANSPORT_WRITE_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_transport_write", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("transport"),
            positional_parameter("data"),
        ],
    );
    value::function_set_full_entry(function, transport_write_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(TRANSPORT_WRITE_FN_KEY, function);
    function
}

extern "C" fn transport_write_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let transport = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let cache = io_fast_load();
    let mut slots = [NONE; 10];
    slots[0] = transport;
    slots[1] = data;
    let roots = future::StackRootGuard::push(&slots);

    let Some(class) = value::instance_class_value(transport) else {
        return FALSE;
    };
    if cache.socket_transport_class == NONE || class != cache.socket_transport_class {
        return FALSE;
    }
    let mut out = [None; 7];
    value::instance_get_attrs(
        transport,
        &[
            "_eof",
            "_empty_waiter",
            "_conn_lost",
            "_buffer",
            "_sock",
            "_sock_fd",
            "_write_ready",
        ],
        &mut out,
    );
    let Some(loop_value) = value::instance_attr(transport, "_loop") else {
        return FALSE;
    };
    let (Some(eof_value), Some(empty_waiter), Some(conn_lost_value), Some(buffer), Some(sock), Some(sock_fd_value), Some(write_ready)) =
        (out[0], out[1], out[2], out[3], out[4], out[5], out[6])
    else {
        return FALSE;
    };
    roots.put(2, buffer);
    roots.put(3, sock);
    roots.put(4, loop_value);
    roots.put(5, write_ready);

    let Some(data_len) = plain_bytes_like_len(data, true) else {
        return FALSE;
    };
    let Some(eof) = simple_truth(eof_value) else {
        return FALSE;
    };
    if eof || empty_waiter != NONE {
        return FALSE;
    }
    let Some(conn_lost) = simple_truth(conn_lost_value) else {
        return FALSE;
    };
    if conn_lost || loop_debug_enabled(loop_value) {
        return FALSE;
    }
    if data_len == 0 {
        return TRUE;
    }
    if !crate::modules::collections::deque_instance(buffer)
        || !crate::modules::collections::deque_plain_method(buffer, "append")
    {
        return FALSE;
    }
    let Some(buffer_len_value) = crate::modules::collections::deque_exact_len(buffer) else {
        return FALSE;
    };
    let Some(buffer_len) = value::as_integer(buffer_len_value) else {
        return FALSE;
    };
    if value::as_socket(sock).is_none() {
        return FALSE;
    }
    let Some(sock_fd) = value::as_integer(sock_fd_value) else {
        return FALSE;
    };
    if loop_value == NONE
        || write_ready == NONE
        || value::as_function(write_ready).is_none()
    {
        return FALSE;
    }

    if buffer_len > 0 {
        if !append_transport_buffer(buffer, data) {
            return TRUE;
        }
        let _ = call_named(transport, b"_maybe_pause_protocol", &[]);
        return TRUE;
    }

    let fast_written = if let Some(bytes) = exact_bytes(data) {
        match crate::modules::socket::transport_send(sock, bytes) {
            crate::modules::socket::TransportSend::Ready(written) => Some(written as i64),
            crate::modules::socket::TransportSend::WouldBlock => {
                return finish_write_buffered(
                    transport,
                    loop_value,
                    sock_fd,
                    write_ready,
                    buffer,
                    data,
                );
            }
            crate::modules::socket::TransportSend::Error => {
                if exc::pending() {
                    if pending_is_would_block() {
                        exc::clear();
                        return finish_write_buffered(
                            transport,
                            loop_value,
                            sock_fd,
                            write_ready,
                            buffer,
                            data,
                        );
                    }
                    if pending_is_fatal() {
                        return TRUE;
                    }
                    let error = exc::take_pending_value();
                    roots.put(6, error);
                    let _ = call_transport_fatal_error(
                        transport,
                        error,
                        "Fatal write error on socket transport",
                    );
                }
                return TRUE;
            }
            crate::modules::socket::TransportSend::Fallback => None,
        }
    } else {
        None
    };
    let written = match fast_written {
        Some(written) => written,
        None => {
            let args = [data];
            let result = crate::modules::socket::method(sock, "send", &args);
            if exc::pending() {
                if pending_is_would_block() {
                    exc::clear();
                    return finish_write_buffered(
                        transport,
                        loop_value,
                        sock_fd,
                        write_ready,
                        buffer,
                        data,
                    );
                }
                if pending_is_fatal() {
                    return TRUE;
                }
                let error = exc::take_pending_value();
                roots.put(6, error);
                let _ = call_transport_fatal_error(
                    transport,
                    error,
                    "Fatal write error on socket transport",
                );
                return TRUE;
            }
            value::as_integer(result).unwrap_or(0)
        }
    };
    if written < 0 || written as i128 >= data_len as i128 {
        return TRUE;
    }
    let mv_args = [data];
    let view = crate::builtins::memoryview_build(1, mv_args.as_ptr());
    if exc::pending() {
        return TRUE;
    }
    roots.put(6, view);
    let start = crate::ops::int_result(written);
    roots.put(7, start);
    let remainder = crate::container::slice(view, start, NONE, NONE);
    if exc::pending() {
        return TRUE;
    }
    roots.put(8, remainder);
    let remainder_len = value::as_memoryview(remainder).map_or(0, |view| view.len());
    if remainder_len == 0 {
        return TRUE;
    }
    finish_write_buffered(
        transport,
        loop_value,
        sock_fd,
        write_ready,
        buffer,
        remainder,
    )
}

#[derive(Clone, Copy)]
enum NativeEpollOutcome {
    Handled,
    Pending,
    Fallback,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
struct NativeRootGuard {
    mark: usize,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl NativeRootGuard {
    fn new(values: &[i64]) -> Self {
        Self {
            mark: heap::root_values(values),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Drop for NativeRootGuard {
    fn drop(&mut self) {
        heap::release_roots(self.mark);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
struct NativeEpollEntry {
    fd: i32,
    fileobj: i64,
    events: i64,
    reader: i64,
    writer: i64,
}

/// Converts the loop timeout to epoll milliseconds like `EpollSelector.select`:
/// `None` blocks, nonpositive values poll, and positive seconds round up.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn epoll_timeout_millis(timeout: i64) -> Option<i32> {
    if timeout == NONE {
        return Some(-1);
    }
    if let Some(seconds) = value::as_integer(timeout) {
        if seconds <= 0 {
            return Some(0);
        }
        let millis = seconds.checked_mul(1000)?;
        return i32::try_from(millis).ok();
    }
    let seconds = value::as_float(timeout)?;
    if seconds.is_nan() {
        return None;
    }
    if seconds <= 0.0 {
        return Some(0);
    }
    if !seconds.is_finite() {
        return None;
    }
    let millis = (seconds * 1000.0).ceil();
    if !millis.is_finite() || millis > f64::from(i32::MAX) {
        return None;
    }
    let millis = millis as i32;
    Some(millis.max(1))
}

/// Runs one ready-batch append/removal step matching
/// `BaseSelectorEventLoop._process_events`; returns true when an exception is
/// pending.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn native_epoll_handle(
    loop_obj: i64,
    ready: i64,
    handle: i64,
    fileobj: i64,
    remove_name: &[u8],
    direct_append: bool,
) -> bool {
    let Some(cancelled_value) = value::instance_attr(handle, "_cancelled") else {
        let message = format!(
            "'{}' object has no attribute '_cancelled'",
            value::type_name(handle)
        );
        let _ = exc::raise_with_message(ATTRIBUTE_ERROR, &message);
        return true;
    };
    let cancelled = value::truthy(cancelled_value);
    if exc::pending() {
        return true;
    }
    if cancelled {
        let args = [fileobj];
        let _ = call_named(loop_obj, remove_name, &args);
        return exc::pending();
    }
    if !direct_append
        || crate::modules::collections::deque_try_call(
            ready,
            "append",
            1,
            &handle as *const i64,
        )
        .is_none()
    {
        let args = [handle];
        let _ = call_named(loop_obj, b"_add_callback", &args);
    }
    exc::pending()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn run_native_epoll(
    loop_obj: i64,
    selector: i64,
    timeout: i64,
    ready: i64,
    handle_class: i64,
    timer_class: i64,
) -> NativeEpollOutcome {
    let mut selector_out = [None; 2];
    value::instance_get_attrs(selector, &["_selector", "_fd_to_key"], &mut selector_out);
    if exc::pending() {
        return NativeEpollOutcome::Pending;
    }
    let (Some(epoll_obj), Some(fd_to_key)) = (selector_out[0], selector_out[1]) else {
        return NativeEpollOutcome::Fallback;
    };
    let epoll_class = crate::modules::select::constant("epoll");
    if exc::pending() {
        return NativeEpollOutcome::Pending;
    }
    if epoll_class == NONE
        || value::as_instance(epoll_obj).is_none()
        || value::instance_class_value(epoll_obj) != Some(epoll_class)
    {
        return NativeEpollOutcome::Fallback;
    }
    let mut epoll_out = [None; 2];
    value::instance_get_attrs(epoll_obj, &["closed", "_fd"], &mut epoll_out);
    if exc::pending() {
        return NativeEpollOutcome::Pending;
    }
    let (Some(closed_value), Some(fd_value)) = (epoll_out[0], epoll_out[1]) else {
        return NativeEpollOutcome::Fallback;
    };
    let Some(closed) = simple_truth(closed_value) else {
        return NativeEpollOutcome::Fallback;
    };
    if closed {
        return NativeEpollOutcome::Fallback;
    }
    let Some(fd_i64) = value::as_integer(fd_value) else {
        return NativeEpollOutcome::Fallback;
    };
    let Ok(epfd) = i32::try_from(fd_i64) else {
        return NativeEpollOutcome::Fallback;
    };
    if value::as_instance(fd_to_key).is_some() {
        return NativeEpollOutcome::Fallback;
    }
    let Some(pairs) = value::as_dict(fd_to_key) else {
        return NativeEpollOutcome::Fallback;
    };
    if pairs.len() > i32::MAX as usize {
        return NativeEpollOutcome::Fallback;
    }
    let mut entries: Vec<NativeEpollEntry> = Vec::with_capacity(pairs.len());
    let mut roots_vec: Vec<i64> = Vec::with_capacity(pairs.len().saturating_mul(3));
    for &(key_obj, key_value) in pairs {
        let Some(key_fd_i64) = value::as_integer(key_obj) else {
            return NativeEpollOutcome::Fallback;
        };
        let Ok(fd) = i32::try_from(key_fd_i64) else {
            return NativeEpollOutcome::Fallback;
        };
        if !crate::modules::collections::is_namedtuple_instance(key_value) {
            return NativeEpollOutcome::Fallback;
        }
        let Some(payload) = value::container_payload(key_value) else {
            return NativeEpollOutcome::Fallback;
        };
        let Some(fields) = value::as_tuple(payload) else {
            return NativeEpollOutcome::Fallback;
        };
        if fields.len() != 4 {
            return NativeEpollOutcome::Fallback;
        }
        let fileobj = fields[0];
        let Some(key_fd_field_i64) = value::as_integer(fields[1]) else {
            return NativeEpollOutcome::Fallback;
        };
        if key_fd_field_i64 != key_fd_i64 {
            return NativeEpollOutcome::Fallback;
        }
        let Some(events) = value::as_integer(fields[2]) else {
            return NativeEpollOutcome::Fallback;
        };
        let data = fields[3];
        if value::as_instance(data).is_some() {
            return NativeEpollOutcome::Fallback;
        }
        let Some(data_fields) = value::as_tuple(data) else {
            return NativeEpollOutcome::Fallback;
        };
        if data_fields.len() != 2 {
            return NativeEpollOutcome::Fallback;
        }
        let reader = data_fields[0];
        let writer = data_fields[1];
        for handle in [reader, writer] {
            if handle == NONE {
                continue;
            }
            let Some(cancelled) = value::instance_attr(handle, "_cancelled") else {
                return NativeEpollOutcome::Fallback;
            };
            if simple_truth(cancelled).is_none() {
                return NativeEpollOutcome::Fallback;
            }
        }
        entries.push(NativeEpollEntry {
            fd,
            fileobj,
            events,
            reader,
            writer,
        });
        roots_vec.push(fileobj);
        roots_vec.push(reader);
        roots_vec.push(writer);
    }
    let Some(timeout_ms) = epoll_timeout_millis(timeout) else {
        return NativeEpollOutcome::Fallback;
    };
    let direct_append = value::instance_attr(loop_obj, "_add_callback").is_none();
    let _root_guard = NativeRootGuard::new(&roots_vec);
    let maxevents = entries.len().max(1);
    let mut stack_events =
        [const { std::mem::MaybeUninit::<libc::epoll_event>::uninit() }; 64];
    let mut heap_events: Vec<std::mem::MaybeUninit<libc::epoll_event>> = Vec::new();
    let events_ptr: *mut libc::epoll_event = if maxevents <= 64 {
        stack_events.as_mut_ptr().cast()
    } else {
        heap_events.reserve_exact(maxevents);
        heap_events.as_mut_ptr().cast()
    };
    let zero_timeout = timeout_ms == 0;
    let deadline = if timeout_ms > 0 {
        Instant::now().checked_add(Duration::from_millis(timeout_ms as u64))
    } else {
        None
    };
    let count = loop {
        let wait = if timeout_ms < 0 {
            -1
        } else if zero_timeout {
            0
        } else {
            match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break 0;
                    }
                    remaining
                        .as_nanos()
                        .saturating_add(999_999)
                        .checked_div(1_000_000)
                        .unwrap_or(0)
                        .min(i32::MAX as u128) as i32
                }
                None => timeout_ms,
            }
        };
        let blocking = wait != 0;
        if blocking {
            heap::blocking_enter();
        }
        // SAFETY: `events_ptr` points to `maxevents` writable epoll_event slots
        // and `epfd` is a live epoll descriptor validated above.
        let result = unsafe {
            libc::epoll_wait(epfd, events_ptr, maxevents as libc::c_int, wait)
        };
        if blocking {
            heap::blocking_leave();
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                crate::modules::signal_mod::dispatch_pending();
                if exc::pending() {
                    return NativeEpollOutcome::Pending;
                }
                if zero_timeout {
                    break 0;
                }
                continue;
            }
            return NativeEpollOutcome::Fallback;
        }
        break result;
    };
    // SAFETY: the kernel wrote `count` initialised `epoll_event` entries.
    let events = unsafe { std::slice::from_raw_parts(events_ptr, count as usize) };
    for event in events {
        let Ok(fd) = i32::try_from(event.u64) else {
            continue;
        };
        let Some(entry) = entries.iter().find(|entry| entry.fd == fd) else {
            continue;
        };
        let epoll_events = event.events;
        let event_write = epoll_events & !(libc::EPOLLIN as u32) != 0;
        let event_read = epoll_events & !(libc::EPOLLOUT as u32) != 0;
        let mask = ((if event_read { 1i64 } else { 0 })
            | (if event_write { 2i64 } else { 0 }))
            & entry.events;
        if mask == 0 {
            continue;
        }
        if (mask & 1) != 0
            && entry.reader != NONE
            && native_epoll_handle(
                loop_obj,
                ready,
                entry.reader,
                entry.fileobj,
                b"_remove_reader",
                direct_append,
            )
        {
            return NativeEpollOutcome::Pending;
        }
        if (mask & 2) != 0
            && entry.writer != NONE
            && native_epoll_handle(
                loop_obj,
                ready,
                entry.writer,
                entry.fileobj,
                b"_remove_writer",
                direct_append,
            )
        {
            return NativeEpollOutcome::Pending;
        }
    }
    let _ = run_ready_batch(ready, handle_class, timer_class);
    NativeEpollOutcome::Handled
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn run_native_epoll(
    _loop_obj: i64,
    _selector: i64,
    _timeout: i64,
    _ready: i64,
    _handle_class: i64,
    _timer_class: i64,
) -> NativeEpollOutcome {
    NativeEpollOutcome::Fallback
}

fn run_once_io_function() -> i64 {
    if let Some(cached) = globals::registry_get(RUN_ONCE_IO_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_run_once_io", 3);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("loop"),
            positional_parameter("handle_class"),
            positional_parameter("timer_handle_class"),
        ],
    );
    value::function_set_full_entry(function, run_once_io_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(RUN_ONCE_IO_FN_KEY, function);
    function
}

extern "C" fn run_once_io_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has three positional slots.
    let loop_obj = unsafe { *argv };
    let handle_class = unsafe { *argv.add(1) };
    let timer_class = unsafe { *argv.add(2) };
    let mut slots = [NONE; 10];
    slots[0] = loop_obj;
    slots[1] = handle_class;
    slots[2] = timer_class;
    let roots = future::StackRootGuard::push(&slots);
    let mut out = [None; 3];
    value::instance_get_attrs(loop_obj, &["_ready", "_stopping", "_selector"], &mut out);
    if exc::pending() {
        return NONE;
    }
    let (Some(ready), Some(stopping), Some(selector)) = (out[0], out[1], out[2]) else {
        return NONE;
    };
    roots.put(3, ready);
    roots.put(4, stopping);
    roots.put(5, selector);
    let stopping_truthy =
        simple_truth(stopping).unwrap_or_else(|| value::truthy(stopping));
    let timeout = if ready_has_items(ready) || stopping_truthy {
        crate::ops::int_result(0)
    } else {
        NONE
    };
    if exc::pending() {
        return NONE;
    }
    roots.put(6, timeout);
    let native_epoll = value::instance_attr(loop_obj, "_hydro_native_epoll")
        .and_then(simple_truth)
        .unwrap_or(false);
    if native_epoll && !loop_debug_enabled(loop_obj) {
        match run_native_epoll(
            loop_obj,
            selector,
            timeout,
            ready,
            handle_class,
            timer_class,
        ) {
            NativeEpollOutcome::Fallback => {}
            NativeEpollOutcome::Handled | NativeEpollOutcome::Pending => return NONE,
        }
    }
    let select_args = [timeout];
    let event_list = call_named(selector, b"select", &select_args);
    if exc::pending() {
        return NONE;
    }
    roots.put(7, event_list);
    let process_args = [event_list];
    let _ = call_named(loop_obj, b"_process_events", &process_args);
    if exc::pending() {
        return NONE;
    }
    let _ = run_ready_batch(ready, handle_class, timer_class);
    NONE
}

fn run_forever_io_function() -> i64 {
    if let Some(cached) = globals::registry_get(RUN_FOREVER_IO_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_run_forever_io", 3);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("loop"),
            positional_parameter("handle_class"),
            positional_parameter("timer_handle_class"),
        ],
    );
    value::function_set_full_entry(function, run_forever_io_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(RUN_FOREVER_IO_FN_KEY, function);
    function
}

extern "C" fn run_forever_io_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has three positional slots.
    let loop_obj = unsafe { *argv };
    let handle_class = unsafe { *argv.add(1) };
    let timer_class = unsafe { *argv.add(2) };
    let mut slots = [NONE; 12];
    slots[0] = loop_obj;
    slots[1] = handle_class;
    slots[2] = timer_class;
    let roots = future::StackRootGuard::push(&slots);
    loop {
        let mut out = [None; 8];
        value::instance_get_attrs(
            loop_obj,
            &[
                "_ready",
                "_scheduled",
                "_stopping",
                "_selector",
                "_hydro_native_epoll",
                "_hydro_fast_poll",
                "_hydro_process_events_overridden",
                "_debug",
            ],
            &mut out,
        );
        if exc::pending() {
            return NONE;
        }
        for (index, attr) in out.iter().enumerate() {
            roots.put(3 + index, attr.unwrap_or(NONE));
        }
        let (Some(ready), Some(scheduled), Some(stopping), Some(selector)) =
            (out[0], out[1], out[2], out[3])
        else {
            break;
        };
        let debug = out[7]
            .map(|value| simple_truth(value).unwrap_or(true))
            .unwrap_or(true);
        if debug {
            break;
        }
        let scheduled_empty = if let Some(length) =
            crate::modules::collections::deque_exact_len(scheduled)
        {
            value::as_integer(length).is_some_and(|count| count == 0)
        } else {
            value::as_list(scheduled).is_some_and(|items| items.is_empty())
        };
        if !scheduled_empty {
            break;
        }
        let native_epoll = out[4].and_then(simple_truth).unwrap_or(false);
        let fast_poll = out[5]
            .map(|value| simple_truth(value).unwrap_or(true))
            .unwrap_or(false);
        let process_events_overridden = out[6]
            .map(|value| simple_truth(value).unwrap_or(true))
            .unwrap_or(false);
        if !native_epoll || fast_poll || process_events_overridden || selector == NONE {
            break;
        }
        let stopping_truthy =
            simple_truth(stopping).unwrap_or_else(|| value::truthy(stopping));
        if exc::pending() {
            return NONE;
        }
        let timeout = if ready_has_items(ready) || stopping_truthy {
            crate::ops::int_result(0)
        } else {
            NONE
        };
        if exc::pending() {
            return NONE;
        }
        roots.put(11, timeout);
        match run_native_epoll(
            loop_obj,
            selector,
            timeout,
            ready,
            handle_class,
            timer_class,
        ) {
            NativeEpollOutcome::Fallback => break,
            NativeEpollOutcome::Pending => return NONE,
            NativeEpollOutcome::Handled => {}
        }
        if exc::pending() {
            return NONE;
        }
        let Some(stopping_now) = value::instance_attr(loop_obj, "_stopping") else {
            return NONE;
        };
        roots.put(11, stopping_now);
        let stopped = simple_truth(stopping_now)
            .unwrap_or_else(|| value::truthy(stopping_now));
        if exc::pending() {
            return NONE;
        }
        if stopped {
            return NONE;
        }
    }
    NONE
}

fn deque_popleft_function() -> i64 {
    if let Some(cached) = globals::registry_get(DEQUE_POPLEFT_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_deque_popleft", 1);
    value::function_set_signature(function, vec![positional_parameter("deque")]);
    value::function_set_full_entry(function, deque_popleft_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(DEQUE_POPLEFT_FN_KEY, function);
    function
}

extern "C" fn deque_popleft_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has one positional slot.
    let ready = unsafe { *argv };
    if let Some(item) = crate::modules::collections::deque_try_call(
        ready,
        "popleft",
        0,
        std::ptr::null(),
    ) {
        return item;
    }
    methods::call(ready, b"popleft".as_ptr(), 7, 0, std::ptr::null())
}

/// Natively awaits a `_HydroSleepAwaitable` without entering its Python
/// `__await__`/`send` protocol.
pub(crate) fn await_hydro_sleep(obj: i64) -> i64 {
    if is_zero_sleep_awaitable(obj) {
        let _ = fiber::await_yield(NONE);
        return NONE;
    }
    let start = crate::heap::root_values(&[obj]);
    let outcome = await_hydro_sleep_inner(obj);
    crate::heap::release_roots(start);
    outcome
}

/// Drives `tasks` to completion (or until one fails) outside a fiber.
///
/// Used by `asyncio.gather` outside a fiber and by `hydro_await` when a
/// coroutine propagates a join request.
pub(crate) fn drive_join_tasks(tasks: &[i64]) {
    let mut driver = Driver::new();
    // The local driver has no persistent slot; keep its task-root list (and
    // therefore every scheduled task) alive across the resumes below.
    let driver_token = crate::heap::root_values(&[driver.roots]);
    let mut queued = false;
    for &task in tasks {
        if fiber::is_fiber(task) && !fiber::is_done(task) {
            driver.push_ready(task);
            queued = true;
        }
    }
    if !queued {
        crate::heap::release_roots(driver_token);
        return;
    }
    driver.run_local(&|| {
        tasks
            .iter()
            .all(|&task| !fiber::is_fiber(task) || fiber::is_done(task))
            || tasks.iter().any(|&task| fiber::has_error(task))
    });
    crate::heap::release_roots(driver_token);
}

/// Materialises an iterable into a fresh list. The list itself keeps the
/// gathered coroutine objects reachable while they wait in Rust-side queues.
fn materialize(iterable: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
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
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
        }
        crate::heap::write_barrier_edge(result, item);
    }
    result
}

/// `asyncio.gather(*awaitables)`: runs every coroutine concurrently.
///
/// The CPython spelling takes the awaitables as separate arguments; the
/// historical Hydro spelling with one list/tuple argument is still accepted.
fn gather(args: &[i64]) -> i64 {
    let items = if args.len() == 1 && !fiber::is_fiber(args[0]) {
        materialize(args[0])
    } else {
        value::list_new(args.to_vec())
    };
    if exc::pending() {
        return NONE;
    }
    let tasks: Vec<i64> = value::as_list(items)
        .map(|values| {
            values
                .iter()
                .copied()
                .filter(|&item| fiber::is_fiber(item) && !fiber::is_done(item))
                .collect()
        })
        .unwrap_or_default();
    if !tasks.is_empty() {
        let token = crate::heap::root_values(&tasks);
        if fiber::current_value().is_some() {
            // The driver starts the tasks and resumes this fiber once they
            // are done (or one failed).
            fiber::suspend_current(Some(WaitRequest::Join(tasks)));
        } else {
            drive_join_tasks(&tasks);
        }
        crate::heap::release_roots(token);
        if exc::pending() {
            return NONE;
        }
    }
    let results = collect_results(items);
    if exc::pending() {
        return NONE;
    }
    // CPython's `gather` returns an awaitable `_GatheringFuture`, not the list
    // itself. The tasks have already run to completion here (the join above
    // suspended and resumed this fiber), so the future is already resolved and
    // `await` yields the collected list.
    resolved_awaitable_new(results)
}

/// Attribute on a resolved awaitable holding the value `await` yields.
const RESOLVED_AWAITABLE_RESULT: &str = "_result";
const RESOLVED_AWAITABLE_CLASS_KEY: &str = "asyncio.ResolvedAwaitable.class";

/// A one-shot awaitable wrapping an already-computed result.
///
/// `asyncio.gather` returns one of these (CPython's `_GatheringFuture`) and the
/// native `TaskGroup.__aenter__`/`__aexit__` return one too, because `async
/// with` awaits both. `__await__`/`__iter__` return the receiver and
/// `__next__` completes with the result through `StopIteration`.
fn resolved_awaitable_class() -> i64 {
    if let Some(cached) = globals::registry_get(RESOLVED_AWAITABLE_CLASS_KEY) {
        return cached;
    }
    let methods = vec![
        native_method(
            "__await__",
            "_resolved_await",
            resolved_await_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__iter__",
            "_resolved_iter",
            resolved_iter_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__next__",
            "_resolved_next",
            resolved_next_entry,
            vec![self_parameter()],
        ),
    ];
    let class = value::class_new_full("_ResolvedAwaitable".to_string(), NONE, methods, Vec::new());
    let token = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(RESOLVED_AWAITABLE_CLASS_KEY, class);
    crate::heap::release_roots(token);
    class
}

fn resolved_awaitable_new(result: i64) -> i64 {
    let class = resolved_awaitable_class();
    let token = crate::heap::root_values(&[class, result]);
    let instance = value::instance_new(class);
    let instance_token = crate::heap::root_values(std::slice::from_ref(&instance));
    value::instance_setattr_str(instance, RESOLVED_AWAITABLE_RESULT, result);
    crate::heap::release_roots(instance_token);
    crate::heap::release_roots(token);
    instance
}

extern "C" fn resolved_await_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    unsafe { *argv }
}

extern "C" fn resolved_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    unsafe { *argv }
}

extern "C" fn resolved_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    let result = value::instance_attr(instance, RESOLVED_AWAITABLE_RESULT).unwrap_or(NONE);
    let completion =
        crate::exc::exception_value_from_call(crate::exc::STOP_ITERATION, &[result], &[]);
    crate::exc::raise_value(completion)
}

/// Collects gathered results in input order, propagating the first failure in
/// completion order.
fn collect_results(items: i64) -> i64 {
    let Some(values) = value::as_list(items) else {
        return NONE;
    };
    let count = values.len();
    let mut first_error: Option<i64> = None;
    for &item in values {
        if fiber::is_fiber(item) && fiber::has_error(item) {
            first_error = match first_error {
                Some(previous)
                    if fiber::finish_sequence(previous) <= fiber::finish_sequence(item) =>
                {
                    Some(previous)
                }
                _ => Some(item),
            };
        }
    }
    if let Some(task) = first_error {
        return fiber::raise_error(task);
    }
    // Build the result list incrementally. Reading `items` on every step
    // keeps the source list (and therefore every result value) reachable
    // across the allocations below.
    let result = value::list_new(Vec::new());
    let mut index = 0;
    while index < count {
        let Some(values) = value::as_list(items) else {
            return NONE;
        };
        let item = values[index];
        let result_value = if fiber::is_fiber(item) {
            if !fiber::is_done(item) {
                return exc::raise_with_message(RUNTIME_ERROR, "gather() task did not complete");
            }
            fiber::result_value(item)
        } else {
            item
        };
        if let Some(mut out) = value::list_items_mut(result) {
            out.push(result_value);
        }
        crate::heap::write_barrier_edge(result, result_value);
        index += 1;
    }
    result
}

// -------------------------------------------------------------------------
// wait_for, Timeout, Runner and asyncio.staggered
// -------------------------------------------------------------------------

// Monotonic origin for the integer deadlines stored on native timeout
// objects (instance attributes can only hold tagged values).
thread_local! {
    static MONOTONIC_EPOCH: Instant = Instant::now();
}

fn monotonic_nanos() -> i64 {
    MONOTONIC_EPOCH.with(|epoch| epoch.elapsed().as_nanos() as i64)
}

/// Converts a timeout in seconds to a monotonic deadline. A negative value
/// yields an already-expired deadline, like CPython.
fn deadline_from_seconds(seconds: f64) -> Option<i64> {
    if seconds.is_nan() {
        return None;
    }
    let offset = (seconds * 1_000_000_000.0) as i64;
    Some(monotonic_nanos().saturating_add(offset))
}

fn native_method(
    name: &str,
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    let function_value = value::native_function_new("asyncio", function, usize::MAX);
    value::function_set_signature(function_value, signature);
    value::function_set_full_entry(function_value, entry as *const () as usize);
    (name.to_string(), function_value, MethodKind::Normal)
}

fn self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    }
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    }
}

/// `asyncio.wait_for(awaitable, timeout)`: waits at most `timeout` seconds and
/// cancels the task when the deadline passes.
///
/// The task is scheduled on the running loop; while waiting, the calling fiber
/// polls the task so the loop keeps running its other work. Timeouts shorter
/// than the polling quantum are honoured at 1 ms granularity.
fn wait_for(args: &[i64]) -> i64 {
    let awaitable = args[0];
    let timeout_value = args.get(1).copied().unwrap_or(NONE);
    if !fiber::is_fiber(awaitable) {
        // Hydro has no other awaitables: like `await`, return the value.
        return awaitable;
    }
    let deadline = if timeout_value == NONE {
        None
    } else {
        match crate::modules::number(timeout_value) {
            Ok(seconds) => match deadline_from_seconds(seconds) {
                Some(deadline) => Some(deadline),
                None => return exc::raise_with_message(VALUE_ERROR, "invalid timeout"),
            },
            Err(err) => return err,
        }
    };
    if loop_running() && !fiber::is_done(awaitable) {
        let token = crate::heap::root_values(&[awaitable]);
        fiber::mark_owned(awaitable);
        with_loop(|state| state.driver.push_ready(awaitable));
        crate::heap::release_roots(token);
    }
    let Some(deadline) = deadline else {
        return fiber::await_value(awaitable);
    };
    if fiber::current_value().is_none() {
        // No fiber to poll from: drive the task directly. The deadline still
        // applies before the first resume.
        if monotonic_nanos() >= deadline && !fiber::is_done(awaitable) {
            fiber::cancel_value(awaitable);
            return exc::raise_with_message(TIMEOUT_ERROR, "");
        }
        drive_join_tasks(&[awaitable]);
        return finish_finished_task(awaitable);
    }
    loop {
        if fiber::is_done(awaitable) {
            return finish_finished_task(awaitable);
        }
        let now = monotonic_nanos();
        if now >= deadline {
            fiber::cancel_value(awaitable);
            return exc::raise_with_message(TIMEOUT_ERROR, "");
        }
        let remaining =
            Duration::from_nanos((deadline - now).max(1) as u64).min(Duration::from_millis(1));
        fiber::suspend_current(Some(WaitRequest::Sleep(remaining)));
        if exc::pending() {
            return NONE;
        }
    }
}

/// Reads a task that has finished: re-raises its failure, otherwise returns
/// its result.
fn finish_finished_task(task: i64) -> i64 {
    if fiber::has_error(task) {
        if fiber::is_cancelled(task) {
            return exc::raise_with_message(CANCELLED_ERROR, "");
        }
        return fiber::raise_error(task);
    }
    fiber::result_value(task)
}

const TIMEOUT_WHEN: &str = "_when";

/// The cached native `asyncio.Timeout` class.
fn timeout_class() -> i64 {
    let key = "asyncio.Timeout";
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let methods = vec![
        native_method(
            "__aenter__",
            "_asyncio_timeout_enter",
            timeout_enter_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__aexit__",
            "_asyncio_timeout_exit",
            timeout_exit_entry,
            vec![
                self_parameter(),
                positional_parameter("type"),
                positional_parameter("value"),
                positional_parameter("traceback"),
            ],
        ),
        native_method(
            "expired",
            "_asyncio_timeout_expired",
            timeout_expired_entry,
            vec![self_parameter()],
        ),
        native_method(
            "reschedule",
            "_asyncio_timeout_reschedule",
            timeout_reschedule_entry,
            vec![self_parameter(), positional_parameter("when")],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let class = value::class_new_full("Timeout".to_string(), NONE, methods, Vec::new());
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// `asyncio.timeout(delay)`: the async context manager timer.
fn timeout(args: &[i64]) -> i64 {
    let delay = args.first().copied().unwrap_or(NONE);
    let when = if delay == NONE {
        NONE
    } else {
        match crate::modules::number(delay) {
            Ok(seconds) => match deadline_from_seconds(seconds) {
                Some(deadline) => ops_int(deadline),
                None => return exc::raise_with_message(VALUE_ERROR, "invalid timeout"),
            },
            Err(err) => return err,
        }
    };
    let class = timeout_class();
    let roots = crate::heap::root_values(&[class, when]);
    let instance = value::instance_new(class);
    let inner = crate::heap::root_values(&[instance]);
    value::instance_setattr_str(instance, TIMEOUT_WHEN, when);
    crate::heap::release_roots(inner);
    crate::heap::release_roots(roots);
    instance
}

fn ops_int(n: i64) -> i64 {
    crate::ops::int_result(n)
}

extern "C" fn timeout_enter_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    if timeout_expired(instance) {
        return exc::raise_with_message(TIMEOUT_ERROR, "");
    }
    instance
}

extern "C" fn timeout_exit_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, type, value, traceback]`.
    let (instance, exception_type) = unsafe { (*argv, *argv.add(1)) };
    if timeout_expired(instance) {
        if exception_type != NONE {
            // The body already failed; its exception wins.
            return value::FALSE;
        }
        return exc::raise_with_message(TIMEOUT_ERROR, "");
    }
    value::FALSE
}

fn timeout_expired(instance: i64) -> bool {
    match value::instance_attr(instance, TIMEOUT_WHEN).and_then(value::as_integer) {
        Some(deadline) => monotonic_nanos() >= deadline,
        None => false,
    }
}

extern "C" fn timeout_expired_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    value::bool_value(timeout_expired(instance))
}

extern "C" fn timeout_reschedule_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, when]`.
    let (instance, when) = unsafe { (*argv, *argv.add(1)) };
    let when = if when == NONE {
        NONE
    } else {
        match crate::modules::number(when) {
            Ok(seconds) => match deadline_from_seconds(seconds) {
                Some(deadline) => ops_int(deadline),
                None => return exc::raise_with_message(VALUE_ERROR, "invalid timeout"),
            },
            Err(err) => return err,
        }
    };
    let roots = crate::heap::root_values(&[instance, when]);
    value::instance_setattr_str(instance, TIMEOUT_WHEN, when);
    crate::heap::release_roots(roots);
    NONE
}

/// The cached native `asyncio.Runner` class.
fn runner_class() -> i64 {
    let key = "asyncio.Runner";
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let methods = vec![
        native_method(
            "run",
            "_asyncio_runner_run",
            runner_run_entry,
            vec![self_parameter(), positional_parameter("coro")],
        ),
        native_method(
            "close",
            "_asyncio_runner_close",
            runner_close_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__enter__",
            "_asyncio_runner_enter",
            runner_enter_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__exit__",
            "_asyncio_runner_exit",
            runner_exit_entry,
            vec![
                self_parameter(),
                positional_parameter("type"),
                positional_parameter("value"),
                positional_parameter("traceback"),
            ],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let class = value::class_new_full("Runner".to_string(), NONE, methods, Vec::new());
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// `asyncio.Runner()`: a native runner over the thread's event loop.
fn runner_new() -> i64 {
    let class = runner_class();
    let roots = crate::heap::root_values(&[class]);
    let instance = value::instance_new(class);
    crate::heap::release_roots(roots);
    instance
}

extern "C" fn runner_run_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, coro]`.
    let coro = unsafe { *argv.add(1) };
    run(&[coro])
}

extern "C" fn runner_close_entry(_argv: *const i64) -> i64 {
    NONE
}

extern "C" fn runner_enter_entry(argv: *const i64) -> i64 {
    unsafe { *argv }
}

extern "C" fn runner_exit_entry(_argv: *const i64) -> i64 {
    value::FALSE
}

// -------------------------------------------------------------------------
// Event-loop objects (asyncio.new_event_loop)
// -------------------------------------------------------------------------

/// Instance attribute marking a closed loop.
const LOOP_CLOSED: &str = "_closed";
/// Instance attribute holding the loop's exception handler (`None` default).
const LOOP_EXCEPTION_HANDLER: &str = "_exception_handler";
/// Registry key holding the loop whose `run_until_complete`/`run` is driving
/// the thread (`None` when no loop is running).
const RUNNING_LOOP_KEY: &str = "asyncio.running_loop";
/// Registry key holding the current event loop installed by `set_event_loop`.
const CURRENT_LOOP_KEY: &str = "asyncio.current_loop";

/// The cached native `_Loop` class.
fn loop_class() -> i64 {
    let key = "asyncio.Loop";
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let methods = vec![
        native_method(
            "run_until_complete",
            "_asyncio_loop_run_until_complete",
            loop_run_until_complete_entry,
            vec![self_parameter(), positional_parameter("future")],
        ),
        native_method(
            "create_task",
            "_asyncio_loop_create_task",
            loop_create_task_entry,
            vec![self_parameter(), positional_parameter("coro")],
        ),
        native_method(
            "call_later",
            "_asyncio_loop_call_later",
            loop_call_later_entry,
            vec![
                self_parameter(),
                positional_parameter("delay"),
                positional_parameter("callback"),
                value::ParamMeta {
                    name: "args".to_string(),
                    kind: hydro_ir::ParamKind::VarArg,
                    default: None,
                },
            ],
        ),
        native_method(
            "close",
            "_asyncio_loop_close",
            loop_close_entry,
            vec![self_parameter()],
        ),
        native_method(
            "is_closed",
            "_asyncio_loop_is_closed",
            loop_is_closed_entry,
            vec![self_parameter()],
        ),
        native_method(
            "is_running",
            "_asyncio_loop_is_running",
            loop_is_running_entry,
            vec![self_parameter()],
        ),
        native_method(
            "set_exception_handler",
            "_asyncio_loop_set_exception_handler",
            loop_set_exception_handler_entry,
            vec![self_parameter(), positional_parameter("handler")],
        ),
        native_method(
            "get_exception_handler",
            "_asyncio_loop_get_exception_handler",
            loop_get_exception_handler_entry,
            vec![self_parameter()],
        ),
        native_method(
            "shutdown_asyncgens",
            "_asyncio_loop_shutdown_asyncgens",
            loop_shutdown_asyncgens_entry,
            vec![self_parameter()],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let class = value::class_new_full("_Loop".to_string(), NONE, methods, Vec::new());
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// `asyncio.new_event_loop()`: a handle on the thread's native loop.
///
/// The runtime has one loop per thread; a fresh handle drops pending work from
/// a previous loop, mirroring the independent state a new CPython loop has.
fn new_event_loop() -> i64 {
    ensure_loop();
    with_loop(|state| {
        if !state.running {
            state.reset_work();
        }
    });
    let class = loop_class();
    let roots = crate::heap::root_values(&[class]);
    let instance = value::instance_new(class);
    let instance_roots = crate::heap::root_values(&[instance]);
    value::instance_set_attrs_str(
        instance,
        &[(LOOP_CLOSED, FALSE), (LOOP_EXCEPTION_HANDLER, NONE)],
    );
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    instance
}

/// Whether `value` is one of the native loop handles.
fn is_loop(value: i64) -> bool {
    value::instance_attr(value, LOOP_CLOSED).is_some()
}

fn loop_closed(instance: i64) -> bool {
    value::instance_attr(instance, LOOP_CLOSED) == Some(TRUE)
}

fn running_loop_value() -> Option<i64> {
    globals::registry_get(RUNNING_LOOP_KEY).filter(|&value| value != NONE)
}

fn current_loop_value() -> Option<i64> {
    globals::registry_get(CURRENT_LOOP_KEY).filter(|&value| value != NONE)
}

fn publish_running_loop(loop_value: i64) {
    globals::registry_set(RUNNING_LOOP_KEY, loop_value);
    task::set_running_loop_state(loop_value);
}

fn clear_running_loop() {
    globals::registry_set(RUNNING_LOOP_KEY, NONE);
    task::set_running_loop_state(NONE);
}

/// The loop object reported by `get_running_loop()` while the driver runs.
fn ensure_running_loop_instance() -> i64 {
    if let Some(loop_value) = running_loop_value() {
        return loop_value;
    }
    // `loop_new_without_reset` would avoid dropping scheduled work; the
    // running-loop handle must not disturb the driver it describes.
    let class = loop_class();
    let roots = crate::heap::root_values(&[class]);
    let instance = value::instance_new(class);
    let instance_roots = crate::heap::root_values(&[instance]);
    value::instance_set_attrs_str(
        instance,
        &[(LOOP_CLOSED, FALSE), (LOOP_EXCEPTION_HANDLER, NONE)],
    );
    globals::registry_set(RUNNING_LOOP_KEY, instance);
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    instance
}

/// `asyncio.set_event_loop(loop)`: installs the current loop handle.
fn set_event_loop(args: &[i64]) -> i64 {
    let loop_value = args[0];
    if loop_value != NONE && !is_loop(loop_value) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "loop must be an instance of AbstractEventLoop or None, not '{}'",
                value::type_name(loop_value)
            ),
        );
    }
    globals::registry_set(CURRENT_LOOP_KEY, loop_value);
    NONE
}

/// `asyncio.get_event_loop()`: the running loop, else the installed one.
fn get_event_loop() -> i64 {
    if let Some(loop_value) = running_loop_value() {
        return loop_value;
    }
    if let Some(loop_value) = current_loop_value() {
        return loop_value;
    }
    exc::raise_with_message(
        RUNTIME_ERROR,
        "There is no current event loop in thread 'MainThread'",
    )
}

/// `asyncio.get_running_loop()`: the loop currently driving this thread.
fn get_running_loop() -> i64 {
    if let Some(loop_value) = running_loop_value() {
        return loop_value;
    }
    if loop_running() {
        return ensure_running_loop_instance();
    }
    exc::raise_with_message(RUNTIME_ERROR, "no running event loop")
}

/// `loop.run_until_complete(future)`: drives `future` to completion.
///
/// The coroutine (or a task already created on this loop) runs on the thread's
/// native loop; tasks it schedules keep running after this call returns, like a
/// CPython loop. A non-fiber value is already complete under Hydro's eager
/// await model; it is returned unchanged after the loop runs every already
/// runnable task and due `call_later` callback once.
fn loop_run_until_complete(instance: i64, future: i64) -> i64 {
    if loop_closed(instance) {
        return exc::raise_with_message(RUNTIME_ERROR, "Event loop is closed");
    }
    if loop_running() {
        return exc::raise_with_message(RUNTIME_ERROR, "This event loop is already running");
    }
    if !fiber::is_fiber(future) {
        // The eager await model leaves nothing for this call to drive, but a
        // queued task or an already-due `call_later` callback must still make
        // progress exactly as it would during a CPython loop step.
        ensure_loop();
        publish_running_loop(instance);
        with_loop(|state| {
            state.running = true;
            state.current = NONE;
        });
        loop {
            let task = with_loop(|state| {
                state.driver.expire_calls();
                state.driver.next_ready()
            })
            .flatten();
            match task {
                Some(task) => step_task(task),
                None => {
                    if !drain_due_callbacks() {
                        break;
                    }
                }
            }
        }
        with_loop(|state| {
            state.running = false;
            state.current = NONE;
        });
        clear_running_loop();
        return future;
    }
    if fiber::kind(future) != Some(FiberKind::Coroutine) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "An asyncio.Future, a coroutine or an awaitable is required",
        );
    }
    ensure_loop();
    publish_running_loop(instance);
    with_loop(|state| {
        state.running = true;
        state.current = NONE;
        state.driver.push_ready(future);
    });
    let finished = drive_root(future);
    with_loop(|state| {
        state.running = false;
        state.current = NONE;
    });
    clear_running_loop();
    if !finished {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            "Event loop stopped before Future completed.",
        );
    }
    let token = crate::heap::root_values(&[future]);
    let result = fiber::finish_value(future);
    crate::heap::release_roots(token);
    result
}

/// `loop.create_task(coro)`: schedules a coroutine on this loop.
///
/// Unlike `asyncio.create_task`, a loop object accepts tasks while it is not
/// running: they wait in the ready queue until the next
/// `run_until_complete`/`run`.
fn loop_create_task(instance: i64, coro: i64) -> i64 {
    if loop_closed(instance) {
        return exc::raise_with_message(RUNTIME_ERROR, "Event loop is closed");
    }
    if fiber::kind(coro) != Some(FiberKind::Coroutine) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "a coroutine was expected, got something else",
        );
    }
    ensure_loop();
    let token = crate::heap::root_values(&[coro]);
    fiber::mark_owned(coro);
    with_loop(|state| state.driver.push_ready(coro));
    crate::heap::release_roots(token);
    coro
}

/// `loop.call_later(delay, callback, *args)`: runs `callback` after `delay`
/// seconds of loop time.
fn loop_call_later(instance: i64, delay: i64, callback: i64, extra: i64) -> i64 {
    if loop_closed(instance) {
        return exc::raise_with_message(RUNTIME_ERROR, "Event loop is closed");
    }
    let seconds = match crate::modules::number(delay) {
        Ok(seconds) => seconds,
        Err(err) => return err,
    };
    if crate::builtins::callable(callback) != TRUE {
        return exc::raise_with_message(TYPE_ERROR, "callback must be a callable");
    }
    let arguments: Vec<i64> = value::as_list(extra)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let when = if seconds.is_finite() && seconds > 0.0 && seconds < u64::MAX as f64 {
        Instant::now()
            .checked_add(Duration::from_secs_f64(seconds))
            .unwrap_or_else(Instant::now)
    } else {
        Instant::now()
    };
    ensure_loop();
    with_loop(|state| state.driver.push_call(when, callback, &arguments));
    NONE
}

fn loop_close(instance: i64) -> i64 {
    if loop_running() {
        return exc::raise_with_message(RUNTIME_ERROR, "Cannot close a running event loop");
    }
    if !loop_closed(instance) {
        with_loop(|state| state.reset_work());
        value::instance_setattr_str(instance, LOOP_CLOSED, TRUE);
    }
    NONE
}

extern "C" fn loop_run_until_complete_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, future]`.
    let (instance, future) = unsafe { (*argv, *argv.add(1)) };
    loop_run_until_complete(instance, future)
}

extern "C" fn loop_create_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, coro]`.
    let (instance, coro) = unsafe { (*argv, *argv.add(1)) };
    loop_create_task(instance, coro)
}

extern "C" fn loop_call_later_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, delay, callback, args]`.
    let (instance, delay, callback, extra) =
        unsafe { (*argv, *argv.add(1), *argv.add(2), *argv.add(3)) };
    loop_call_later(instance, delay, callback, extra)
}

extern "C" fn loop_close_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    loop_close(unsafe { *argv })
}

extern "C" fn loop_is_closed_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    if loop_closed(unsafe { *argv }) {
        TRUE
    } else {
        FALSE
    }
}

extern "C" fn loop_is_running_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    if loop_running() && running_loop_value() == Some(instance) {
        TRUE
    } else {
        FALSE
    }
}

extern "C" fn loop_set_exception_handler_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, handler]`.
    let (instance, handler) = unsafe { (*argv, *argv.add(1)) };
    value::instance_setattr_str(instance, LOOP_EXCEPTION_HANDLER, handler);
    NONE
}

extern "C" fn loop_get_exception_handler_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    value::instance_attr(unsafe { *argv }, LOOP_EXCEPTION_HANDLER).unwrap_or(NONE)
}

/// `loop.shutdown_asyncgens()`: the loop-level async-generator finalizer.
///
/// Hydro finalizes an async generator when its last reference dies (the
/// fiber's own finalization), so there is no loop-held queue of scheduled
/// finalizers to drain here; the already-complete work is `None`.
extern "C" fn loop_shutdown_asyncgens_entry(_argv: *const i64) -> i64 {
    NONE
}

/// `asyncio.staggered.staggered_race(coro_fns, delay)`.
///
/// Starts each coroutine function in turn, returning `(winner_result,
/// winner_index, exceptions)` for the first one that returns normally.
///
/// Documented deviation: the candidates run one at a time, so a later
/// candidate only starts after the previous one fails (and after `delay`).
/// Hydro's driver has no select-style wait, so CPython's concurrent starts
/// with staggered timers are not reproduced; the result contract is.
fn staggered_race(args: &[i64]) -> i64 {
    let functions = materialize(args[0]);
    if exc::pending() {
        return NONE;
    }
    let delay = args.get(1).copied().unwrap_or(NONE);
    let delay_seconds = if delay == NONE {
        None
    } else {
        match crate::modules::number(delay) {
            Ok(seconds) if seconds.is_finite() && seconds >= 0.0 => Some(seconds),
            Ok(_) => {
                return exc::raise_with_message(VALUE_ERROR, "delay must be a non-negative number")
            }
            Err(err) => return err,
        }
    };
    let candidates: Vec<i64> = value::as_list(functions)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let token = crate::heap::root_values(&candidates);
    let exceptions = value::list_new(Vec::new());
    let exception_roots = crate::heap::root_values(&[exceptions]);
    let mut winner: Option<(i64, i64)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if index > 0 {
            if let Some(seconds) = delay_seconds {
                if seconds > 0.0 {
                    fiber::blocking_sleep(Duration::from_secs_f64(seconds));
                }
            }
        }
        let coro = crate::builtins::call(*candidate, 0, std::ptr::null());
        if exc::pending() {
            let raised = exc::pending_value();
            exc::clear();
            push_exception(exceptions, raised);
            continue;
        }
        let result = fiber::await_value(coro);
        if exc::pending() {
            let raised = exc::pending_value();
            exc::clear();
            push_exception(exceptions, raised);
            continue;
        }
        winner = Some((index as i64, result));
        break;
    }
    let (winner_result, winner_index) = match winner {
        Some((index, result)) => (result, ops_int(index)),
        None => (NONE, NONE),
    };
    let winner_roots = crate::heap::root_values(&[winner_result, winner_index, exceptions]);
    let outcome = value::tuple_new(vec![winner_result, winner_index, exceptions]);
    crate::heap::release_roots(winner_roots);
    crate::heap::release_roots(exception_roots);
    crate::heap::release_roots(token);
    outcome
}

fn push_exception(exceptions: i64, raised: i64) {
    let roots = crate::heap::root_values(&[exceptions, raised]);
    if let Some(mut items) = value::list_items_mut(exceptions) {
        items.push(raised);
    }
    crate::heap::write_barrier_edge(exceptions, raised);
    crate::heap::release_roots(roots);
}

/// Materialises a constant of the `asyncio.staggered` module: its `contextlib`
/// and `asyncio` imports are real module values.
pub(crate) fn staggered_constant(name: &str) -> Option<i64> {
    match name {
        "contextlib" => Some(crate::modules::module_value_by_name("contextlib")),
        "asyncio" => Some(crate::modules::module_value_by_name("asyncio")),
        _ => None,
    }
}

/// Module-level function dispatch. Arity is validated against the shared spec
/// before this is called.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "run" => run(args),
        "sleep" => sleep(args),
        "gather" => gather(args),
        "create_task" => create_task(args),
        "current_task" => current_task(),
        "TaskGroup" => task_group_new(),
        "wait_for" => wait_for(args),
        "timeout" => timeout(args),
        "Runner" => runner_new(),
        "new_event_loop" => new_event_loop(),
        "set_event_loop" => set_event_loop(args),
        "get_event_loop" => get_event_loop(),
        "get_running_loop" => get_running_loop(),
        "staggered_race" => staggered_race(args),
        // `asyncio.coroutines` predicates (re-exported by `asyncio`): look
        // through the `_is_coroutine` marker `asyncio.coroutine` set.
        "iscoroutinefunction" => is_coroutine_function(args),
        "iscoroutine" => is_coroutine(args),
        _ => missing_attribute(function),
    }
}

/// Whether `obj` carries the `asyncio.coroutine`-style `_is_coroutine`
/// marker. The marker is compared by identity with the sentinel.
fn has_coroutine_marker(obj: i64) -> bool {
    let Some(marker) = coroutines_constant("_is_coroutine") else {
        return false;
    };
    let name = b"_is_coroutine";
    if crate::core::methods::hasattr(obj, name.as_ptr(), name.len()) != value::TRUE {
        return false;
    }
    crate::core::methods::getattr(obj, name.as_ptr(), name.len()) == marker
}

/// `asyncio.iscoroutinefunction(func)`.
fn is_coroutine_function(args: &[i64]) -> i64 {
    let Some(&obj) = args.first() else {
        return value::FALSE;
    };
    let result = crate::modules::inspect::call("iscoroutinefunction", &[obj]);
    if exc::pending() {
        return result;
    }
    if result == value::TRUE {
        return value::TRUE;
    }
    value::bool_value(has_coroutine_marker(obj))
}

/// `asyncio.iscoroutine(obj)`.
fn is_coroutine(args: &[i64]) -> i64 {
    let result = crate::modules::inspect::call("iscoroutine", args);
    if exc::pending() || result == value::TRUE {
        return result;
    }
    let Some(&obj) = args.first() else {
        return result;
    };
    value::bool_value(
        is_hydro_sleep_awaitable_subclass(obj)
            || stream_await::is_stream_awaitable_subclass(obj),
    )
}

/// Module-aware dispatch for the `asyncio` tree.
///
/// `asyncio.events` owns the policy hook (`_set_event_loop_policy`); every
/// other name belongs to the top-level `asyncio` surface.
/// Keyword-aware dispatch for directory-owned `_asyncio` helpers. The
/// stock-task create helpers accept arbitrary task-factory keywords and
/// delegate non-fast calls to their Python fallback bodies; every other
/// keyword call has already had its declared parameters bound by the central
/// dispatcher, so an empty remainder simply forwards to `call_module`.
pub(crate) fn call_kw_module(
    module: &str,
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if module == "_asyncio" {
        if let Some(result) = task::call_kw(function, args, keywords) {
            return result;
        }
    }
    if keywords.is_empty() {
        return call_module(module, function, args);
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("{module}.{function}() does not accept keyword arguments"),
    )
}

pub(crate) fn call_module(module: &str, function: &str, args: &[i64]) -> i64 {
    if module == "_asyncio" {
        if let Some(result) = task::call(function, args) {
            return result;
        }
        if let Some(result) = future::call(function, args) {
            return result;
        }
        return call(function, args);
    }
    if module == "asyncio.events" {
        return match function {
            // The runtime has no pluggable policy: clearing it is accepted and
            // leaves the single native loop in place.
            "_set_event_loop_policy" => NONE,
            _ => super::missing_attribute(module, function),
        };
    }
    call(function, args)
}

/// Materialises a constant of the nested `asyncio.coroutines` module.
///
/// `_is_coroutine` is an identity sentinel: decorated coroutine functions
/// store it in their `_is_coroutine` attribute and
/// `asyncio.iscoroutinefunction` (and the compatibility shims around
/// `inspect.iscoroutinefunction`) compare with `is`. One cached plain object
/// gives that comparison stable identity across reads.
pub(crate) fn coroutines_constant(name: &str) -> Option<i64> {
    if name != "_is_coroutine" {
        return None;
    }
    let key = "asyncio.coroutines._is_coroutine";
    if let Some(cached) = globals::registry_get(key) {
        return Some(cached);
    }
    let sentinel = value::instance_new(value::object_class());
    globals::registry_set(key, sentinel);
    Some(sentinel)
}

/// The names `_asyncio` forwards to the pure-Python implementation, as
/// `(defining submodule, name)`.
///
/// `_asyncio` is CPython's C accelerator; in Hydro the `asyncio` package's
/// Python implementations are the only ones, so the alias resolves each
/// accelerator name to the object the package already defines. That keeps
/// `futures.py`'s `Future = _CFuture = _asyncio.Future` (and the `tasks.py` /
/// `events.py` accelerator imports) assigning exactly the class or function
/// the package itself uses, instead of a second implementation.
fn accelerator_member(name: &str) -> Option<(&'static str, &str)> {
    Some(match name {
        "Future" | "future_add_to_awaited_by" | "future_discard_from_awaited_by" => {
            ("asyncio.futures", name)
        }
        "Task" | "all_tasks" | "current_task" => ("asyncio.tasks", name),
        "_register_task" | "_register_eager_task" | "_unregister_task"
        | "_unregister_eager_task" | "_enter_task" | "_leave_task" | "_swap_current_task" => {
            ("asyncio.tasks", name)
        }
        "get_running_loop" | "get_event_loop" | "_get_running_loop" | "_set_running_loop" => {
            ("asyncio.events", name)
        }
        "isfuture" | "iscoroutine" => ("asyncio.coroutines", name),
        _ => return None,
    })
}

/// Resolves one of `_asyncio`'s accelerator names to the value the `asyncio`
/// package defines for it, if that module has already run.
fn accelerator_value(name: &str) -> Option<i64> {
    let (module, member) = accelerator_member(name)?;
    globals::lookup(module, member)
}

/// Materialises `asyncio` constants for the constant lookup path:
/// `CancelledError` resolves to its cached exception class (matching the
/// legacy `constant_value` arm), and `asyncio.coroutines._is_coroutine` to a
/// cache-backed sentinel, so a failure to produce it surfaces as the same
/// `AttributeError` the legacy arm raised.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if module == "_asyncio" {
        if name == "_hydro_sleep" {
            return Some(hydro_sleep_function());
        }
        if name == "_hydro_deque_popleft" {
            return Some(deque_popleft_function());
        }
        if name == "_hydro_run_ready_batch" {
            return Some(run_ready_batch_function());
        }
        if name == "_hydro_run_once_io" {
            return Some(run_once_io_function());
        }
        if name == "_hydro_run_forever_io" {
            return Some(run_forever_io_function());
        }
        if name == "_hydro_stream_feed_data" {
            return Some(stream_feed_data_function());
        }
        if name == "_hydro_protocol_data_received" {
            return Some(protocol_data_received_function());
        }
        if name == "_hydro_transport_read_ready" {
            return Some(transport_read_ready_function());
        }
        if name == "_hydro_transport_write" {
            return Some(transport_write_function());
        }
        if name == "_hydro_stream_wait_data" {
            return Some(stream_await::stream_wait_data_function());
        }
        if name == "_hydro_stream_readexactly" {
            return Some(stream_await::stream_readexactly_function());
        }
        if name == "_hydro_stream_drain_ready" {
            return Some(stream_await::stream_drain_ready_function());
        }
        if name == "_hydro_stream_writer_write" {
            return Some(stream_await::stream_writer_write_function());
        }
        if name == "_hydro_gather_schedule" {
            return Some(gather_schedule_function());
        }
        if name == "_hydro_gather_collect" {
            return Some(gather_collect_function());
        }
        if name == "_hydro_gather_state" {
            return Some(gather_state_function());
        }
        return future::module_value(name).or_else(|| task::module_value(name));
    }
    if module == "asyncio.events" && name == "_event_loop_policy" {
        return Some(NONE);
    }
    if module == "asyncio" && name == "CancelledError" {
        return Some(exc::exception_class(CANCELLED_ERROR));
    }
    // `_asyncio`'s accelerator surface (the alias routes it through
    // `asyncio`): `from _asyncio import Task` and friends.
    if module == "asyncio" {
        if let Some(value) = accelerator_value(name) {
            return Some(value);
        }
    }
    if module != "asyncio.coroutines" || name != "_is_coroutine" {
        return None;
    }
    Some(coroutines_constant("_is_coroutine").unwrap_or_else(|| {
        crate::modules::missing_attribute("asyncio.coroutines", "_is_coroutine")
    }))
}

/// Attribute lookup path for `asyncio.CancelledError`,
/// `asyncio.coroutines._is_coroutine` and the `_asyncio` accelerator names;
/// every other name falls through to the central spec.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    if module == "_asyncio" {
        if name == "_hydro_sleep" {
            return Some(hydro_sleep_function());
        }
        if name == "_hydro_deque_popleft" {
            return Some(deque_popleft_function());
        }
        if name == "_hydro_run_ready_batch" {
            return Some(run_ready_batch_function());
        }
        if name == "_hydro_run_once_io" {
            return Some(run_once_io_function());
        }
        if name == "_hydro_run_forever_io" {
            return Some(run_forever_io_function());
        }
        if name == "_hydro_stream_feed_data" {
            return Some(stream_feed_data_function());
        }
        if name == "_hydro_protocol_data_received" {
            return Some(protocol_data_received_function());
        }
        if name == "_hydro_transport_read_ready" {
            return Some(transport_read_ready_function());
        }
        if name == "_hydro_transport_write" {
            return Some(transport_write_function());
        }
        if name == "_hydro_stream_wait_data" {
            return Some(stream_await::stream_wait_data_function());
        }
        if name == "_hydro_stream_readexactly" {
            return Some(stream_await::stream_readexactly_function());
        }
        if name == "_hydro_stream_drain_ready" {
            return Some(stream_await::stream_drain_ready_function());
        }
        if name == "_hydro_stream_writer_write" {
            return Some(stream_await::stream_writer_write_function());
        }
        if name == "_hydro_gather_schedule" {
            return Some(gather_schedule_function());
        }
        if name == "_hydro_gather_collect" {
            return Some(gather_collect_function());
        }
        if name == "_hydro_gather_state" {
            return Some(gather_state_function());
        }
        if name == "_HydroLock" {
            return Some(sync::lock_class());
        }
        if name == "_HydroEvent" {
            return Some(sync::event_class());
        }
        if let Some(value) = future::module_value(name).or_else(|| task::module_value(name)) {
            return Some(value);
        }
        // The `_asyncio` central table inherits the `asyncio` function list,
        // but CPython's accelerator exposes only Future/Task and the loop/task
        // bookkeeping helpers; do not leak `asyncio.run`/`sleep`/etc.
        return Some(exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '_asyncio' has no attribute '{name}'"),
        ));
    }
    if module == "asyncio" && name == "CancelledError" {
        return Some(exc::exception_class(CANCELLED_ERROR));
    }
    if module == "asyncio" {
        if let Some(value) = accelerator_value(name) {
            return Some(value);
        }
    }
    if module != "asyncio.coroutines" || name != "_is_coroutine" {
        return None;
    }
    Some(coroutines_constant("_is_coroutine").unwrap_or_else(|| {
        crate::modules::missing_attribute("asyncio.coroutines", "_is_coroutine")
    }))
}

/// The CPython 3.14.9 `_asyncio` public attribute set; `dir(_asyncio)` uses
/// this instead of the inherited `asyncio` spec table.
pub(crate) fn accelerator_names() -> &'static [&'static str] {
    &[
        "Future",
        "Task",
        "_enter_task",
        "_get_running_loop",
        "_leave_task",
        "_register_eager_task",
        "_register_task",
        "_set_running_loop",
        "_swap_current_task",
        "_unregister_eager_task",
        "_unregister_task",
        "all_tasks",
        "current_task",
        "future_add_to_awaited_by",
        "future_discard_from_awaited_by",
        "get_event_loop",
        "get_running_loop",
    ]
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    call_kw_module: Some(call_kw_module),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    ..ModuleDef::EMPTY
};

//! Native `_asyncio._HydroLock` / `_asyncio._HydroEvent` synchronization
//! primitives.
//!
//! The state lives in NUL-prefixed instance attributes, so the collector traces
//! the waiter lists and cached completed futures like any other instance
//! attribute. Native methods return exact `_asyncio.Future` instances for
//! immediate completion and for pending waiters; `Lock.acquire()` returns a
//! coroutine fiber so `asyncio.create_task(lock.acquire())` keeps working.

use std::cell::Cell;

use crate::core::globals;
use crate::exc::{self, RUNTIME_ERROR};
use crate::fiber;
use crate::heap;
use crate::value::{self, FALSE, NONE, TRUE};
use hydro_ir::{MethodKind, ParamKind};

/// Hidden instance-state attribute names.
const LOCK_LOCKED: &str = "_locked";
const LOCK_WAITERS: &str = "_waiters";
const LOCK_DONE_TRUE: &str = "\0hydro_lock_done_true";
const LOCK_DONE_NONE: &str = "\0hydro_lock_done_none";

const EVENT_VALUE: &str = "_value";
const EVENT_WAITERS: &str = "_waiters";
const EVENT_DONE_TRUE: &str = "\0hydro_event_done_true";

const LOCK_KEY: &str = "asyncio._asyncio.HydroLock.class";
const EVENT_KEY: &str = "asyncio._asyncio.HydroEvent.class";

thread_local! {
    static LOCK_CLASS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
    static EVENT_CLASS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
}

fn cached_class(
    key: &str,
    cache: &'static std::thread::LocalKey<Cell<(u64, i64)>>,
) -> Option<i64> {
    let generation = heap::generation();
    let (cached_generation, cached) = cache.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let class = globals::registry_get(key)?;
    if class == NONE {
        return None;
    }
    cache.with(|cell| cell.set((generation, class)));
    Some(class)
}

/// The cached native `_HydroLock` class.
pub(crate) fn lock_class() -> i64 {
    if let Some(cached) = cached_class(LOCK_KEY, &LOCK_CLASS_CACHE) {
        return cached;
    }
    let methods = vec![
        native_method(
            "__init__",
            "_asyncio_lock_init",
            lock_init_entry,
            vec![self_parameter()],
        ),
        native_method(
            "acquire",
            "_asyncio_lock_acquire",
            lock_acquire_entry,
            vec![self_parameter()],
        ),
        native_method(
            "release",
            "_asyncio_lock_release",
            lock_release_entry,
            vec![self_parameter()],
        ),
        native_method(
            "locked",
            "_asyncio_lock_locked",
            lock_locked_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__aenter__",
            "_asyncio_lock_aenter",
            lock_aenter_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__aexit__",
            "_asyncio_lock_aexit",
            lock_aexit_entry,
            vec![
                self_parameter(),
                positional_parameter("exc_type"),
                positional_parameter("exc"),
                positional_parameter("tb"),
            ],
        ),
        native_method(
            "__repr__",
            "_asyncio_lock_repr",
            lock_repr_entry,
            vec![self_parameter()],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = heap::root_values(&values);
    let class = value::class_new_full("Lock".to_string(), NONE, methods, Vec::new());
    if class != NONE && !exc::pending() {
        let class_roots = heap::root_values(std::slice::from_ref(&class));
        globals::registry_set(LOCK_KEY, class);
        LOCK_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
        heap::release_roots(class_roots);
    }
    heap::release_roots(roots);
    class
}

/// The cached native `_HydroEvent` class.
pub(crate) fn event_class() -> i64 {
    if let Some(cached) = cached_class(EVENT_KEY, &EVENT_CLASS_CACHE) {
        return cached;
    }
    let methods = vec![
        native_method(
            "__init__",
            "_asyncio_event_init",
            event_init_entry,
            vec![self_parameter()],
        ),
        native_method(
            "wait",
            "_asyncio_event_wait",
            event_wait_entry,
            vec![self_parameter()],
        ),
        native_method(
            "set",
            "_asyncio_event_set",
            event_set_entry,
            vec![self_parameter()],
        ),
        native_method(
            "clear",
            "_asyncio_event_clear",
            event_clear_entry,
            vec![self_parameter()],
        ),
        native_method(
            "is_set",
            "_asyncio_event_is_set",
            event_is_set_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__repr__",
            "_asyncio_event_repr",
            event_repr_entry,
            vec![self_parameter()],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = heap::root_values(&values);
    let class = value::class_new_full("Event".to_string(), NONE, methods, Vec::new());
    if class != NONE && !exc::pending() {
        let class_roots = heap::root_values(std::slice::from_ref(&class));
        globals::registry_set(EVENT_KEY, class);
        EVENT_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
        heap::release_roots(class_roots);
    }
    heap::release_roots(roots);
    class
}

// -------------------------------------------------------------------------
// Construction helpers
// -------------------------------------------------------------------------

fn native_method(
    name: &str,
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    let function_value = value::native_function_new("_asyncio", function, usize::MAX);
    value::function_set_signature(function_value, signature);
    value::function_set_full_entry(function_value, entry as *const () as usize);
    (name.to_string(), function_value, MethodKind::Normal)
}

fn self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

// -------------------------------------------------------------------------
// Loop / future helpers
// -------------------------------------------------------------------------

/// The loop on which the current task runs, or the active running loop when
/// called from a plain callback. `NONE` when no loop is available.
fn current_loop() -> i64 {
    let task = super::task::running_task_state();
    if task != NONE {
        let (loop_value, _) = super::future::future_loop_and_blocking(task);
        if loop_value != NONE {
            return loop_value;
        }
    }
    super::task::running_loop_state()
}

/// Allocates a pending `_asyncio.Future` attached to `loop_value` (or the
/// default loop when `loop_value == NONE`). Returns `NONE` with a pending
/// exception on failure.
fn pending_future_new(loop_value: i64) -> i64 {
    let class = super::future::future_class();
    let roots = heap::root_values(&[class, loop_value]);
    let future = value::instance_new(class);
    if future == NONE {
        heap::release_roots(roots);
        return NONE;
    }
    let future_roots = heap::root_values(std::slice::from_ref(&future));
    let init = super::future::future_init_internal(future, loop_value);
    let _ = init;
    let result = if exc::pending() { NONE } else { future };
    heap::release_roots(future_roots);
    heap::release_roots(roots);
    result
}

fn pending_future(loop_value: i64, reuse: bool) -> i64 {
    if !reuse {
        return pending_future_new(loop_value);
    }
    let task = super::task::running_task_state();
    if task != NONE && super::task::is_exact_task(task) {
        let cached = value::instance_attr(task, super::task::TASK_REUSABLE_FUTURE).unwrap_or(NONE);
        if cached != NONE {
            if super::future::future_loop_value(cached) == loop_value
                && super::future::future_reset_pending_for_reuse(cached, loop_value)
            {
                return cached;
            }
        } else {
            let created = pending_future_new(loop_value);
            if created != NONE && !exc::pending() {
                value::instance_setattr_str(task, super::task::TASK_REUSABLE_FUTURE, created);
            }
            return created;
        }
    }
    pending_future_new(loop_value)
}

/// Returns the cached completed future stored on `owner` under `key`, creating
/// and storing it on first use (or when the cached future belongs to a
/// different loop).
fn completed_future(owner: i64, key: &str, result: i64) -> i64 {
    let loop_value = current_loop();
    let existing = value::instance_attr(owner, key).unwrap_or(NONE);
    if existing != NONE {
        let (future_loop, state) = super::future::future_state_and_loop(existing);
        if state == super::future::FUTURE_FINISHED
            && (loop_value == NONE || future_loop == loop_value)
        {
            return existing;
        }
    }
    let class = super::future::future_class();
    let roots = heap::root_values(&[owner, class, loop_value, result]);
    let future = value::instance_new(class);
    if future == NONE {
        heap::release_roots(roots);
        return NONE;
    }
    let future_roots = heap::root_values(std::slice::from_ref(&future));
    let init = super::future::future_init_internal(future, loop_value);
    let _ = init;
    if exc::pending() {
        heap::release_roots(future_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let set = super::future::future_set_result_internal(future, result);
    let _ = set;
    if exc::pending() {
        heap::release_roots(future_roots);
        heap::release_roots(roots);
        return NONE;
    }
    value::instance_setattr_str(owner, key, future);
    heap::release_roots(future_roots);
    heap::release_roots(roots);
    future
}

fn ensure_waiters(obj: i64, key: &str) -> i64 {
    let existing = value::instance_attr(obj, key).unwrap_or(NONE);
    if existing != NONE && value::as_list(existing).is_some() {
        return existing;
    }
    let list = value::list_new(Vec::new());
    let token = heap::root_values(&[list]);
    value::instance_setattr_str(obj, key, list);
    heap::release_roots(token);
    list
}

// -------------------------------------------------------------------------
// Lock
// -------------------------------------------------------------------------

fn waiter_parts(entry: i64) -> (i64, i64) {
    match value::as_tuple(entry) {
        Some(items) if items.len() == 2 => (items[0], items[1]),
        _ => (NONE, NONE),
    }
}

fn waiter_live(entry: i64) -> bool {
    let (future, _) = waiter_parts(entry);
    future != NONE && super::future::future_state(future) == super::future::FUTURE_PENDING
}

/// Reports whether any live waiter remains in the lock waiter list. The empty
/// fast path (uncontended locks) never allocates.
fn lock_has_live_waiter(waiters: i64) -> bool {
    let snapshot = match value::list_items_mut(waiters) {
        Some(items) => {
            if items.is_empty() {
                return false;
            }
            items.as_slice().to_vec()
        }
        None => return false,
    };
    snapshot.iter().any(|&entry| waiter_live(entry))
}

/// Pops dead waiters from the front and returns the first live entry, or
/// `NONE`. No heap allocation/user code happens while the list guard is held.
fn pop_first_live_waiter(waiters: i64) -> i64 {
    loop {
        let entry = match value::list_items_mut(waiters) {
            Some(mut items) => {
                if items.is_empty() {
                    return NONE;
                }
                items.remove(0)
            }
            None => return NONE,
        };
        let token = heap::root_values(std::slice::from_ref(&entry));
        let live = waiter_live(entry);
        heap::release_roots(token);
        if live {
            return entry;
        }
    }
}

fn lock_init_inner(obj: i64) -> i64 {
    let waiters = value::list_new(Vec::new());
    let token = heap::root_values(&[waiters]);
    value::instance_set_attrs_str(
        obj,
        &[
            (LOCK_LOCKED, FALSE),
            (LOCK_WAITERS, waiters),
            (LOCK_DONE_TRUE, NONE),
            (LOCK_DONE_NONE, NONE),
        ],
    );
    heap::release_roots(token);
    NONE
}

/// Returns an exact future resolving `result` when the lock is immediately
/// available, or a pending future after queueing a FIFO waiter.
fn lock_acquire_future(lock: i64, result: i64, reuse: bool) -> i64 {
    let token = heap::root_values(&[lock, result]);
    let out = lock_acquire_future_inner(lock, result, reuse);
    heap::release_roots(token);
    out
}

fn lock_acquire_future_inner(lock: i64, result: i64, reuse: bool) -> i64 {
    let locked = value::instance_attr(lock, LOCK_LOCKED) == Some(TRUE);
    let waiters = ensure_waiters(lock, LOCK_WAITERS);
    if !locked && !lock_has_live_waiter(waiters) {
        value::instance_setattr_str(lock, LOCK_LOCKED, TRUE);
        let key = if result == TRUE {
            LOCK_DONE_TRUE
        } else {
            LOCK_DONE_NONE
        };
        return completed_future(lock, key, result);
    }
    let loop_value = current_loop();
    let future = pending_future(loop_value, reuse);
    if future == NONE || exc::pending() {
        return NONE;
    }
    let future_roots = heap::root_values(std::slice::from_ref(&future));
    let entry = value::tuple_new(vec![future, result]);
    if entry == NONE {
        heap::release_roots(future_roots);
        return NONE;
    }
    let entry_roots = heap::root_values(std::slice::from_ref(&entry));
    let _ = crate::container::list_append(waiters, entry);
    heap::release_roots(entry_roots);
    heap::release_roots(future_roots);
    future
}

fn lock_release_inner(lock: i64) -> i64 {
    if value::instance_attr(lock, LOCK_LOCKED) != Some(TRUE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Lock is not acquired.");
    }
    value::instance_setattr_str(lock, LOCK_LOCKED, FALSE);
    let waiters = ensure_waiters(lock, LOCK_WAITERS);
    let picked = pop_first_live_waiter(waiters);
    if picked == NONE {
        return NONE;
    }
    let token = heap::root_values(std::slice::from_ref(&picked));
    let (future, result) = waiter_parts(picked);
    if future != NONE {
        value::instance_setattr_str(lock, LOCK_LOCKED, TRUE);
        let _ = super::future::future_set_result_internal(future, result);
    }
    heap::release_roots(token);
    NONE
}

fn lock_release(lock: i64) -> i64 {
    let token = heap::root_values(std::slice::from_ref(&lock));
    let out = lock_release_inner(lock);
    heap::release_roots(token);
    out
}

extern "C" fn lock_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    if value::as_instance(obj).is_none() {
        return NONE;
    }
    let token = heap::root_values(std::slice::from_ref(&obj));
    let out = lock_init_inner(obj);
    heap::release_roots(token);
    out
}

extern "C" fn lock_acquire_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`. `asyncio.create_task(lock.acquire())`
    // expects a coroutine, matching the pure-Python `async def acquire`.
    let lock = unsafe { *argv };
    let token = heap::root_values(std::slice::from_ref(&lock));
    let coroutine = value::fiber_coroutine_new(
        lock_acquire_coro_entry as *const () as usize,
        "Lock.acquire".to_string(),
        vec![lock],
    );
    heap::release_roots(token);
    match coroutine {
        Some(coroutine) => coroutine,
        None => exc::raise_with_message(RUNTIME_ERROR, "could not allocate coroutine"),
    }
}

extern "C" fn lock_acquire_coro_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber argument buffer holds `[self]`.
    let lock = unsafe { *argv };
    let future = lock_acquire_future(lock, TRUE, false);
    if exc::pending() {
        return NONE;
    }
    fiber::await_value(future)
}

extern "C" fn lock_aenter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let lock = unsafe { *argv };
    lock_acquire_future(lock, NONE, true)
}

extern "C" fn lock_aexit_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, exc_type, exc, tb]`.
    let lock = unsafe { *argv };
    let token = heap::root_values(std::slice::from_ref(&lock));
    let out = lock_release_inner(lock);
    let _ = out;
    if exc::pending() {
        heap::release_roots(token);
        return NONE;
    }
    let done = completed_future(lock, LOCK_DONE_NONE, NONE);
    heap::release_roots(token);
    done
}

extern "C" fn lock_release_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    lock_release(unsafe { *argv })
}

extern "C" fn lock_locked_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let lock = unsafe { *argv };
    value::bool_value(value::instance_attr(lock, LOCK_LOCKED) == Some(TRUE))
}

extern "C" fn lock_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let lock = unsafe { *argv };
    let locked = value::instance_attr(lock, LOCK_LOCKED) == Some(TRUE);
    let waiters = value::instance_attr(lock, LOCK_WAITERS)
        .and_then(value::as_list)
        .map_or(0, |items| items.len());
    let mut extra = if locked { "locked".to_string() } else { "unlocked".to_string() };
    if waiters != 0 {
        extra.push_str(&format!(", waiters:{waiters}"));
    }
    value::str_alloc(format!("<Lock [{extra}]>"))
}

// -------------------------------------------------------------------------
// Event
// -------------------------------------------------------------------------

fn event_init_inner(obj: i64) -> i64 {
    let waiters = value::list_new(Vec::new());
    let token = heap::root_values(&[waiters]);
    value::instance_set_attrs_str(
        obj,
        &[
            (EVENT_VALUE, FALSE),
            (EVENT_WAITERS, waiters),
            (EVENT_DONE_TRUE, NONE),
        ],
    );
    heap::release_roots(token);
    NONE
}

fn event_wait_inner(obj: i64) -> i64 {
    if value::instance_attr(obj, EVENT_VALUE) == Some(TRUE) {
        return completed_future(obj, EVENT_DONE_TRUE, TRUE);
    }
    let waiters = ensure_waiters(obj, EVENT_WAITERS);
    let loop_value = current_loop();
    let future = pending_future(loop_value, false);
    if future == NONE || exc::pending() {
        return NONE;
    }
    let future_roots = heap::root_values(std::slice::from_ref(&future));
    let _ = crate::container::list_append(waiters, future);
    heap::release_roots(future_roots);
    future
}

fn event_wait(obj: i64) -> i64 {
    let token = heap::root_values(std::slice::from_ref(&obj));
    let out = event_wait_inner(obj);
    heap::release_roots(token);
    out
}

fn event_set_inner(obj: i64) -> i64 {
    if value::instance_attr(obj, EVENT_VALUE) == Some(TRUE) {
        return NONE;
    }
    value::instance_setattr_str(obj, EVENT_VALUE, TRUE);
    let old = value::instance_attr(obj, EVENT_WAITERS).unwrap_or(NONE);
    if old == NONE {
        return NONE;
    }
    let old_roots = heap::root_values(std::slice::from_ref(&old));
    let snapshot: Vec<i64> = value::as_list(old).map(|items| items.to_vec()).unwrap_or_default();
    if !snapshot.is_empty() {
        let empty = value::list_new(Vec::new());
        let empty_roots = heap::root_values(std::slice::from_ref(&empty));
        value::instance_setattr_str(obj, EVENT_WAITERS, empty);
        heap::release_roots(empty_roots);
        for future in snapshot {
            if super::future::future_state(future) == super::future::FUTURE_PENDING {
                let _ = super::future::future_set_result_internal(future, TRUE);
                if exc::pending() {
                    break;
                }
            }
        }
    }
    heap::release_roots(old_roots);
    NONE
}

fn event_set(obj: i64) -> i64 {
    let token = heap::root_values(std::slice::from_ref(&obj));
    let out = event_set_inner(obj);
    heap::release_roots(token);
    out
}

fn event_clear(obj: i64) -> i64 {
    value::instance_setattr_str(obj, EVENT_VALUE, FALSE);
    NONE
}

extern "C" fn event_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    if value::as_instance(obj).is_none() {
        return NONE;
    }
    let token = heap::root_values(std::slice::from_ref(&obj));
    let out = event_init_inner(obj);
    heap::release_roots(token);
    out
}

extern "C" fn event_wait_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    event_wait(unsafe { *argv })
}

extern "C" fn event_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    event_set(unsafe { *argv })
}

extern "C" fn event_clear_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    event_clear(unsafe { *argv })
}

extern "C" fn event_is_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    value::bool_value(value::instance_attr(obj, EVENT_VALUE) == Some(TRUE))
}

extern "C" fn event_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    let is_set = value::instance_attr(obj, EVENT_VALUE) == Some(TRUE);
    let waiters = value::instance_attr(obj, EVENT_WAITERS)
        .and_then(value::as_list)
        .map_or(0, |items| items.len());
    let mut extra = if is_set { "set".to_string() } else { "unset".to_string() };
    if waiters != 0 {
        extra.push_str(&format!(", waiters:{waiters}"));
    }
    value::str_alloc(format!("<Event [{extra}]>"))
}

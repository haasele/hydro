//! Native `_asyncio._HydroLock` / `_asyncio._HydroEvent` synchronization
//! primitives.
//!
//! The state lives in the instance attributes CPython uses as well; only the
//! completed future a lock hands out again sits in a native field. Native methods return exact `_asyncio.Future` instances for
//! immediate completion and for pending waiters; `Lock.acquire()` returns a
//! coroutine fiber so `asyncio.create_task(lock.acquire())` keeps working.

use std::cell::Cell;

use crate::core::globals;
use crate::exc::{self, RUNTIME_ERROR};
use crate::fiber;
use crate::heap;
use crate::value::{self, FALSE, NONE, TRUE};
use hydro_ir::{MethodKind, ParamKind};

/// Instance attributes that hold the state.
const LOCK_LOCKED: &str = "_locked";
const LOCK_WAITERS: &str = "_waiters";
/// Native field with the completed future of `release`-side awaitables.
const LOCK_DONE_FIELD: usize = 0;

const EVENT_VALUE: &str = "_value";
const EVENT_WAITERS: &str = "_waiters";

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
    let _roots = super::future::StackRootGuard::push(&values);
    let class = value::class_new_full("Lock".to_string(), NONE, methods, Vec::new());
    if class != NONE && !exc::pending() {
        let class_buf = [class];
        let _class_roots = super::future::StackRootGuard::push(&class_buf);
        value::class_reserve_native_fields(class);
        globals::registry_set(LOCK_KEY, class);
        LOCK_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
    }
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
    let _roots = super::future::StackRootGuard::push(&values);
    let class = value::class_new_full("Event".to_string(), NONE, methods, Vec::new());
    if class != NONE && !exc::pending() {
        let class_buf = [class];
        let _class_roots = super::future::StackRootGuard::push(&class_buf);
        globals::registry_set(EVENT_KEY, class);
        EVENT_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
    }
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
pub(super) fn pending_future_new(loop_value: i64) -> i64 {
    let class = super::future::future_class();
    let root_buf = [class, loop_value, NONE];
    let _roots = super::future::StackRootGuard::push(&root_buf);
    let future = value::instance_new(class);
    if future == NONE {
        return NONE;
    }
    _roots.put(2, future);
    let init = super::future::future_init_internal(future, loop_value);
    let _ = init;
    if exc::pending() {
        NONE
    } else {
        future
    }
}

/// Returns the completed future (result `None`) stored on `lock`, creating
/// and storing it on first use (or when the cached future belongs to a
/// different loop).
fn completed_future(lock: i64) -> i64 {
    let loop_value = current_loop();
    if let Some(existing) = value::native_field(lock, LOCK_DONE_FIELD) {
        let (future_loop, state) = super::future::future_state_and_loop(existing);
        if state == super::future::FUTURE_FINISHED
            && (loop_value == NONE || future_loop == loop_value)
        {
            return existing;
        }
    }
    let class = super::future::future_class();
    let root_buf = [lock, class, loop_value, NONE];
    let _roots = super::future::StackRootGuard::push(&root_buf);
    let future = value::instance_new(class);
    if future == NONE {
        return NONE;
    }
    _roots.put(3, future);
    let init = super::future::future_init_internal(future, loop_value);
    let _ = init;
    if exc::pending() {
        return NONE;
    }
    let set = super::future::future_set_result_internal(future, NONE);
    let _ = set;
    if exc::pending() {
        return NONE;
    }
    value::set_native_field(lock, LOCK_DONE_FIELD, future);
    future
}

fn ensure_waiters(obj: i64, key: &str) -> i64 {
    let existing = value::instance_attr(obj, key).unwrap_or(NONE);
    if existing != NONE && value::as_list(existing).is_some() {
        return existing;
    }
    let list = value::list_new(Vec::new());
    let list_buf = [list];
    let _root = super::future::StackRootGuard::push(&list_buf);
    value::instance_setattr_str(obj, key, list);
    list
}

// -------------------------------------------------------------------------
// Lock
// -------------------------------------------------------------------------

fn future_pending(future: i64) -> bool {
    super::future::future_state(future) == super::future::FUTURE_PENDING
}

/// Appends a new pending future to `waiters` and suspends the running
/// coroutine on it, like CPython's
/// `try: await fut finally: self._waiters.remove(fut)`. An error is pending
/// afterwards when the wait was cancelled.
fn wait_in(owner: i64, key: &str) {
    let loop_value = current_loop();
    match value::instance_attr(owner, "_loop").unwrap_or(NONE) {
        NONE => value::instance_setattr_str(owner, "_loop", loop_value),
        bound if bound != loop_value => {
            let owner = value::repr(owner);
            if !exc::pending() {
                exc::raise_with_message(
                    RUNTIME_ERROR,
                    &format!("{owner} is bound to a different event loop"),
                );
            }
            return;
        }
        _ => {}
    }
    let future = pending_future_new(loop_value);
    if future == NONE || exc::pending() {
        return;
    }
    let future_buf = [owner, future];
    let _future_roots = super::future::StackRootGuard::push(&future_buf);
    let _ = crate::container::list_append(ensure_waiters(owner, key), future);
    let _ = fiber::await_value(future);
    if let Some(mut items) = value::instance_attr(owner, key).and_then(value::list_items_mut) {
        if let Some(position) = items.iter().position(|&item| item == future) {
            items.remove(position);
        }
    }
}

/// A coroutine running the native `entry` on `[owner]`.
fn native_coroutine(entry: extern "C" fn(*const i64) -> i64, name: &str, owner: i64) -> i64 {
    let owner_buf = [owner];
    let _root = super::future::StackRootGuard::push(&owner_buf);
    value::fiber_coroutine_new(entry as *const () as usize, name.to_string(), vec![owner])
        .unwrap_or_else(|| exc::raise_with_message(RUNTIME_ERROR, "could not allocate coroutine"))
}

fn lock_init_inner(obj: i64) -> i64 {
    let waiters = value::list_new(Vec::new());
    let waiters_buf = [waiters];
    let _root = super::future::StackRootGuard::push(&waiters_buf);
    value::instance_set_attrs_str(
        obj,
        &[
            (LOCK_LOCKED, FALSE),
            (LOCK_WAITERS, waiters),
        ],
    );
    NONE
}

/// Takes the lock when nobody holds it and nobody is waiting for it.
fn lock_try_acquire(lock: i64) -> bool {
    if value::instance_attr(lock, LOCK_LOCKED) == Some(TRUE) {
        return false;
    }
    let contended = value::as_list(ensure_waiters(lock, LOCK_WAITERS)).is_some_and(|items| {
        items
            .iter()
            .any(|&waiter| super::future::future_state(waiter) != super::future::FUTURE_CANCELLED)
    });
    if !contended {
        value::instance_setattr_str(lock, LOCK_LOCKED, TRUE);
    }
    !contended
}

/// `Lock.acquire`'s body. A release only wakes the first waiter; the lock is
/// taken when the woken coroutine runs. One that is cancelled in between
/// passes the wake-up on, so the lock is never left to a dead waiter.
fn lock_acquire(lock: i64) {
    if lock_try_acquire(lock) {
        return;
    }
    wait_in(lock, LOCK_WAITERS);
    if !exc::pending() {
        value::instance_setattr_str(lock, LOCK_LOCKED, TRUE);
        return;
    }
    if value::instance_attr(lock, LOCK_LOCKED) != Some(TRUE) {
        let error = exc::take_pending_value();
        let error_buf = [lock, error];
        let _roots = super::future::StackRootGuard::push(&error_buf);
        lock_wake_first(lock);
        if exc::pending() {
            exc::clear();
        }
        exc::restore_pending_value(error);
    }
}

fn lock_wake_first(lock: i64) {
    let first = value::instance_attr(lock, LOCK_WAITERS)
        .and_then(value::as_list)
        .and_then(|items| items.first().copied());
    if let Some(future) = first.filter(|&future| future_pending(future)) {
        let _ = super::future::future_set_result_internal(future, TRUE);
    }
}

fn lock_release_inner(lock: i64) -> i64 {
    if value::instance_attr(lock, LOCK_LOCKED) != Some(TRUE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Lock is not acquired.");
    }
    value::instance_setattr_str(lock, LOCK_LOCKED, FALSE);
    lock_wake_first(lock);
    NONE
}

fn lock_release(lock: i64) -> i64 {
    let lock_buf = [lock];
    let _root = super::future::StackRootGuard::push(&lock_buf);
    lock_release_inner(lock)
}

extern "C" fn lock_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    if value::as_instance(obj).is_none() {
        return NONE;
    }
    let obj_buf = [obj];
    let _root = super::future::StackRootGuard::push(&obj_buf);
    lock_init_inner(obj)
}

extern "C" fn lock_acquire_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    native_coroutine(lock_acquire_coro_entry, "Lock.acquire", unsafe { *argv })
}

extern "C" fn lock_acquire_coro_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber argument buffer holds `[self]`.
    lock_acquire(unsafe { *argv });
    if exc::pending() {
        NONE
    } else {
        TRUE
    }
}

extern "C" fn lock_aenter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let lock = unsafe { *argv };
    let lock_buf = [lock];
    let _root = super::future::StackRootGuard::push(&lock_buf);
    if lock_try_acquire(lock) {
        return completed_future(lock);
    }
    native_coroutine(lock_aenter_coro_entry, "Lock.__aenter__", lock)
}

extern "C" fn lock_aenter_coro_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber argument buffer holds `[self]`.
    lock_acquire(unsafe { *argv });
    NONE
}

extern "C" fn lock_aexit_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, exc_type, exc, tb]`.
    let lock = unsafe { *argv };
    let lock_buf = [lock];
    let _root = super::future::StackRootGuard::push(&lock_buf);
    let out = lock_release_inner(lock);
    let _ = out;
    if exc::pending() {
        return NONE;
    }
    completed_future(lock)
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
    let waiters_buf = [waiters];
    let _root = super::future::StackRootGuard::push(&waiters_buf);
    value::instance_set_attrs_str(
        obj,
        &[
            (EVENT_VALUE, FALSE),
            (EVENT_WAITERS, waiters),
        ],
    );
    NONE
}

extern "C" fn event_wait_coro_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber argument buffer holds `[self]`.
    let event = unsafe { *argv };
    if value::instance_attr(event, EVENT_VALUE) != Some(TRUE) {
        wait_in(event, EVENT_WAITERS);
        if exc::pending() {
            return NONE;
        }
    }
    TRUE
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
    let old_buf = [old];
    let _old_root = super::future::StackRootGuard::push(&old_buf);
    let snapshot: Vec<i64> = value::as_list(old).map(|items| items.to_vec()).unwrap_or_default();
    if !snapshot.is_empty() {
        let empty = value::list_new(Vec::new());
        let empty_buf = [empty];
        let _empty_root = super::future::StackRootGuard::push(&empty_buf);
        value::instance_setattr_str(obj, EVENT_WAITERS, empty);
        for future in snapshot {
            if super::future::future_state(future) == super::future::FUTURE_PENDING {
                let _ = super::future::future_set_result_internal(future, TRUE);
                if exc::pending() {
                    break;
                }
            }
        }
    }
    NONE
}

fn event_set(obj: i64) -> i64 {
    let obj_buf = [obj];
    let _root = super::future::StackRootGuard::push(&obj_buf);
    event_set_inner(obj)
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
    let obj_buf = [obj];
    let _root = super::future::StackRootGuard::push(&obj_buf);
    event_init_inner(obj)
}

extern "C" fn event_wait_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    native_coroutine(event_wait_coro_entry, "Event.wait", unsafe { *argv })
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

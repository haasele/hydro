//! Native `_asyncio.Task` and the `_asyncio` task/loop bookkeeping surface.
//!
//! The Task type follows CPython 3.14.9 `Modules/_asynciomodule.c` and
//! `Lib/asyncio/tasks.py`: a Future subclass that drives a coroutine fiber one
//! step at a time and registers itself with the running event loop's callback
//! queue. All state lives in hidden instance attributes (prefixed with `\0`)
//! so the collector traces it through the ordinary attribute table.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use hydro_ir::{MethodKind, ParamKind};

use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, CANCELLED_ERROR, KEYBOARD_INTERRUPT, RUNTIME_ERROR, STOP_ITERATION,
    SYSTEM_EXIT, TYPE_ERROR,
};
use crate::fiber::{self, FiberKind};
use crate::heap;
use crate::iter;
use crate::methods;
use crate::modules;
use crate::ops;
use crate::value::{self, FALSE, NONE, TRUE};

use super::future;

// Hidden Task instance attributes. They are NUL-prefixed so no Python code can
// name or observe them; `value::instance_setattr` stores them in the traced
// attribute table like ordinary attributes.
pub(crate) const TASK_MUST_CANCEL: &str = "\0aio_must_cancel";
pub(crate) const TASK_LOG_DESTROY_PENDING: &str = "\0aio_log_destroy_pending";
pub(crate) const TASK_NUM_CANCELS: &str = "\0aio_num_cancels";
pub(crate) const TASK_FUT_WAITER: &str = "\0aio_fut_waiter";
pub(crate) const TASK_CORO: &str = "\0aio_coro";
pub(crate) const TASK_NAME: &str = "\0aio_name";
pub(crate) const TASK_CONTEXT: &str = "\0aio_context";
const TASK_CALLBACK: &str = "\0aio_callback";
pub(crate) const TASK_STEP_HANDLE: &str = "\0aio_step_handle";
pub(crate) const TASK_REUSABLE_FUTURE: &str = "\0aio_reusable_future";

const TASK_CLASS_KEY: &str = "asyncio._asyncio.Task";
const SCHEDULED_TASKS_KEY: &str = "asyncio._asyncio.scheduled_tasks";
const EAGER_TASKS_KEY: &str = "asyncio._asyncio.eager_tasks";
const ZERO_ARG_SENTINEL_KEY: &str = "asyncio._asyncio.zero_arg_sentinel";
const CURRENT_LOOP_KEY: &str = "asyncio.current_loop";

static TASK_NAME_COUNTER: AtomicU64 = AtomicU64::new(0);

// -------------------------------------------------------------------------
// Thread-local loop/task state
// -------------------------------------------------------------------------

struct TaskThreadState {
    generation: u64,
    running_loop: i64,
    task: i64,
    loop_slot: usize,
    task_slot: usize,
}

thread_local! {
    static STATE: RefCell<Option<TaskThreadState>> = const { RefCell::new(None) };
}

fn state_ensure() {
    let generation = heap::generation();
    STATE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let needs = match &*slot {
            Some(state) => state.generation != generation,
            None => true,
        };
        if needs {
            // Allocate root slots lazily on the first non-`None` value. A
            // cached slot holding `None` can be trimmed by another owner's
            // `remove_persistent_root`, leaving a stale index; keeping no
            // slots while the loop/task is absent avoids that.
            *slot = Some(TaskThreadState {
                generation,
                running_loop: NONE,
                task: NONE,
                loop_slot: usize::MAX,
                task_slot: usize::MAX,
            });
        }
    });
}

const PURE_RUNNING_LOOP_OBJECT_KEY: &str = "asyncio._asyncio.pure_running_loop_object";
const PURE_SET_RUNNING_LOOP_KEY: &str = "asyncio._asyncio.pure_set_running_loop";

fn cached_pure_module_attr(key: &str, module: &str, member: &str) -> Option<i64> {
    if let Some(cached) = globals::registry_get(key) {
        return Some(cached);
    }
    let value = optional_module_attr(module, member)?;
    globals::registry_set(key, value);
    Some(value)
}

/// The statically compiled `asyncio/events.py` helpers call the pure-Python
/// `_set_running_loop`/`_get_running_loop` definitions directly in some
/// cross-module call sites, bypassing the `from _asyncio import ...`
/// rebinding. Keep the native running-loop view in sync with that pristine
/// pure-Python TLS when no native setter has installed a loop.
fn pure_running_loop_state() -> i64 {
    let Some(holder) =
        cached_pure_module_attr(PURE_RUNNING_LOOP_OBJECT_KEY, "asyncio.events", "_running_loop")
    else {
        return NONE;
    };
    let tuple = crate::modules::threading::local_thread_attribute(holder, "loop_pid");
    if exc::pending() {
        exc::clear();
        return NONE;
    }
    tuple
        .and_then(value::as_tuple)
        .and_then(|items| items.first().copied())
        .unwrap_or(NONE)
}

pub(crate) fn running_loop_state() -> i64 {
    state_ensure();
    let native =
        STATE.with(|cell| cell.borrow().as_ref().map_or(NONE, |state| state.running_loop));
    if native != NONE {
        return native;
    }
    pure_running_loop_state()
}

pub(crate) fn set_running_loop_state(loop_obj: i64) {
    state_ensure();
    STATE.with(|cell| {
        if let Some(state) = cell.borrow_mut().as_mut() {
            state.running_loop = loop_obj;
            if loop_obj == NONE {
                if state.loop_slot != usize::MAX {
                    heap::remove_persistent_root(state.loop_slot);
                    state.loop_slot = usize::MAX;
                }
            } else if state.loop_slot == usize::MAX {
                state.loop_slot = heap::add_persistent_root(loop_obj);
            } else {
                heap::set_persistent_root(state.loop_slot, loop_obj);
            }
        }
    });
}

pub(crate) fn running_task_state() -> i64 {
    state_ensure();
    STATE.with(|cell| cell.borrow().as_ref().map_or(NONE, |state| state.task))
}

fn set_running_task_state(task: i64, persistent: bool) {
    state_ensure();
    STATE.with(|cell| {
        if let Some(state) = cell.borrow_mut().as_mut() {
            state.task = task;
            // Internal task steps keep `task` rooted on the caller's scoped
            // root stack for the whole enter/leave span, so they skip the
            // persistent-root lock and add/remove churn. External
            // `_enter_task`/`_swap_current_task` callers do not hold a root
            // past the call, so they manage the persistent slot.
            if !persistent && state.task_slot == usize::MAX {
                return;
            }
            if task == NONE {
                if state.task_slot != usize::MAX {
                    heap::remove_persistent_root(state.task_slot);
                    state.task_slot = usize::MAX;
                }
            } else if state.task_slot == usize::MAX {
                state.task_slot = heap::add_persistent_root(task);
            } else {
                heap::set_persistent_root(state.task_slot, task);
            }
        }
    });
}

// -------------------------------------------------------------------------
// Small helpers
// -------------------------------------------------------------------------

fn param(name: &str, kind: ParamKind, default: Option<i64>) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind,
        default,
    }
}

fn self_parameter() -> value::ParamMeta {
    param("self", ParamKind::Positional, None)
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    param(name, ParamKind::Positional, None)
}

fn optional_positional_parameter(name: &str, default: i64) -> value::ParamMeta {
    param(name, ParamKind::Positional, Some(default))
}

fn pos_only_parameter(name: &str) -> value::ParamMeta {
    param(name, ParamKind::PosOnly, None)
}

fn kw_only_parameter(name: &str, default: i64) -> value::ParamMeta {
    param(name, ParamKind::KwOnly, Some(default))
}

fn attr_or(obj: i64, name: &str, default: i64) -> i64 {
    value::instance_attr(obj, name).unwrap_or(default)
}

fn attr_true(obj: i64, name: &str) -> bool {
    value::instance_attr(obj, name) == Some(TRUE)
}

fn set_attr(obj: i64, name: &str, item: i64) {
    value::instance_setattr_str(obj, name, item);
}

fn int_value(n: i64) -> i64 {
    ops::int_result(n)
}

/// Exception class from `asyncio.exceptions`, importing the pure module lazily
/// just like `_asynciomodule.c` does during module initialisation.
fn asyncio_exception_class(name: &str) -> Option<i64> {
    if let Some(value) = globals::lookup("asyncio.exceptions", name) {
        if value != NONE {
            return Some(value);
        }
    }
    let module_name = value::str_alloc("asyncio.exceptions".to_string());
    let roots = heap::root_values(&[module_name]);
    let module = modules::importlib::call("import_module", &[module_name]);
    if exc::pending() {
        exc::clear();
        heap::release_roots(roots);
        return None;
    }
    heap::push_scoped_root(module);
    let attr = methods::getattr(module, name.as_ptr(), name.len());
    if exc::pending() {
        exc::clear();
        heap::release_roots(roots);
        return None;
    }
    heap::push_scoped_root(attr);
    heap::release_roots(roots);
    (attr != NONE).then_some(attr)
}

fn raise_invalid_state(message: &str) -> i64 {
    if let Some(class) = asyncio_exception_class("InvalidStateError") {
        let roots = heap::root_values(&[class]);
        let message_value = value::str_alloc(message.to_string());
        heap::push_scoped_root(message_value);
        let args = [message_value];
        let instance = crate::builtins::call(class, 1, args.as_ptr());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        heap::push_scoped_root(instance);
        let result = exc::raise_value(instance);
        heap::release_roots(roots);
        result
    } else {
        exc::raise_with_message(RUNTIME_ERROR, message)
    }
}

fn is_cancelled_error_value(error: i64) -> bool {
    if let Some(class) = asyncio_exception_class("CancelledError") {
        if exc::matches_handler_value(error, class) == 1 {
            return true;
        }
        if exc::pending() {
            exc::clear();
        }
    }
    value::exception_data(error).is_some_and(|data| data.tag == CANCELLED_ERROR)
}

fn is_fatal_exception(error: i64) -> bool {
    value::exception_data(error).is_some_and(|data| {
        data.tag == KEYBOARD_INTERRUPT || data.tag == SYSTEM_EXIT
    })
}

fn safe_repr(item: i64) -> String {
    let text = value::repr(item);
    if exc::pending() {
        exc::clear();
    }
    text
}

/// Look up a cache-backed native bound method (`receiver.method`) rooted for
/// the duration of an enclosing scoped-root marker.
fn bound_self_method(receiver: i64, method: &str) -> i64 {
    value::bound_method_new(receiver, method.to_string())
}

/// Bound `__step`/`__wakeup` callback of a Task. Exact Task instances cache
/// the bound method in a hidden traced attribute; subclasses keep dynamic
/// binding so overridden methods stay observable.
/// Schedules a resolved Future's Task wakeup through the Task's cached handle
/// when the callback is that exact Task's bound `__wakeup`.
pub(crate) fn wakeup_callback_task(callback: i64) -> Option<i64> {
    let func = value::as_function(callback)?;
    let receiver = match &func.body {
        value::FunctionBody::BoundMethod { receiver, .. } => *receiver,
        _ => return None,
    };
    if !is_exact_task(receiver) {
        return None;
    }
    let cached_cb = value::instance_attr(receiver, TASK_CALLBACK).unwrap_or(NONE);
    if cached_cb == NONE || !ops::identical(cached_cb, callback) {
        return None;
    }
    Some(receiver)
}

pub(crate) fn try_schedule_cached_wakeup(
    loop_value: i64,
    callback: i64,
    _future_value: i64,
    context: i64,
) -> Option<i64> {
    let receiver = wakeup_callback_task(callback)?;
    super::schedule_cached_wakeup_handle(loop_value, receiver, callback, context)
}

/// Wakes an exact Task for a completed Future owner through its cached
/// wakeup path, without materialising a bound method or callback list.
pub(crate) fn schedule_task_wakeup(loop_value: i64, task: i64, future_value: i64) -> i64 {
    let root_buf = [loop_value, task, future_value, NONE, NONE];
    let _roots = future::StackRootGuard::push(&root_buf);
    if is_exact_task(task) {
        let callback = task_cached_callback(task, "__wakeup");
        _roots.put(3, callback);
        let context = value::instance_attr(task, TASK_CONTEXT).unwrap_or(NONE);
        _roots.put(4, context);
        if let Some(result) =
            super::schedule_cached_wakeup_handle(loop_value, task, callback, context)
        {
            return result;
        }
        return super::schedule_soon(loop_value, callback, future_value, context);
    }
    let callback = methods::getattr(task, b"__wakeup".as_ptr(), b"__wakeup".len());
    if exc::pending() {
        return NONE;
    }
    _roots.put(3, callback);
    super::schedule_soon(loop_value, callback, future_value, NONE)
}

fn task_cached_callback(task: i64, method: &str) -> i64 {
    if is_exact_task(task) {
        if let Some(callback) = value::instance_attr(task, TASK_CALLBACK) {
            if callback != NONE {
                return callback;
            }
        }
        // One native dispatcher drives both `__step` and `__wakeup`, so a
        // Task needs a single cached callable and Handle for its whole life.
        let class = value::instance_class_value(task).unwrap_or(NONE);
        let dispatch = "_hydro_task_dispatch";
        let callback = match value::class_lookup(class, dispatch) {
            Some(value::ClassEntry::Method(MethodKind::Normal, function)) => {
                value::bound_method_snapshot(task, dispatch.to_string(), function)
            }
            _ => bound_self_method(task, method),
        };
        let root_buf = [task, callback];
        let _roots = future::StackRootGuard::push(&root_buf);
        value::instance_setattr_str(task, TASK_CALLBACK, callback);
        callback
    } else {
        bound_self_method(task, method)
    }
}

/// Reuses a completed exact Task's cached `__step` Handle for the first done
/// callback that has no cached wakeup Handle of its own.
///
/// The Handle is appended to the stock loop's `_ready` container by
/// [`super::schedule_cached_task_step`] (which performs the exact-task and
/// loop-capability checks), then rewritten in place as the done callback's
/// Handle. This is only called for an exact Task whose state is no longer
/// pending, so the cached step Handle can never be needed for a future step.
/// Returns `None` without touching the Handle when the loop or Task does not
/// qualify; callers fall back to `schedule_soon`.
pub(crate) fn try_reuse_step_handle_for_done_callback(
    loop_value: i64,
    completed_task: i64,
    callback: i64,
    context: i64,
) -> Option<i64> {
    if context == NONE || !is_exact_task(completed_task) {
        return None;
    }
    let cached = value::instance_attr(completed_task, TASK_STEP_HANDLE).unwrap_or(NONE);
    if cached == NONE {
        return None;
    }
    let scheduled =
        super::schedule_cached_task_step(loop_value, completed_task, callback, context)?;
    if scheduled != cached {
        return Some(NONE);
    }
    let handle_buf = [cached, NONE];
    let _roots = future::StackRootGuard::push(&handle_buf);
    let args = value::tuple_new(vec![completed_task]);
    if args == NONE {
        value::instance_setattr_str(cached, "_cancelled", TRUE);
        let _ = value::instance_remove_attr(completed_task, TASK_STEP_HANDLE);
        return None;
    }
    _roots.put(1, args);
    value::instance_set_attrs_str(
        cached,
        &[
            ("_callback", callback),
            ("_args", args),
            ("_context", context),
            ("_cancelled", FALSE),
            ("_source_traceback", NONE),
            ("_repr", NONE),
        ],
    );
    let _ = value::instance_remove_attr(completed_task, TASK_STEP_HANDLE);
    Some(cached)
}

/// `loop.call_soon(callback, arg, context=context)`.
fn call_soon(loop_obj: i64, callback: i64, arg: i64, context: i64) -> i64 {
    super::schedule_soon(loop_obj, callback, arg, context)
}

/// Optional module attribute; missing names report `AttributeError`, which is
/// cleared because callers fall back to a local rendering.
fn optional_module_attr(module: &str, name: &str) -> Option<i64> {
    let item = modules::module_get_by_name(module, name);
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
        }
        return None;
    }
    (item != NONE).then_some(item)
}

const PURE_CURRENT_TASKS_KEY: &str = "asyncio._asyncio.pure_current_tasks";

thread_local! {
    static PURE_CURRENT_TASKS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
}

fn pure_current_tasks() -> Option<i64> {
    let generation = heap::generation();
    let (cached_generation, cached) = PURE_CURRENT_TASKS_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let dict = cached_pure_module_attr(PURE_CURRENT_TASKS_KEY, "asyncio.tasks", "_current_tasks")?;
    if dict == NONE {
        return None;
    }
    let generation = heap::generation();
    PURE_CURRENT_TASKS_CACHE.with(|cell| cell.set((generation, dict)));
    Some(dict)
}

/// Keep the pristine pure-Python `asyncio.tasks._current_tasks` mapping in
/// sync with the native running-task state: statically linked calls in
/// `asyncio/tasks.py` still read that dict through their source functions.
fn mirror_pure_enter(loop_obj: i64, task: i64) -> bool {
    if let Some(dict) = pure_current_tasks() {
        let root_buf = [dict, loop_obj, task];
        let _root = future::StackRootGuard::push(&root_buf);
        let _ = crate::container::dict_set(dict, loop_obj, task);
        return !exc::pending();
    }
    true
}

fn mirror_pure_leave(loop_obj: i64) -> bool {
    if let Some(dict) = pure_current_tasks() {
        if let Some(mut pairs) = value::dict_pairs_mut(dict) {
            let _ = pairs.remove(loop_obj);
        }
    }
    !exc::pending()
}

fn mirror_pure_swap(loop_obj: i64, task: i64) -> bool {
    if let Some(dict) = pure_current_tasks() {
        if task == NONE {
            if let Some(mut pairs) = value::dict_pairs_mut(dict) {
                let _ = pairs.remove(loop_obj);
            }
        } else {
            let root_buf = [dict, loop_obj, task];
            let _root = future::StackRootGuard::push(&root_buf);
            let _ = crate::container::dict_set(dict, loop_obj, task);
        }
    }
    !exc::pending()
}

// -------------------------------------------------------------------------
// Callable/class construction helpers
// -------------------------------------------------------------------------

fn rooted_native_function(
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let function_value = value::native_function_new("_asyncio", function, usize::MAX);
    value::function_set_signature(function_value, signature);
    value::function_set_full_entry(function_value, entry as *const () as usize);
    heap::add_thread_root(function_value);
    function_value
}

fn native_method(
    name: &str,
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    (
        name.to_string(),
        rooted_native_function(function, entry, signature),
        MethodKind::Normal,
    )
}

fn property_value(
    getter: extern "C" fn(*const i64) -> i64,
    setter: Option<extern "C" fn(*const i64) -> i64>,
) -> i64 {
    let getter_value = rooted_native_function(
        "_asyncio_property_get",
        getter,
        vec![self_parameter()],
    );
    let setter_value = match setter {
        Some(entry) => rooted_native_function(
            "_asyncio_property_set",
            entry,
            vec![self_parameter(), positional_parameter("value")],
        ),
        None => NONE,
    };
    let property = value::property_new(getter_value, setter_value, NONE);
    heap::add_thread_root(property);
    property
}

fn module_function_value(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let key = format!("asyncio._asyncio.fn.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let function_value = rooted_native_function(name, entry, signature);
    globals::registry_set(&key, function_value);
    function_value
}

fn zero_arg_sentinel() -> i64 {
    if let Some(cached) = globals::registry_get(ZERO_ARG_SENTINEL_KEY) {
        return cached;
    }
    let sentinel = value::instance_new(value::object_class());
    globals::registry_set(ZERO_ARG_SENTINEL_KEY, sentinel);
    sentinel
}

fn zero_arg_parameter() -> value::ParamMeta {
    param("\0asyncio_zero_arg", ParamKind::KwOnly, Some(zero_arg_sentinel()))
}

// -------------------------------------------------------------------------
// WeakSet registry (scheduled and eager tasks)
// -------------------------------------------------------------------------

fn weakset_container(key: &str) -> i64 {
    // Prefer the source module's own containers so the pure-Python
    // `all_tasks`/`current_task` implementations observe native Tasks too.
    let pure_member = match key {
        SCHEDULED_TASKS_KEY => Some("_scheduled_tasks"),
        EAGER_TASKS_KEY => Some("_eager_tasks"),
        _ => None,
    };
    if let Some(member) = pure_member {
        if let Some(existing) = globals::registry_get(key) {
            if existing != NONE
                && globals::lookup("asyncio.tasks", member).is_some_and(|pure| pure == existing)
            {
                return existing;
            }
        }
        if let Some(pure) = optional_module_attr("asyncio.tasks", member) {
            globals::registry_set(key, pure);
            return pure;
        }
    }
    if let Some(cached) = globals::registry_get(key) {
        if cached != NONE {
            return cached;
        }
    }
    let mut class = optional_module_attr("weakref", "WeakSet");
    if class.is_none() && !exc::pending() {
        let module_name = value::str_alloc("weakref".to_string());
        let roots = heap::root_values(&[module_name]);
        let _ = modules::importlib::call("import_module", &[module_name]);
        heap::release_roots(roots);
        if exc::pending() {
            exc::clear();
        }
        class = optional_module_attr("weakref", "WeakSet");
    }
    if exc::pending() {
        exc::clear();
    }
    let container = match class {
        Some(class) => {
            let roots = heap::root_values(&[class]);
            let created = crate::builtins::call(class, 0, std::ptr::null());
            if exc::pending() {
                exc::clear();
                let fallback = value::set_new(Vec::new());
                heap::release_roots(roots);
                globals::registry_set(key, fallback);
                return fallback;
            }
            heap::push_scoped_root(created);
            heap::release_roots(roots);
            created
        }
        None => value::set_new(Vec::new()),
    };
    globals::registry_set(key, container);
    container
}

#[derive(Clone, Copy)]
struct WeakSetCacheState {
    generation: u64,
    epoch: u64,
    container: i64,
    add_fn: i64,
    discard_fn: i64,
    /// Exact `weakref.WeakSet` fast-path state: its backing `set` and the
    /// `_remove` callback installed in `__init__`.
    data_set: i64,
    remove_fn: i64,
    attr_version: u64,
    fast: bool,
    pure_loaded: bool,
    resolved: bool,
}

const WEAKSET_EMPTY: WeakSetCacheState = WeakSetCacheState {
    generation: u64::MAX,
    epoch: u64::MAX,
    container: NONE,
    add_fn: NONE,
    discard_fn: NONE,
    data_set: NONE,
    remove_fn: NONE,
    attr_version: u64::MAX,
    fast: false,
    pure_loaded: false,
    resolved: false,
};

thread_local! {
    static SCHEDULED_WEAKSET_CACHE: Cell<WeakSetCacheState> = const { Cell::new(WEAKSET_EMPTY) };
    static EAGER_WEAKSET_CACHE: Cell<WeakSetCacheState> = const { Cell::new(WEAKSET_EMPTY) };
}

fn load_weakset_state(key: &str) -> WeakSetCacheState {
    let generation = heap::generation();
    let state = if key == SCHEDULED_TASKS_KEY {
        SCHEDULED_WEAKSET_CACHE.with(Cell::get)
    } else {
        EAGER_WEAKSET_CACHE.with(Cell::get)
    };
    if state.generation == generation {
        state
    } else {
        WeakSetCacheState {
            generation,
            ..WEAKSET_EMPTY
        }
    }
}

fn store_weakset_state(key: &str, state: WeakSetCacheState) {
    if key == SCHEDULED_TASKS_KEY {
        SCHEDULED_WEAKSET_CACHE.with(|cell| cell.set(state));
    } else {
        EAGER_WEAKSET_CACHE.with(|cell| cell.set(state));
    }
}

fn cached_weakset_state(key: &str) -> WeakSetCacheState {
    let mut state = load_weakset_state(key);
    let member = match key {
        SCHEDULED_TASKS_KEY => Some("_scheduled_tasks"),
        EAGER_TASKS_KEY => Some("_eager_tasks"),
        _ => None,
    };
    let mut changed = false;
    if !state.pure_loaded {
        if let Some(member) = member {
            if let Some(pure) = globals::lookup("asyncio.tasks", member) {
                if pure != NONE {
                    globals::registry_set(key, pure);
                    if state.container != pure {
                        state.container = pure;
                        state.add_fn = NONE;
                        state.discard_fn = NONE;
                        state.data_set = NONE;
                        state.remove_fn = NONE;
                        state.attr_version = u64::MAX;
                        state.fast = false;
                        state.resolved = false;
                    }
                    state.pure_loaded = true;
                    changed = true;
                }
            }
        }
    }
    if state.container == NONE {
        let container = weakset_container(key);
        if state.container != container {
            state.container = container;
            state.add_fn = NONE;
            state.discard_fn = NONE;
            state.data_set = NONE;
            state.remove_fn = NONE;
            state.attr_version = u64::MAX;
            state.fast = false;
            state.resolved = false;
        }
        changed = true;
    }
    let epoch = value::class_epoch();
    let current_attr_version = value::as_instance(state.container)
        .map(|s| s.attrs.generation())
        .unwrap_or(u64::MAX);
    if !state.resolved || state.epoch != epoch || current_attr_version != state.attr_version {
        let class = value::instance_class_value(state.container).unwrap_or(NONE);
        let add_fn = match value::class_lookup(class, "add") {
            Some(value::ClassEntry::Method(MethodKind::Normal, function)) => function,
            _ => NONE,
        };
        let discard_fn = match value::class_lookup(class, "discard") {
            Some(value::ClassEntry::Method(MethodKind::Normal, function)) => function,
            _ => NONE,
        };
        if add_fn != NONE && discard_fn != NONE {
            state.add_fn = add_fn;
            state.discard_fn = discard_fn;
        } else {
            state.add_fn = NONE;
            state.discard_fn = NONE;
        }
        let weakset_class = optional_module_attr("weakref", "WeakSet").unwrap_or(NONE);
        let instance = value::as_instance(state.container);
        let exact_weakset =
            instance.is_some_and(|s| weakset_class != NONE && s.class == weakset_class);
        let data_set = if exact_weakset {
            attr_or(state.container, "data", NONE)
        } else {
            NONE
        };
        let remove_fn = if exact_weakset {
            attr_or(state.container, "_remove", NONE)
        } else {
            NONE
        };
        state.fast = exact_weakset
            && value::set_data(data_set).is_some()
            && value::as_function(remove_fn).is_some();
        if state.fast {
            state.data_set = data_set;
            state.remove_fn = remove_fn;
        } else {
            state.data_set = NONE;
            state.remove_fn = NONE;
        }
        state.attr_version = current_attr_version;
        state.epoch = epoch;
        state.resolved = true;
        changed = true;
    }
    if changed {
        state.generation = heap::generation();
        store_weakset_state(key, state);
    }
    state
}

fn container_add_with_state(state: &WeakSetCacheState, item: i64) -> i64 {
    if state.add_fn != NONE {
        let args = [state.container, item];
        let result = crate::builtins::call(state.add_fn, 2, args.as_ptr());
        if exc::pending() {
            return NONE;
        }
        let _ = result;
        NONE
    } else {
        let result =
            methods::call(state.container, b"add".as_ptr(), b"add".len(), 1, &item as *const i64);
        if exc::pending() {
            NONE
        } else {
            let _ = result;
            NONE
        }
    }
}

fn container_add(key: &str, item: i64) -> i64 {
    let root_buf = [item, NONE, NONE, NONE, NONE];
    let roots = future::StackRootGuard::push(&root_buf);
    let state = cached_weakset_state(key);
    roots.put(1, state.container);
    if state.fast {
        roots.put(2, state.data_set);
        roots.put(3, state.remove_fn);
        let reference = crate::modules::weakref::create_reference(item, state.remove_fn);
        if exc::pending() {
            return NONE;
        }
        roots.put(4, reference);
        let _ = crate::container::set_add(state.data_set, reference);
        if exc::pending() {
            return NONE;
        }
        return NONE;
    }
    container_add_with_state(&state, item)
}

fn container_discard(key: &str, item: i64) -> i64 {
    let root_buf = [item, NONE];
    let _roots = future::StackRootGuard::push(&root_buf);
    let state = cached_weakset_state(key);
    _roots.put(1, state.container);
    if state.fast {
        let _ = crate::container::set_discard_weak_target(state.data_set, item);
        if exc::pending() {
            return NONE;
        }
        return NONE;
    }
    if state.discard_fn != NONE {
        let args = [state.container, item];
        let result = crate::builtins::call(state.discard_fn, 2, args.as_ptr());
        if exc::pending() {
            return NONE;
        }
        let _ = result;
        NONE
    } else {
        let result = methods::call(
            state.container,
            b"discard".as_ptr(),
            b"discard".len(),
            1,
            &item as *const i64,
        );
        if exc::pending() {
            NONE
        } else {
            let _ = result;
            NONE
        }
    }
}

pub(crate) fn register_task_internal(task: i64) -> i64 {
    container_add(SCHEDULED_TASKS_KEY, task)
}

pub(crate) fn unregister_task_internal(task: i64) -> i64 {
    container_discard(SCHEDULED_TASKS_KEY, task)
}

pub(crate) fn register_eager_task_internal(task: i64) -> i64 {
    if is_task_instance(task) {
        container_add(SCHEDULED_TASKS_KEY, task)
    } else {
        container_add(EAGER_TASKS_KEY, task)
    }
}

pub(crate) fn unregister_eager_task_internal(task: i64) -> i64 {
    if is_task_instance(task) {
        container_discard(SCHEDULED_TASKS_KEY, task)
    } else {
        container_discard(EAGER_TASKS_KEY, task)
    }
}

pub(crate) fn task_unregister_if_task(obj: i64) {
    if is_task_instance(obj) {
        let _ = unregister_task_internal(obj);
    }
}

// -------------------------------------------------------------------------
// Class predicates
// -------------------------------------------------------------------------

thread_local! {
    static TASK_CLASS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
}

fn cached_task_class() -> Option<i64> {
    let generation = heap::generation();
    let (cached_generation, cached) = TASK_CLASS_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let class = globals::registry_get(TASK_CLASS_KEY)?;
    if class == NONE {
        return None;
    }
    TASK_CLASS_CACHE.with(|cell| cell.set((generation, class)));
    Some(class)
}

pub(crate) fn task_class_is(class: i64) -> bool {
    cached_task_class().is_some_and(|task_class| {
        value::as_class(class).is_some() && class == task_class
    })
}

pub(crate) fn is_task_instance(obj: i64) -> bool {
    let Some(state) = value::as_instance(obj) else {
        return false;
    };
    let Some(task_class) = cached_task_class() else {
        return false;
    };
    value::is_subclass_of(state.class, task_class)
}

pub(crate) fn is_exact_task(obj: i64) -> bool {
    value::as_instance(obj).is_some_and(|state| {
        cached_task_class().is_some_and(|task_class| state.class == task_class)
    })
}

/// Whether `obj` is the stdlib asyncio.tasks._HydroSleepAwaitable instance
/// accepted by Task.__init__ in addition to true coroutine fibers.
fn is_hydro_sleep_awaitable(obj: i64) -> bool {
    super::is_hydro_sleep_awaitable_subclass(obj)
}

// -------------------------------------------------------------------------
// Running-loop / event-loop helpers
// -------------------------------------------------------------------------

pub(crate) fn get_running_loop_internal() -> i64 {
    let loop_value = running_loop_state();
    if loop_value != NONE {
        return loop_value;
    }
    exc::raise_with_message(RUNTIME_ERROR, "no running event loop")
}

pub(crate) fn _get_running_loop_internal() -> i64 {
    running_loop_state()
}

pub(crate) fn _set_running_loop_internal(loop_obj: i64) -> i64 {
    let root = heap::root_values(&[loop_obj]);
    set_running_loop_state(loop_obj);
    if let Some(setter) =
        cached_pure_module_attr(PURE_SET_RUNNING_LOOP_KEY, "asyncio.events", "_py__set_running_loop")
    {
        let args = [loop_obj];
        let result = crate::builtins::call(setter, 1, args.as_ptr());
        if exc::pending() {
            heap::release_roots(root);
            return NONE;
        }
        let _ = result;
    }
    heap::release_roots(root);
    NONE
}

pub(crate) fn get_event_loop_internal() -> i64 {
    let running = running_loop_state();
    if running != NONE {
        return running;
    }
    let start = heap::root_values(&[]);
    let getter = optional_module_attr("asyncio.events", "_get_event_loop_policy");
    if let Some(getter) = getter {
        heap::push_scoped_root(getter);
        let policy = crate::builtins::call(getter, 0, std::ptr::null());
        if exc::pending() {
            heap::release_roots(start);
            return NONE;
        }
        heap::push_scoped_root(policy);
        let result = methods::call(
            policy,
            b"get_event_loop".as_ptr(),
            b"get_event_loop".len(),
            0,
            std::ptr::null(),
        );
        heap::release_roots(start);
        return result;
    }
    if exc::pending() {
        heap::release_roots(start);
        return NONE;
    }
    // Compatibility fallback for the native loop handle installed by
    // `asyncio.set_event_loop` when the pure-Python package is not loaded.
    if let Some(loop_value) = globals::registry_get(CURRENT_LOOP_KEY) {
        if loop_value != NONE {
            heap::release_roots(start);
            return loop_value;
        }
    }
    heap::release_roots(start);
    exc::raise_with_message(
        RUNTIME_ERROR,
        "There is no current event loop in thread 'MainThread'",
    )
}

fn enter_task_state(loop_obj: i64, task: i64, persistent: bool) -> i64 {
    let root_buf = [loop_obj, task];
    let _root = future::StackRootGuard::push(&root_buf);
    let current_task = running_task_state();
    if current_task != NONE {
        let message = format!(
            "Cannot enter into task {} while another task {} is being executed.",
            safe_repr(task),
            safe_repr(current_task)
        );
        return exc::raise_with_message(RUNTIME_ERROR, &message);
    }
    set_running_task_state(task, persistent);
    if !mirror_pure_enter(loop_obj, task) {
        set_running_task_state(NONE, persistent);
        return NONE;
    }
    NONE
}

pub(crate) fn enter_task_internal(loop_obj: i64, task: i64) -> i64 {
    enter_task_state(loop_obj, task, true)
}

fn leave_task_state(loop_obj: i64, task: i64, persistent: bool) -> i64 {
    let root_buf = [loop_obj, task];
    let _root = future::StackRootGuard::push(&root_buf);
    let current_task = running_task_state();
    if !ops::identical(current_task, task) {
        let message = format!(
            "Invalid attempt to leave task {} while task {} is entered.",
            safe_repr(task),
            if current_task == NONE {
                "None".to_string()
            } else {
                safe_repr(current_task)
            }
        );
        return exc::raise_with_message(RUNTIME_ERROR, &message);
    }
    set_running_task_state(NONE, persistent);
    if !mirror_pure_leave(loop_obj) {
        return NONE;
    }
    NONE
}

pub(crate) fn leave_task_internal(loop_obj: i64, task: i64) -> i64 {
    leave_task_state(loop_obj, task, true)
}

fn swap_current_task_state(loop_obj: i64, task: i64, persistent: bool) -> i64 {
    let previous = running_task_state();
    let root_buf = [loop_obj, task, previous];
    let _root = future::StackRootGuard::push(&root_buf);
    if task == NONE {
        set_running_task_state(NONE, persistent);
    } else {
        set_running_task_state(task, persistent);
    }
    if !mirror_pure_swap(loop_obj, task) {
        set_running_task_state(previous, persistent);
        return NONE;
    }
    previous
}

pub(crate) fn swap_current_task_internal(loop_obj: i64, task: i64) -> i64 {
    swap_current_task_state(loop_obj, task, true)
}

pub(crate) fn current_task_internal(loop_obj: i64) -> i64 {
    let loop_value = if loop_obj == NONE {
        let loop_value = get_running_loop_internal();
        if exc::pending() {
            return NONE;
        }
        loop_value
    } else {
        loop_obj
    };
    if ops::identical(running_loop_state(), loop_value) {
        running_task_state()
    } else {
        NONE
    }
}

pub(crate) fn all_tasks_internal(loop_obj: i64) -> i64 {
    let start = heap::root_values(&[loop_obj]);
    let loop_value = if loop_obj == NONE {
        let loop_value = get_running_loop_internal();
        if exc::pending() {
            heap::release_roots(start);
            return NONE;
        }
        loop_value
    } else {
        loop_obj
    };
    heap::push_scoped_root(loop_value);
    let result = value::set_new(Vec::new());
    heap::push_scoped_root(result);
    for container_key in [EAGER_TASKS_KEY, SCHEDULED_TASKS_KEY] {
        let container = weakset_container(container_key);
        if exc::pending() {
            heap::release_roots(start);
            return NONE;
        }
        heap::push_scoped_root(container);
        let iterator = iter::iter_new(container);
        if exc::pending() {
            heap::release_roots(start);
            return NONE;
        }
        heap::push_scoped_root(iterator);
        loop {
            let mut item = NONE;
            let status = iter::iter_next(iterator, &mut item);
            if exc::pending() {
                heap::release_roots(start);
                return NONE;
            }
            if status == 0 {
                break;
            }
            let item_root = heap::root_values(&[item]);
            let belongs = if is_exact_task(item) {
                let (item_loop, item_state) = future::future_state_and_loop(item);
                item_state == 0 && ops::identical(item_loop, loop_value)
            } else {
                let done = methods::call(item, b"done".as_ptr(), b"done".len(), 0, std::ptr::null());
                if exc::pending() {
                    heap::release_roots(item_root);
                    heap::release_roots(start);
                    return NONE;
                }
                if value::truthy(done) {
                    false
                } else {
                    let item_loop = if future::is_future_instance(item) {
                        future::future_loop_value(item)
                    } else {
                        let get_loop = methods::getattr(item, b"get_loop".as_ptr(), b"get_loop".len());
                        if exc::pending() {
                            if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
                                exc::clear();
                                let attr = methods::getattr(item, b"_loop".as_ptr(), b"_loop".len());
                                if exc::pending() {
                                    heap::release_roots(item_root);
                                    heap::release_roots(start);
                                    return NONE;
                                }
                                attr
                            } else {
                                heap::release_roots(item_root);
                                heap::release_roots(start);
                                return NONE;
                            }
                        } else {
                            let called = crate::builtins::call(get_loop, 0, std::ptr::null());
                            if exc::pending() {
                                heap::release_roots(item_root);
                                heap::release_roots(start);
                                return NONE;
                            }
                            called
                        }
                    };
                    ops::identical(item_loop, loop_value)
                }
            };
            if belongs {
                let added = crate::container::set_add(result, item);
                let _ = added;
                if exc::pending() {
                    heap::release_roots(item_root);
                    heap::release_roots(start);
                    return NONE;
                }
            }
            heap::release_roots(item_root);
        }
    }
    heap::release_roots(start);
    result
}

// -------------------------------------------------------------------------
// Task class
// -------------------------------------------------------------------------

pub(crate) fn task_class() -> i64 {
    if let Some(cached) = cached_task_class() {
        return cached;
    }
    let methods = vec![
        native_method(
            "__init__",
            "_asyncio_task_init",
            task_init_entry,
            vec![
                self_parameter(),
                positional_parameter("coro"),
                kw_only_parameter("loop", NONE),
                kw_only_parameter("name", NONE),
                kw_only_parameter("context", NONE),
                kw_only_parameter("eager_start", FALSE),
            ],
        ),
        native_method(
            "__step",
            "_asyncio_task_step",
            task_step_entry,
            vec![
                self_parameter(),
                optional_positional_parameter("exc", NONE),
            ],
        ),
        native_method(
            "__wakeup",
            "_asyncio_task_wakeup",
            task_wakeup_entry,
            vec![self_parameter(), positional_parameter("future")],
        ),
        native_method(
            "_hydro_task_dispatch",
            "_asyncio_task_dispatch",
            task_dispatch_entry,
            vec![
                self_parameter(),
                optional_positional_parameter("future", NONE),
            ],
        ),
        native_method(
            "_asyncio_eager_step",
            "_asyncio_task_eager_step",
            task_eager_step_entry,
            vec![self_parameter()],
        ),
        native_method(
            "cancel",
            "_asyncio_task_cancel",
            task_cancel_entry,
            vec![
                self_parameter(),
                optional_positional_parameter("msg", NONE),
            ],
        ),
        native_method(
            "cancelling",
            "_asyncio_task_cancelling",
            task_cancelling_entry,
            vec![self_parameter()],
        ),
        native_method(
            "uncancel",
            "_asyncio_task_uncancel",
            task_uncancel_entry,
            vec![self_parameter()],
        ),
        native_method(
            "set_result",
            "_asyncio_task_set_result",
            task_set_result_entry,
            vec![self_parameter(), pos_only_parameter("result")],
        ),
        native_method(
            "set_exception",
            "_asyncio_task_set_exception",
            task_set_exception_entry,
            vec![self_parameter(), pos_only_parameter("exception")],
        ),
        native_method(
            "get_stack",
            "_asyncio_task_get_stack",
            task_get_stack_entry,
            vec![
                self_parameter(),
                kw_only_parameter("limit", NONE),
            ],
        ),
        native_method(
            "print_stack",
            "_asyncio_task_print_stack",
            task_print_stack_entry,
            vec![
                self_parameter(),
                kw_only_parameter("limit", NONE),
                kw_only_parameter("file", NONE),
            ],
        ),
        native_method(
            "get_coro",
            "_asyncio_task_get_coro",
            task_get_coro_entry,
            vec![self_parameter()],
        ),
        native_method(
            "get_context",
            "_asyncio_task_get_context",
            task_get_context_entry,
            vec![self_parameter()],
        ),
        native_method(
            "get_name",
            "_asyncio_task_get_name",
            task_get_name_entry,
            vec![self_parameter()],
        ),
        native_method(
            "set_name",
            "_asyncio_task_set_name",
            task_set_name_entry,
            vec![self_parameter(), pos_only_parameter("value")],
        ),
        native_method(
            "__repr__",
            "_asyncio_task_repr",
            task_repr_entry,
            vec![self_parameter()],
        ),
        native_method(
            "__del__",
            "_asyncio_task_del",
            task_del_entry,
            vec![self_parameter()],
        ),
        (
            "__class_getitem__".to_string(),
            rooted_native_function(
                "_asyncio_task_class_getitem",
                task_class_getitem_entry,
                vec![self_parameter(), positional_parameter("item")],
            ),
            MethodKind::Classmethod,
        ),
    ];
    let attrs = vec![
        (
            "__module__".to_string(),
            {
                let module_name = value::str_alloc("_asyncio".to_string());
                heap::add_thread_root(module_name);
                module_name
            },
        ),
        (
            "_log_destroy_pending".to_string(),
            property_value(
                task_log_destroy_pending_get_entry,
                Some(task_log_destroy_pending_set_entry),
            ),
        ),
        (
            "_must_cancel".to_string(),
            property_value(task_must_cancel_get_entry, None),
        ),
        ("_coro".to_string(), property_value(task_coro_get_entry, None)),
        (
            "_fut_waiter".to_string(),
            property_value(task_fut_waiter_get_entry, None),
        ),
    ];
    let base = future::future_class();
    let class = value::class_new_full("Task".to_string(), base, methods, attrs);
    heap::add_thread_root(class);
    globals::registry_set(TASK_CLASS_KEY, class);
    TASK_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
    class
}

// -------------------------------------------------------------------------
// Task __init__ and eager start
// -------------------------------------------------------------------------

extern "C" fn task_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, coro, loop, name, context, eager_start]`.
    let (task, coro, loop_arg, name_arg, context_arg, eager_start) = unsafe {
        (
            *argv,
            *argv.add(1),
            *argv.add(2),
            *argv.add(3),
            *argv.add(4),
            *argv.add(5),
        )
    };
    task_init_impl(task, coro, loop_arg, name_arg, context_arg, eager_start)
}

fn task_init_impl(
    task: i64,
    coro: i64,
    loop_arg: i64,
    name_arg: i64,
    context_arg: i64,
    eager_start: i64,
) -> i64 {
    let mut slots = [NONE; 8];
    slots[0] = task;
    slots[1] = coro;
    slots[2] = loop_arg;
    slots[3] = name_arg;
    slots[4] = context_arg;
    let _roots = future::StackRootGuard::push(&slots);
    // A second `__init__` starts from a clean task; a first one stores only
    // the non-default fields below (absent reads as `False`/`0`/`None`).
    if value::instance_has_reserved_attrs(task) {
        for name in [
            TASK_MUST_CANCEL,
            TASK_LOG_DESTROY_PENDING,
            TASK_NUM_CANCELS,
            TASK_FUT_WAITER,
            TASK_CORO,
            TASK_CONTEXT,
            TASK_NAME,
            TASK_CALLBACK,
            TASK_STEP_HANDLE,
            TASK_REUSABLE_FUTURE,
        ] {
            value::instance_remove_attr(task, name);
        }
    }
    let loop_value = if loop_arg == NONE {
        let resolved = get_event_loop_internal();
        if exc::pending() {
            return NONE;
        }
        resolved
    } else {
        loop_arg
    };
    _roots.put(2, loop_value);
    let init = future::future_init_internal(task, loop_value);
    let _ = init;
    if exc::pending() {
        return NONE;
    }
    // Reset task-specific fields before validation, so a partly initialized
    // Task never logs a pending-destroy warning.
    let is_coroutine = if fiber::kind(coro) == Some(FiberKind::Coroutine) {
        true
    } else {
        let result = modules::inspect::call("iscoroutine", &[coro]);
        if exc::pending() {
            return NONE;
        }
        value::truthy(result)
            || is_hydro_sleep_awaitable(coro)
            || super::stream_await::is_stream_awaitable_subclass(coro)
    };
    if !is_coroutine {
        let message = format!("a coroutine was expected, got {}", value::repr(coro));
        if exc::pending() {
            exc::clear();
        }
        set_attr(task, TASK_LOG_DESTROY_PENDING, FALSE);
        return exc::raise_with_message(TYPE_ERROR, &message);
    }

    let context_value = if context_arg == NONE {
        let context = crate::modules::contextvars::copy_context_internal();
        if exc::pending() {
            return NONE;
        }
        context
    } else {
        context_arg
    };
    _roots.put(5, context_value);

    let name_value = if name_arg == NONE {
        let counter = TASK_NAME_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
        int_value(counter as i64)
    } else if value::plain_str_data(name_arg).is_some() {
        name_arg
    } else {
        let text = value::to_string(name_arg);
        if exc::pending() {
            return NONE;
        }
        value::str_alloc(text)
    };
    _roots.put(6, name_value);
    value::instance_set_attrs_str(
        task,
        &[
            (TASK_CONTEXT, context_value),
            (TASK_LOG_DESTROY_PENDING, TRUE),
            (TASK_CORO, coro),
            (TASK_NAME, name_value),
        ],
    );

    if value::truthy(eager_start) && loop_value != NONE {
        let running = methods::call(
            loop_value,
            b"is_running".as_ptr(),
            b"is_running".len(),
            0,
            std::ptr::null(),
        );
        if exc::pending() {
            return NONE;
        }
        if value::truthy(running) {
            return task_eager_start(task);
        }
    }

    let scheduled = task_call_step_soon_with(task, NONE, loop_value, context_value);
    if exc::pending() {
        return NONE;
    }
    let _ = scheduled;
    register_task_internal(task);
    NONE
}

fn task_call_step_soon_with(task: i64, arg: i64, loop_value: i64, context: i64) -> i64 {
    if loop_value == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "uninitialized Task object");
    }
    let callback = if arg == NONE {
        task_cached_callback(task, "__step")
    } else {
        // An exception is delivered as the positional `__step` argument; keep
        // the zero-argument dispatcher exclusively for step/wakeup turns.
        bound_self_method(task, "__step")
    };
    let callback_buf = [task, callback];
    let _callback_roots = future::StackRootGuard::push(&callback_buf);
    if arg == NONE {
        if let Some(result) =
            super::schedule_cached_task_step(loop_value, task, callback, context)
        {
            return result;
        }
        super::schedule_soon_empty(loop_value, callback, context)
    } else {
        call_soon(loop_value, callback, arg, context)
    }
}

fn task_call_step_soon(task: i64, arg: i64) -> i64 {
    let mut out = [None, None];
    value::instance_get_attrs(task, &[future::FUT_LOOP, TASK_CONTEXT], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    let context = out[1].unwrap_or(NONE);
    task_call_step_soon_with(task, arg, loop_value, context)
}

fn task_eager_start(task: i64) -> i64 {
    let mut out = [None, None];
    value::instance_get_attrs(task, &[future::FUT_LOOP, TASK_CONTEXT], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    let start = heap::root_values(&[task, loop_value]);
    let previous = swap_current_task_state(loop_value, task, false);
    if exc::pending() {
        heap::release_roots(start);
        return NONE;
    }
    heap::push_scoped_root(previous);
    let _ = register_eager_task_internal(task);
    if exc::pending() {
        let _ = swap_current_task_state(loop_value, previous, false);
        if exc::pending() {
            exc::clear();
        }
        heap::release_roots(start);
        return NONE;
    }
    let callback = bound_self_method(task, "_asyncio_eager_step");
    let callback_buf = [task, callback];
    let _callback_roots = future::StackRootGuard::push(&callback_buf);
    let context = out[1].unwrap_or(NONE);
    let outcome = if context != NONE {
        let args = [callback];
        methods::call(
            context,
            b"run".as_ptr(),
            b"run".len(),
            1,
            args.as_ptr(),
        )
    } else {
        crate::builtins::call(callback, 0, std::ptr::null())
    };
    let failed = exc::pending();
    let pending_exception = if failed {
        let exception = exc::take_pending_value();
        heap::push_scoped_root(exception);
        Some(exception)
    } else {
        None
    };
    let _ = outcome;
    let swapped = swap_current_task_state(loop_value, previous, false);
    let _ = swapped;
    if exc::pending() {
        exc::clear();
    }
    if future::future_state(task) != 0 {
        set_attr(task, TASK_CORO, NONE);
        let _ = unregister_eager_task_internal(task);
    }
    if let Some(exception) = pending_exception {
        exc::restore_pending_value(exception);
    }
    heap::release_roots(start);
    NONE
}

// -------------------------------------------------------------------------
// Task stepping
// -------------------------------------------------------------------------

extern "C" fn task_step_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, exc]`.
    let (task, exc_value) = unsafe { (*argv, *argv.add(1)) };
    task_step_public(task, exc_value)
}

extern "C" fn task_eager_step_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    task_step_impl(task, NONE)
}

fn task_step_attrs(task: i64) -> [Option<i64>; 6] {
    let mut attrs = [None, None, None, None, None, None];
    value::instance_get_attrs(
        task,
        &[
            future::FUT_LOOP,
            future::FUT_STATE,
            TASK_MUST_CANCEL,
            TASK_FUT_WAITER,
            TASK_CORO,
            TASK_CONTEXT,
        ],
        &mut attrs,
    );
    attrs
}

fn task_step_public(task: i64, exc_value: i64) -> i64 {
    let start = heap::root_values(&[task, exc_value]);
    let attrs = task_step_attrs(task);
    let loop_value = attrs[0].unwrap_or(NONE);
    let state = if loop_value == NONE {
        -1
    } else {
        attrs[1]
            .and_then(value::as_integer)
            .unwrap_or(future::FUTURE_PENDING)
    };
    if state != 0 {
        let exc_repr = if exc_value == NONE {
            "None".to_string()
        } else {
            safe_repr(exc_value)
        };
        let message = format!(
            "__step(): already done: {} {}",
            safe_repr(task),
            exc_repr
        );
        let result = raise_invalid_state(&message);
        heap::release_roots(start);
        return result;
    }
    let entered = enter_task_state(loop_value, task, false);
    let _ = entered;
    if exc::pending() {
        heap::release_roots(start);
        return NONE;
    }
    let result = task_step_impl_inner(task, exc_value, attrs);
    if exc::pending() {
        let original = exc::take_pending_value();
        let orig_buf = [original];
        let _orig_root = future::StackRootGuard::push(&orig_buf);
        let _ = leave_task_state(loop_value, task, false);
        if exc::pending() {
            exc::clear();
        }
        exc::restore_pending_value(original);
        heap::release_roots(start);
        return NONE;
    }
    let left = leave_task_state(loop_value, task, false);
    let _ = left;
    heap::release_roots(start);
    if exc::pending() {
        NONE
    } else {
        result
    }
}

fn task_step_impl(task: i64, exc_value: i64) -> i64 {
    let start = heap::root_values(&[task, exc_value]);
    let attrs = task_step_attrs(task);
    let result = task_step_impl_inner(task, exc_value, attrs);
    heap::release_roots(start);
    result
}

fn task_step_impl_inner(task: i64, exc_value: i64, attrs: [Option<i64>; 6]) -> i64 {
    let loop_value = attrs[0].unwrap_or(NONE);
    let state = if loop_value == NONE {
        -1
    } else {
        attrs[1]
            .and_then(value::as_integer)
            .unwrap_or(future::FUTURE_PENDING)
    };
    if state != 0 {
        let exc_repr = if exc_value == NONE {
            "None".to_string()
        } else {
            safe_repr(exc_value)
        };
        let message = format!(
            "__step(): already done: {} {}",
            safe_repr(task),
            exc_repr
        );
        return raise_invalid_state(&message);
    }

    let mut exc_value = exc_value;
    let must_cancel = attrs[2] == Some(TRUE);
    let waiter_dirty = attrs[3].is_some_and(|item| item != NONE);
    let coro = attrs[4].unwrap_or(NONE);
    let context = attrs[5].unwrap_or(NONE);
    if must_cancel {
        let already_cancelled =
            exc_value != NONE && is_cancelled_error_value(exc_value);
        if !already_cancelled {
            let new_exception = future::future_make_cancelled_error_internal(task);
            if exc::pending() {
                return NONE;
            }
            heap::push_scoped_root(new_exception);
            exc_value = new_exception;
        }
        if waiter_dirty {
            value::instance_set_attrs_str(
                task,
                &[(TASK_MUST_CANCEL, FALSE), (TASK_FUT_WAITER, NONE)],
            );
        } else {
            set_attr(task, TASK_MUST_CANCEL, FALSE);
        }
    } else if waiter_dirty {
        set_attr(task, TASK_FUT_WAITER, NONE);
    }

    if coro == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "uninitialized Task object");
    }
    heap::push_scoped_root(coro);

    let is_coroutine = fiber::kind(coro) == Some(FiberKind::Coroutine);
    let step_result = if is_coroutine {
        match fiber::resume_coroutine_step(coro, exc_value) {
            fiber::CoroutineStep::Yielded(item) => {
                return task_step_handle_result(task, item, loop_value, context);
            }
            fiber::CoroutineStep::Finished(item) => {
                return finish_task_result(task, item);
            }
            fiber::CoroutineStep::Raised => NONE,
        }
    } else if exc_value == NONE {
        let args = [NONE];
        methods::call(
            coro,
            b"send".as_ptr(),
            b"send".len(),
            1,
            args.as_ptr(),
        )
    } else {
        let args = [exc_value];
        methods::call(
            coro,
            b"throw".as_ptr(),
            b"throw".len(),
            1,
            args.as_ptr(),
        )
    };

    if is_coroutine || exc::pending() {
        if exc::pending() {
            let tag = exc::pending_tag();
            if tag == i64::from(STOP_ITERATION) {
                let stop = exc::take_pending_value();
                heap::push_scoped_root(stop);
                let result_value = exc::exception_attr(stop, "value").unwrap_or(NONE);
                return finish_task_result(task, result_value);
            }
            let error = exc::take_pending_value();
            heap::push_scoped_root(error);
            if is_cancelled_error_value(error) {
                value::instance_setattr_str(task, future::FUT_CANCELLED_EXC, error);
                let outcome = future::future_cancel_internal(task, NONE);
                return if exc::pending() { NONE } else { outcome };
            }
            let outcome = future::future_set_exception_internal(task, error);
            if exc::pending() {
                return NONE;
            }
            if is_fatal_exception(error) {
                return exc::raise_value_unchained(error);
            }
            return outcome;
        }
        return NONE;
    }

    task_step_handle_result(task, step_result, loop_value, context)
}

fn finish_task_result(task: i64, result_value: i64) -> i64 {
    let root_buf = [result_value];
    let _roots = future::StackRootGuard::push(&root_buf);
    let outcome = if attr_true(task, TASK_MUST_CANCEL) {
        set_attr(task, TASK_MUST_CANCEL, FALSE);
        let msg = future::future_cancel_message(task);
        future::future_cancel_internal(task, msg)
    } else {
        future::future_set_result_internal(task, result_value)
    };
    if exc::pending() {
        NONE
    } else {
        outcome
    }
}

fn task_step_handle_result(
    task: i64,
    result: i64,
    task_loop: i64,
    context: i64,
) -> i64 {
    let root_buf = [task, result];
    let _roots = future::StackRootGuard::push(&root_buf);
    task_step_handle_result_inner(task, result, task_loop, context)
}

fn task_step_handle_result_inner(
    task: i64,
    result: i64,
    task_loop: i64,
    context: i64,
) -> i64 {
    if ops::identical(result, task) {
        let message = format!("Task cannot await on itself: {}", safe_repr(task));
        return task_set_error_soon(task, &message);
    }
    if future::is_exact_future(result) || is_exact_task(result) {
        let (future_loop, blocking) = future::future_loop_and_blocking(result);
        if !ops::identical(future_loop, task_loop) {
            let message = format!(
                "Task {} got Future {} attached to a different loop",
                safe_repr(task),
                safe_repr(result)
            );
            return task_set_error_soon(task, &message);
        }
        if !blocking {
            let message = format!(
                "yield was used instead of yield from in task {} with {}",
                safe_repr(task),
                safe_repr(result)
            );
            return task_set_error_soon(task, &message);
        }
        let added = future::future_awaited_by_add_internal(result, task);
        if exc::pending() {
            return NONE;
        }
        let _ = added;
        value::instance_setattr_str(result, future::FUT_BLOCKING, FALSE);
        let attached = future::future_add_task_waiter_internal(result, task);
        if exc::pending() {
            return NONE;
        }
        if attached != TRUE {
            let wakeup = task_cached_callback(task, "__wakeup");
            let wakeup_buf = [task, wakeup];
            let _wakeup_roots = future::StackRootGuard::push(&wakeup_buf);
            let callback = future::future_add_done_callback_internal(result, wakeup, context);
            if exc::pending() {
                return NONE;
            }
            let _ = callback;
        }
        set_attr(task, TASK_FUT_WAITER, result);
        return maybe_cancel_waiter(task, result);
    }
    if result == NONE {
        return task_call_step_soon_with(task, NONE, task_loop, context);
    }

    let attr = methods::getattr(
        result,
        b"_asyncio_future_blocking".as_ptr(),
        b"_asyncio_future_blocking".len(),
    );
    let blocking_present = if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            false
        } else {
            return NONE;
        }
    } else {
        attr != NONE
    };
    if blocking_present {
        let blocking = value::truthy(attr);
        let future_loop = get_future_loop_value(result);
        if exc::pending() {
            return NONE;
        }
        if !ops::identical(future_loop, task_loop) {
            let message = format!(
                "Task {} got Future {} attached to a different loop",
                safe_repr(task),
                safe_repr(result)
            );
            return task_set_error_soon(task, &message);
        }
        if !blocking {
            let message = format!(
                "yield was used instead of yield from in task {} with {}",
                safe_repr(task),
                safe_repr(result)
            );
            return task_set_error_soon(task, &message);
        }
        if future::is_future_instance(result) {
            let added = future::future_awaited_by_add_internal(result, task);
            if exc::pending() {
                return NONE;
            }
            let _ = added;
        }
        let _ = methods::setattr(
            result,
            b"_asyncio_future_blocking".as_ptr(),
            b"_asyncio_future_blocking".len(),
            FALSE,
        );
        if exc::pending() {
            return NONE;
        }
        let wakeup = task_cached_callback(task, "__wakeup");
        let wakeup_buf = [task, wakeup];
        let _wakeup_roots = future::StackRootGuard::push(&wakeup_buf);
        let kw_name = super::context_keyword_value();
        let args = [wakeup];
        let keyword = [kw_name, context];
        let _ = methods::call_kw(
            result,
            b"add_done_callback".as_ptr(),
            b"add_done_callback".len(),
            1,
            args.as_ptr(),
            1,
            keyword.as_ptr(),
        );
        if exc::pending() {
            return NONE;
        }
        set_attr(task, TASK_FUT_WAITER, result);
        return maybe_cancel_waiter(task, result);
    }

    if fiber::kind(result) == Some(FiberKind::Generator) {
        let message = format!(
            "yield was used instead of yield from for generator in task {} with {}",
            safe_repr(task),
            safe_repr(result)
        );
        return task_set_error_soon(task, &message);
    }
    let message = format!("Task got bad yield: {}", safe_repr(result));
    task_set_error_soon(task, &message)
}

fn maybe_cancel_waiter(task: i64, waiter: i64) -> i64 {
    if !attr_true(task, TASK_MUST_CANCEL) {
        return NONE;
    }
    let msg = future::future_cancel_message(task);
    let args = [msg];
    let cancelled = methods::call(
        waiter,
        b"cancel".as_ptr(),
        b"cancel".len(),
        1,
        args.as_ptr(),
    );
    if exc::pending() {
        return NONE;
    }
    if value::truthy(cancelled) {
        set_attr(task, TASK_MUST_CANCEL, FALSE);
    }
    NONE
}

fn task_set_error_soon(task: i64, message: &str) -> i64 {
    let root_buf = [NONE, NONE];
    let _roots = future::StackRootGuard::push(&root_buf);
    let text = value::str_alloc(message.to_string());
    _roots.put(0, text);
    let args = [text];
    let error = exc::exception_value_from_call(RUNTIME_ERROR, &args, &[]);
    if exc::pending() {
        return NONE;
    }
    _roots.put(1, error);
    task_call_step_soon(task, error)
}

fn get_future_loop_value(obj: i64) -> i64 {
    if future::is_exact_future(obj) || is_exact_task(obj) {
        return future::future_loop_value(obj);
    }
    let get_loop = methods::getattr(obj, b"get_loop".as_ptr(), b"get_loop".len());
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            let attr = methods::getattr(obj, b"_loop".as_ptr(), b"_loop".len());
            if exc::pending() {
                return NONE;
            }
            return attr;
        }
        return NONE;
    }
    let root_buf = [get_loop];
    let _roots = future::StackRootGuard::push(&root_buf);
    crate::builtins::call(get_loop, 0, std::ptr::null())
}

// -------------------------------------------------------------------------
// Task.__wakeup
// -------------------------------------------------------------------------

extern "C" fn task_wakeup_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, future]`.
    let (task, future_obj) = unsafe { (*argv, *argv.add(1)) };
    task_wakeup_impl(task, future_obj)
}

extern "C" fn task_dispatch_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, future=None]`.
    let (task, future_obj) = unsafe { (*argv, *argv.add(1)) };
    dispatch_task(task, future_obj)
}

/// Shared native dispatcher behind a Task's cached zero-argument callback:
/// routes an active `_fut_waiter` to the wakeup path and all other turns to
/// the normal step path. Also called directly by the native ready-batch runner
/// to bypass bound-method dispatch for exact Task handles.
pub(crate) fn dispatch_task(task: i64, future_obj: i64) -> i64 {
    if future_obj != NONE {
        return task_wakeup_impl(task, future_obj);
    }
    let waiter = value::instance_attr(task, TASK_FUT_WAITER).unwrap_or(NONE);
    if waiter != NONE {
        task_wakeup_impl(task, waiter)
    } else {
        task_step_public(task, NONE)
    }
}

fn task_wakeup_impl(task: i64, future_obj: i64) -> i64 {
    let exception = {
        let root_buf = [task, future_obj];
        let _roots = future::StackRootGuard::push(&root_buf);
        if future::is_future_instance(future_obj) {
            let discarded = future::future_awaited_by_discard_internal(future_obj, task);
            if exc::pending() {
                return NONE;
            }
            let _ = discarded;
        }
        let fast = future::is_exact_future(future_obj) || is_exact_task(future_obj);
        if fast {
            let _ = future::future_get_result_internal(future_obj);
        } else {
            let _ = methods::call(
                future_obj,
                b"result".as_ptr(),
                b"result".len(),
                0,
                std::ptr::null(),
            );
        }
        if exc::pending() {
            Some(exc::take_pending_value())
        } else {
            None
        }
    };
    if let Some(exception) = exception {
        task_step_public(task, exception)
    } else {
        task_step_public(task, NONE)
    }
}

// -------------------------------------------------------------------------
// Task.cancel / cancelling / uncancel
// -------------------------------------------------------------------------

extern "C" fn task_cancel_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, msg]`.
    let (task, msg) = unsafe { (*argv, *argv.add(1)) };
    task_cancel_impl(task, msg)
}

fn task_cancel_impl(task: i64, msg: i64) -> i64 {
    let root_buf = [task, msg];
    let _roots = future::StackRootGuard::push(&root_buf);
    let _ = future::future_log_traceback_set(task, FALSE);
    let mut out = [None, None, None, None];
    value::instance_get_attrs(
        task,
        &[
            future::FUT_LOOP,
            future::FUT_STATE,
            TASK_NUM_CANCELS,
            TASK_FUT_WAITER,
        ],
        &mut out,
    );
    let loop_value = out[0].unwrap_or(NONE);
    let state = if loop_value == NONE {
        -1
    } else {
        out[1]
            .and_then(value::as_integer)
            .unwrap_or(future::FUTURE_PENDING)
    };
    if state != 0 {
        return FALSE;
    }
    let count = out[2]
        .and_then(value::as_integer)
        .unwrap_or(0)
        .saturating_add(1);
    set_attr(task, TASK_NUM_CANCELS, int_value(count));
    let waiter = out[3].unwrap_or(NONE);
    if waiter != NONE {
        let args = [msg];
        let cancelled = methods::call(
            waiter,
            b"cancel".as_ptr(),
            b"cancel".len(),
            1,
            args.as_ptr(),
        );
        if exc::pending() {
            return NONE;
        }
        if value::truthy(cancelled) {
            return TRUE;
        }
    }
    value::instance_set_attrs_str(
        task,
        &[
            (TASK_MUST_CANCEL, TRUE),
            (future::FUT_CANCEL_MSG, msg),
        ],
    );
    if exc::pending() {
        NONE
    } else {
        TRUE
    }
}

extern "C" fn task_cancelling_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    let count = value::instance_attr(task, TASK_NUM_CANCELS)
        .and_then(value::as_integer)
        .unwrap_or(0);
    int_value(count)
}

extern "C" fn task_uncancel_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    let mut count = value::instance_attr(task, TASK_NUM_CANCELS)
        .and_then(value::as_integer)
        .unwrap_or(0);
    if count > 0 && count - 1 == 0 {
        value::instance_set_attrs_str(
            task,
            &[
                (TASK_MUST_CANCEL, FALSE),
                (TASK_NUM_CANCELS, int_value(0)),
            ],
        );
        return int_value(0);
    }
    if count > 0 {
        count -= 1;
    }
    set_attr(task, TASK_NUM_CANCELS, int_value(count));
    int_value(count)
}

// -------------------------------------------------------------------------
// Task result/exception setters, introspection, repr and finalizer
// -------------------------------------------------------------------------

extern "C" fn task_set_result_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, result]`.
    let _ = unsafe { (*argv, *argv.add(1)) };
    exc::raise_with_message(RUNTIME_ERROR, "Task does not support set_result operation")
}

extern "C" fn task_set_exception_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, exception]`.
    let _ = unsafe { (*argv, *argv.add(1)) };
    exc::raise_with_message(RUNTIME_ERROR, "Task does not support set_exception operation")
}

extern "C" fn task_get_stack_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, limit]`.
    let (task, limit) = unsafe { (*argv, *argv.add(1)) };
    task_delegate(stack_name(), task, limit, NONE)
}

extern "C" fn task_print_stack_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, limit, file]`.
    let (task, limit, file) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    task_delegate(print_stack_name(), task, limit, file)
}

fn stack_name() -> &'static str {
    "_task_get_stack"
}

fn print_stack_name() -> &'static str {
    "_task_print_stack"
}

fn task_delegate(name: &'static str, task: i64, limit: i64, file: i64) -> i64 {
    let root_buf = [task, limit, file, NONE];
    let _root = future::StackRootGuard::push(&root_buf);
    let function = modules::module_get_by_name("asyncio.base_tasks", name);
    _root.put(3, function);
    if exc::pending() {
        return NONE;
    }
    let args = [task, limit, file];
    let argc = if name == stack_name() { 2 } else { 3 };
    crate::builtins::call(function, argc, args.as_ptr())
}

extern "C" fn task_get_coro_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    attr_or(task, TASK_CORO, NONE)
}

extern "C" fn task_get_context_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    attr_or(task, TASK_CONTEXT, NONE)
}

extern "C" fn task_get_name_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    task_get_name_impl(task)
}

fn task_get_name_impl(task: i64) -> i64 {
    let root_buf = [task, NONE];
    let _root = future::StackRootGuard::push(&root_buf);
    let stored = attr_or(task, TASK_NAME, NONE);
    if stored == NONE {
        return NONE;
    }
    if value::is_int(stored) {
        let counter = value::as_integer(stored).unwrap_or(0);
        let name = value::str_alloc(format!("Task-{counter}"));
        _root.put(1, name);
        set_attr(task, TASK_NAME, name);
        return name;
    }
    stored
}

extern "C" fn task_set_name_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, value]`.
    let (task, item) = unsafe { (*argv, *argv.add(1)) };
    task_set_name_impl(task, item)
}

fn task_set_name_impl(task: i64, item: i64) -> i64 {
    let root_buf = [task, item, NONE];
    let _root = future::StackRootGuard::push(&root_buf);
    let name = if value::plain_str_data(item).is_some() {
        item
    } else {
        let text = value::to_string(item);
        if exc::pending() {
            return NONE;
        }
        let name = value::str_alloc(text);
        _root.put(2, name);
        name
    };
    set_attr(task, TASK_NAME, name);
    NONE
}

extern "C" fn task_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    task_repr_impl(task)
}

fn task_repr_impl(task: i64) -> i64 {
    let root_buf = [task, NONE];
    let _root = future::StackRootGuard::push(&root_buf);
    let function = modules::module_get_by_name("asyncio.base_tasks", "_task_repr");
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            return task_repr_fallback(task);
        }
        return NONE;
    }
    if function != NONE {
        _root.put(1, function);
        let args = [task];
        return crate::builtins::call(function, 1, args.as_ptr());
    }
    task_repr_fallback(task)
}

fn task_repr_fallback(task: i64) -> i64 {
    let state = future::future_state(task);
    if state < 0 {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    let class = value::instance_class_value(task)
        .and_then(value::class_display_name)
        .unwrap_or("Task");
    let state_name = match state {
        0 => "pending",
        1 => "cancelled",
        _ => "finished",
    };
    value::str_alloc(format!("<{class} {state_name}>"))
}

/// Whether `__del__` of the native `Future` or `Task` class would do nothing
/// for `instance`: it only reports a lost exception or a task destroyed while
/// pending. Such an object is swept like one without a finalizer.
pub(crate) fn finalizer_is_idle(method: i64, instance: i64) -> bool {
    let entry = value::function_full_entry(method);
    let is_task = entry == task_del_entry as *const () as usize;
    if !is_task && entry != future::future_del_entry as *const () as usize {
        return false;
    }
    let mut out = [None, None, None];
    value::instance_get_attrs(
        instance,
        &[future::FUT_LOG_TB, future::FUT_STATE, TASK_LOG_DESTROY_PENDING],
        &mut out,
    );
    let [log_traceback, state, log_destroy] = out;
    let settled = state
        .and_then(value::as_integer)
        .is_some_and(|state| state != future::FUTURE_PENDING);
    log_traceback != Some(TRUE) && (!is_task || settled || log_destroy != Some(TRUE))
}

extern "C" fn task_del_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    task_finalize_impl(task)
}

fn task_finalize_impl(task: i64) -> i64 {
    let start = heap::root_values(&[task]);
    let mut out = [None, None, None];
    value::instance_get_attrs(
        task,
        &[future::FUT_LOOP, future::FUT_STATE, TASK_LOG_DESTROY_PENDING],
        &mut out,
    );
    let loop_value = out[0].unwrap_or(NONE);
    let alive = out[0].is_some_and(|item| item != NONE);
    let state = if alive {
        out[1]
            .and_then(value::as_integer)
            .unwrap_or(future::FUTURE_PENDING)
    } else {
        -1
    };
    if state == 0 && out[2] == Some(TRUE)
        && loop_value != NONE {
            let message_key = value::str_alloc("message".to_string());
            heap::push_scoped_root(message_key);
            let message = value::str_alloc("Task was destroyed but it is pending!".to_string());
            heap::push_scoped_root(message);
            let task_key = value::str_alloc("task".to_string());
            heap::push_scoped_root(task_key);
            let mut pairs = vec![(message_key, message), (task_key, task)];
            if let Some(source) = value::instance_attr(task, future::FUT_SOURCE_TB) {
                if source != NONE {
                    let source_key = value::str_alloc("source_traceback".to_string());
                    heap::push_scoped_root(source_key);
                    pairs.push((source_key, source));
                }
            }
            let context = value::dict_new(pairs);
            heap::push_scoped_root(context);
            let args = [context];
            let _ = methods::call(
                loop_value,
                b"call_exception_handler".as_ptr(),
                b"call_exception_handler".len(),
                1,
                args.as_ptr(),
            );
            if exc::pending() {
                exc::clear();
            }
        }
    let _ = future::future_finalize_internal(task);
    if exc::pending() {
        exc::clear();
    }
    heap::release_roots(start);
    NONE
}

// -------------------------------------------------------------------------
// Task properties
// -------------------------------------------------------------------------

extern "C" fn task_log_destroy_pending_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    value::bool_value(attr_true(task, TASK_LOG_DESTROY_PENDING))
}

extern "C" fn task_log_destroy_pending_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, value]`.
    let (task, item) = unsafe { (*argv, *argv.add(1)) };
    set_attr(task, TASK_LOG_DESTROY_PENDING, value::bool_value(value::truthy(item)));
    NONE
}

extern "C" fn task_must_cancel_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    value::bool_value(attr_true(task, TASK_MUST_CANCEL))
}

extern "C" fn task_coro_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    attr_or(task, TASK_CORO, NONE)
}

extern "C" fn task_fut_waiter_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let task = unsafe { *argv };
    attr_or(task, TASK_FUT_WAITER, NONE)
}

extern "C" fn task_class_getitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[cls, item]`.
    let (class, item) = unsafe { (*argv, *argv.add(1)) };
    modules::typing::generic_alias_of_class(class, item)
}

// -------------------------------------------------------------------------
// Module-level functions
// -------------------------------------------------------------------------

extern "C" fn module_current_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop]`.
    current_task_internal(unsafe { *argv })
}

extern "C" fn module_all_tasks_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop]`.
    all_tasks_internal(unsafe { *argv })
}

extern "C" fn module_get_running_loop_entry(_argv: *const i64) -> i64 {
    get_running_loop_internal()
}

extern "C" fn module_get_event_loop_entry(_argv: *const i64) -> i64 {
    get_event_loop_internal()
}

extern "C" fn module_get_running_loop_none_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[sentinel]`.
    let argument = unsafe { *argv };
    let roots = heap::root_values(&[argument]);
    let sentinel = zero_arg_sentinel();
    if argument != sentinel {
        heap::release_roots(roots);
        return exc::raise_with_message(
            TYPE_ERROR,
            "_get_running_loop() takes no arguments (1 given)",
        );
    }
    let result = _get_running_loop_internal();
    heap::release_roots(roots);
    result
}

extern "C" fn module_set_running_loop_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop]`.
    _set_running_loop_internal(unsafe { *argv })
}

extern "C" fn module_register_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[task]`.
    register_task_internal(unsafe { *argv })
}

extern "C" fn module_register_eager_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[task]`.
    register_eager_task_internal(unsafe { *argv })
}

extern "C" fn module_unregister_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[task]`.
    unregister_task_internal(unsafe { *argv })
}

extern "C" fn module_unregister_eager_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[task]`.
    unregister_eager_task_internal(unsafe { *argv })
}

extern "C" fn module_enter_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop, task]`.
    let (loop_obj, task) = unsafe { (*argv, *argv.add(1)) };
    enter_task_internal(loop_obj, task)
}

extern "C" fn module_leave_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop, task]`.
    let (loop_obj, task) = unsafe { (*argv, *argv.add(1)) };
    leave_task_internal(loop_obj, task)
}

extern "C" fn module_swap_current_task_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[loop, task]`.
    let (loop_obj, task) = unsafe { (*argv, *argv.add(1)) };
    swap_current_task_internal(loop_obj, task)
}

/// Native module function whose positional dispatch goes straight to
/// `modules::call_native` (signature present, no full-entry trampoline) while
/// a leading `self` parameter lets it bind as a class method.
fn dispatch_module_function(
    internal: &'static str,
    display: &'static str,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let key = format!("asyncio._asyncio.fn.{internal}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", internal, usize::MAX);
    value::function_set_metadata_name(function, display);
    value::function_set_signature(function, signature);
    heap::add_thread_root(function);
    globals::registry_set(&key, function);
    function
}

fn kwargs_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "kwargs".to_string(),
        kind: ParamKind::KwArg,
        default: Some(NONE),
    }
}

pub(crate) fn gather_loop_supported(loop_obj: i64) -> bool {
    value::instance_attr(loop_obj, "_task_factory") == Some(NONE)
        && super::loop_create_task_fast_ready(loop_obj)
        && task_creation_is_stock()
}

pub(crate) fn gather_coro_supported(coro: i64) -> bool {
    fiber::kind(coro) == Some(FiberKind::Coroutine)
}

/// Schedules an exact coroutine as a Task for gather's native fast path after
/// [`gather_loop_supported`] and [`gather_coro_supported`] validated the call
/// shape. Returns `Some(NONE)` when task initialization raised.
pub(crate) fn gather_create_coro_task(coro: i64, loop_obj: i64) -> Option<i64> {
    let task = value::instance_new(task_class());
    if task == NONE || exc::pending() {
        return Some(if exc::pending() { NONE } else { task });
    }
    let slots = [task, coro, loop_obj];
    let _roots = future::StackRootGuard::push(&slots);
    task_init_impl(task, coro, loop_obj, NONE, NONE, FALSE);
    if exc::pending() {
        return Some(NONE);
    }
    Some(task)
}

fn task_creation_is_stock() -> bool {
    let Some(task_class) = cached_task_class() else {
        return false;
    };
    if globals::lookup("asyncio.tasks", "Task") != Some(task_class) {
        return false;
    }
    let Some(init) = value::class_own_function(task_class, "__init__") else {
        return false;
    };
    value::as_function(init).is_some_and(|function| {
        matches!(
            &function.body,
            value::FunctionBody::Native {
                module: "_asyncio",
                name: "_asyncio_task_init"
            }
        )
    })
}

/// Builds a Task on `loop_obj` without the generic class-call/keyword binder.
/// Returns `None` when the loop, task class or task factory is non-stock and
/// the Python implementation must run instead. A pending exception from
/// validation is returned as `Some(NONE)` to avoid rerunning user code.
fn create_task_fast(coro: i64, loop_obj: i64) -> Option<i64> {
    if value::instance_attr(loop_obj, "_task_factory") != Some(NONE) {
        return None;
    }
    if !super::loop_create_task_fast_ready(loop_obj) {
        return None;
    }
    if !task_creation_is_stock() {
        return None;
    }
    let task = value::instance_new(task_class());
    if task == NONE || exc::pending() {
        return Some(if exc::pending() { NONE } else { task });
    }
    let slots = [task, coro, loop_obj];
    let _roots = future::StackRootGuard::push(&slots);
    task_init_impl(task, coro, loop_obj, NONE, NONE, FALSE);
    if exc::pending() {
        return Some(NONE);
    }
    Some(task)
}

fn root_keyword_pairs(keywords: &[(String, i64)]) -> (Vec<i64>, usize) {
    let mut values: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, value) in keywords {
        let key = value::str_alloc(name.clone());
        values.push(key);
        values.push(*value);
    }
    let mark = heap::root_values(&values);
    (values, mark)
}

fn loop_create_task_fallback(loop_obj: i64, coro: i64, keywords: &[(String, i64)]) -> i64 {
    let root_buf = [loop_obj, coro];
    let _roots = future::StackRootGuard::push(&root_buf);
    if keywords.is_empty() {
        let args = [coro];
        return methods::call(
            loop_obj,
            b"_create_task_impl".as_ptr(),
            b"_create_task_impl".len(),
            1,
            args.as_ptr(),
        );
    }
    let (pairs, mark) = root_keyword_pairs(keywords);
    let args = [coro];
    let result = methods::call_kw(
        loop_obj,
        b"_create_task_impl".as_ptr(),
        b"_create_task_impl".len(),
        1,
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    heap::release_roots(mark);
    result
}

fn tasks_create_task_fallback(coro: i64, keywords: &[(String, i64)]) -> i64 {
    let root_buf = [coro];
    let _roots = future::StackRootGuard::push(&root_buf);
    let Some(implementation) = globals::lookup("asyncio.tasks", "_create_task_impl") else {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            "asyncio.tasks._create_task_impl is unavailable",
        );
    };
    if keywords.is_empty() {
        let args = [coro];
        return crate::builtins::call(implementation, 1, args.as_ptr());
    }
    let (pairs, mark) = root_keyword_pairs(keywords);
    let args = [coro];
    let result = crate::builtins::call_kw(
        implementation,
        1,
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    heap::release_roots(mark);
    result
}

fn hydro_create_task(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "create_task() missing 1 required positional argument: 'coro'",
        );
    }
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "create_task() takes 1 positional argument but {} were given",
                args.len()
            ),
        );
    }
    let coro = args[0];
    if !keywords.is_empty() {
        return tasks_create_task_fallback(coro, keywords);
    }
    let loop_obj = _get_running_loop_internal();
    if loop_obj == NONE || exc::pending() {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(RUNTIME_ERROR, "no running event loop");
    }
    if let Some(result) = create_task_fast(coro, loop_obj) {
        return result;
    }
    tasks_create_task_fallback(coro, &[])
}

fn hydro_loop_create_task(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(&loop_obj) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "create_task() missing 1 required positional argument: 'self'",
        );
    };
    if args.len() < 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BaseEventLoop.create_task() missing 1 required positional argument: 'coro'",
        );
    }
    if args.len() > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "BaseEventLoop.create_task() takes 2 positional arguments but {} were given",
                args.len()
            ),
        );
    }
    let coro = args[1];
    if keywords.is_empty() {
        if let Some(result) = create_task_fast(coro, loop_obj) {
            return result;
        }
    }
    loop_create_task_fallback(loop_obj, coro, keywords)
}

/// Keyword-aware dispatch for the internal `_asyncio` create-task helpers.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> Option<i64> {
    Some(match function {
        "_hydro_create_task" => hydro_create_task(args, keywords),
        "_hydro_loop_create_task" => hydro_loop_create_task(args, keywords),
        _ => return None,
    })
}

pub(crate) fn module_value(name: &str) -> Option<i64> {
    Some(match name {
        "Task" => task_class(),
        "_hydro_create_task" => dispatch_module_function(
            "_hydro_create_task",
            "create_task",
            vec![positional_parameter("coro"), kwargs_parameter()],
        ),
        "_hydro_loop_create_task" => dispatch_module_function(
            "_hydro_loop_create_task",
            "create_task",
            vec![
                self_parameter(),
                positional_parameter("coro"),
                kwargs_parameter(),
            ],
        ),
        "current_task" => module_function_value(
            "current_task",
            module_current_task_entry,
            vec![optional_positional_parameter("loop", NONE)],
        ),
        "all_tasks" => module_function_value(
            "all_tasks",
            module_all_tasks_entry,
            vec![optional_positional_parameter("loop", NONE)],
        ),
        "get_running_loop" => {
            module_function_value("get_running_loop", module_get_running_loop_entry, Vec::new())
        }
        "get_event_loop" => {
            module_function_value("get_event_loop", module_get_event_loop_entry, Vec::new())
        }
        "_get_running_loop" => module_function_value(
            "_get_running_loop",
            module_get_running_loop_none_entry,
            vec![zero_arg_parameter()],
        ),
        "_set_running_loop" => module_function_value(
            "_set_running_loop",
            module_set_running_loop_entry,
            vec![pos_only_parameter("loop")],
        ),
        "_register_task" => module_function_value(
            "_register_task",
            module_register_task_entry,
            vec![positional_parameter("task")],
        ),
        "_register_eager_task" => module_function_value(
            "_register_eager_task",
            module_register_eager_task_entry,
            vec![positional_parameter("task")],
        ),
        "_unregister_task" => module_function_value(
            "_unregister_task",
            module_unregister_task_entry,
            vec![positional_parameter("task")],
        ),
        "_unregister_eager_task" => module_function_value(
            "_unregister_eager_task",
            module_unregister_eager_task_entry,
            vec![positional_parameter("task")],
        ),
        "_enter_task" => module_function_value(
            "_enter_task",
            module_enter_task_entry,
            vec![
                positional_parameter("loop"),
                positional_parameter("task"),
            ],
        ),
        "_leave_task" => module_function_value(
            "_leave_task",
            module_leave_task_entry,
            vec![
                positional_parameter("loop"),
                positional_parameter("task"),
            ],
        ),
        "_swap_current_task" => module_function_value(
            "_swap_current_task",
            module_swap_current_task_entry,
            vec![
                positional_parameter("loop"),
                positional_parameter("task"),
            ],
        ),
        _ => return None,
    })
}

pub(crate) fn call(function: &str, args: &[i64]) -> Option<i64> {
    let first = args.first().copied().unwrap_or(NONE);
    let second = args.get(1).copied().unwrap_or(NONE);
    Some(match function {
        "current_task" => current_task_internal(first),
        "all_tasks" => all_tasks_internal(first),
        "_hydro_create_task" => hydro_create_task(args, &[]),
        "_hydro_loop_create_task" => hydro_loop_create_task(args, &[]),
        "get_running_loop" => get_running_loop_internal(),
        "_get_running_loop" => _get_running_loop_internal(),
        "get_event_loop" => get_event_loop_internal(),
        "_set_running_loop" => _set_running_loop_internal(first),
        "_register_task" => register_task_internal(first),
        "_register_eager_task" => register_eager_task_internal(first),
        "_unregister_task" => unregister_task_internal(first),
        "_unregister_eager_task" => unregister_eager_task_internal(first),
        "_enter_task" => enter_task_internal(first, second),
        "_leave_task" => leave_task_internal(first, second),
        "_swap_current_task" => swap_current_task_internal(first, second),
        _ => return None,
    })
}

// -------------------------------------------------------------------------
// Runtime reset
// -------------------------------------------------------------------------

pub(crate) fn reset() {
    TASK_NAME_COUNTER.store(0, Ordering::Relaxed);
    STATE.with(|cell| *cell.borrow_mut() = None);
    TASK_CLASS_CACHE.with(|cell| cell.set((u64::MAX, NONE)));
    PURE_CURRENT_TASKS_CACHE.with(|cell| cell.set((u64::MAX, NONE)));
    SCHEDULED_WEAKSET_CACHE.with(|cell| cell.set(WEAKSET_EMPTY));
    EAGER_WEAKSET_CACHE.with(|cell| cell.set(WEAKSET_EMPTY));
    globals::registry_set(SCHEDULED_TASKS_KEY, NONE);
    globals::registry_set(EAGER_TASKS_KEY, NONE);
}

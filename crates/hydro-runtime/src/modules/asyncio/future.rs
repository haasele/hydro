//! Native `_asyncio.Future` / `_asyncio.FutureIter` surface.
//!
//! The state lives in NUL-prefixed instance attributes (the collector traces
//! them like any other instance attribute), matching CPython 3.14.9's
//! `Modules/_asynciomodule.c` and `Lib/asyncio/futures.py` semantics.

use std::cell::Cell;

use crate::container;
use crate::core::globals;
use crate::core::methods;
use crate::exc::{
    self, CANCELLED_ERROR, EXCEPTION, RUNTIME_ERROR, STOP_ITERATION, TYPE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::value::{self, FALSE, NONE, TRUE};
use hydro_ir::{MethodKind, ParamKind};

/// Hidden instance-state attribute names. A leading NUL cannot occur in a
/// Python identifier, so Python code cannot observe or mutate them.
pub(crate) const FUT_STATE: &str = "\0aio_state";
pub(crate) const FUT_RESULT: &str = "\0aio_result";
pub(crate) const FUT_EXCEPTION: &str = "\0aio_exception";
pub(crate) const FUT_EXCEPTION_TB: &str = "\0aio_exception_tb";
pub(crate) const FUT_LOOP: &str = "\0aio_loop";
pub(crate) const FUT_CALLBACKS: &str = "\0aio_callbacks";
/// Fast single-callback storage: one pending `(fn, context)` pair kept in two
/// hidden attributes avoids allocating a callback list for the common case.
/// When a second callback is added the pair is promoted into `FUT_CALLBACKS`
/// and these attributes are removed.
pub(crate) const FUT_CALLBACK_FN: &str = "\0aio_callback_fn";
pub(crate) const FUT_CALLBACK_CTX: &str = "\0aio_callback_ctx";
pub(crate) const FUT_SOURCE_TB: &str = "\0aio_source_tb";
pub(crate) const FUT_CANCEL_MSG: &str = "\0aio_cancel_msg";
pub(crate) const FUT_CANCELLED_EXC: &str = "\0aio_cancelled_exc";
pub(crate) const FUT_LOG_TB: &str = "\0aio_log_tb";
pub(crate) const FUT_BLOCKING: &str = "\0aio_blocking";
pub(crate) const FUT_AWAITED_BY: &str = "\0aio_awaited_by";
pub(crate) const FUT_TASK_WAITER: &str = "\0aio_task_waiter";

/// Hidden state of a `FutureIter`: the future it is iterating, or `NONE` once
/// the iterator has been cleared/closed.
const FUTURE_ITER_FUTURE: &str = "\0aio_iter_future";

/// Tagged integer values of [`FUT_STATE`].
pub(crate) const FUTURE_PENDING: i64 = 0;
pub(crate) const FUTURE_CANCELLED: i64 = 1;
pub(crate) const FUTURE_FINISHED: i64 = 2;

const FUTURE_KEY: &str = "asyncio._asyncio.Future";
const FUTURE_ITER_KEY: &str = "asyncio._asyncio.FutureIter";

thread_local! {
    static FUTURE_CLASS_CACHE: Cell<(u64, i64)> = const { Cell::new((u64::MAX, NONE)) };
}

fn cached_future_class() -> Option<i64> {
    let generation = heap::generation();
    let (cached_generation, cached) = FUTURE_CLASS_CACHE.with(Cell::get);
    if cached_generation == generation && cached != NONE {
        return Some(cached);
    }
    let class = globals::registry_get(FUTURE_KEY)?;
    if class == NONE {
        return None;
    }
    FUTURE_CLASS_CACHE.with(|cell| cell.set((generation, class)));
    Some(class)
}
const INVALID_STATE_ERROR_KEY: &str = "asyncio._asyncio.InvalidStateError.class";

/// Keeps scoped GC roots reachable until the enclosing function returns.
struct RootGuard {
    mark: usize,
}

impl RootGuard {
    fn new(values: &[i64]) -> RootGuard {
        RootGuard {
            mark: heap::root_values(values),
        }
    }
}

impl Drop for RootGuard {
    fn drop(&mut self) {
        heap::release_roots(self.mark);
    }
}

/// Registers a stack-resident root array with the active precise root set.
///
/// The caller keeps the array alive and unmodified-or-replaced with other
/// valid tagged values while the guard is live; [`Drop`] pops the range in
/// LIFO order. Unlike [`RootGuard`], this pushes one `(base, count)` range
/// instead of copying every value into the thread-local scoped-root vector.
pub(crate) struct StackRootGuard {
    token: usize,
    base: *const i64,
    len: usize,
}

impl StackRootGuard {
    #[inline]
    pub(crate) fn push(values: &[i64]) -> StackRootGuard {
        StackRootGuard {
            token: crate::gc::roots::scope_push(values.as_ptr(), values.len()),
            base: values.as_ptr(),
            len: values.len(),
        }
    }

    /// Replaces one rooted slot through the registered pointer. Used for
    /// stack arrays that are filled incrementally after `push` (the raw write
    /// keeps the compiler's unused-assignment analysis honest).
    #[inline]
    pub(crate) fn put(&self, index: usize, value: i64) {
        assert!(index < self.len, "rooted slot index out of range");
        // SAFETY: `push` registered a live array of `len` slots owned by the
        // caller for the lifetime of this guard.
        unsafe {
            (self.base.cast_mut()).add(index).write(value);
        }
    }
}

impl Drop for StackRootGuard {
    #[inline]
    fn drop(&mut self) {
        // The rooted values live in the caller's stack array and are updated
        // through that array after `push`; observe the final contents so the
        // compiler's unused-write analysis knows they are consumed by the
        // collector's pointer walk.
        if self.len != 0 && !self.base.is_null() {
            // SAFETY: the caller keeps the array alive until this guard drops.
            std::hint::black_box(unsafe { std::slice::from_raw_parts(self.base, self.len) });
        }
        crate::gc::roots::scope_pop(self.token);
    }
}

fn clear_single_callback_attrs(obj: i64) {
    if value::instance_attr(obj, FUT_CALLBACK_FN).is_some() {
        let _ = value::instance_remove_attr(obj, FUT_CALLBACK_FN);
        let _ = value::instance_remove_attr(obj, FUT_CALLBACK_CTX);
    }
}

// -------------------------------------------------------------------------
// Native function/class construction helpers
// -------------------------------------------------------------------------

fn native_callable_arity(
    name: &'static str,
    arity: usize,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let function = value::native_function_new("_asyncio", name, arity);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

fn native_callable(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    native_callable_arity(name, usize::MAX, entry, signature)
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

fn optional_positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: Some(NONE),
    }
}

fn pos_only_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::PosOnly,
        default: None,
    }
}

fn kw_only_parameter(name: &str, default: Option<i64>) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::KwOnly,
        default,
    }
}

fn vararg_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::VarArg,
        default: None,
    }
}

fn tagged_int(n: i64) -> i64 {
    value::encode_int(n).unwrap_or(NONE)
}

/// Builds a native method entry and roots it on the class-builder scope.
fn class_method(
    name: &str,
    function_name: &'static str,
    arity: usize,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
    kind: MethodKind,
) -> (String, i64, MethodKind) {
    let function = native_callable_arity(function_name, arity, entry, signature);
    heap::push_scoped_root(function);
    (name.to_string(), function, kind)
}

fn normal_method(
    name: &str,
    function_name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    class_method(
        name,
        function_name,
        usize::MAX,
        entry,
        signature,
        MethodKind::Normal,
    )
}

fn property_getter(function_name: &'static str, entry: extern "C" fn(*const i64) -> i64) -> i64 {
    let function = native_callable(function_name, entry, vec![self_parameter()]);
    heap::push_scoped_root(function);
    function
}

fn property_setter(function_name: &'static str, entry: extern "C" fn(*const i64) -> i64) -> i64 {
    let function = native_callable(
        function_name,
        entry,
        vec![self_parameter(), positional_parameter("value")],
    );
    heap::push_scoped_root(function);
    function
}

fn property_attribute(name: &str, getter: i64, setter: i64) -> (String, i64) {
    let property = value::property_new(getter, setter, NONE);
    heap::push_scoped_root(property);
    (name.to_string(), property)
}

/// Builds a cached native module function value (`_asyncio` owner).
fn cached_module_function(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let key = format!("asyncio._asyncio.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let function = native_callable(name, entry, signature);
    let _roots = RootGuard::new(&[function]);
    globals::registry_set(&key, function);
    function
}

// -------------------------------------------------------------------------
// Exception class lookup
// -------------------------------------------------------------------------

/// Looks up a class exported by `asyncio.exceptions` without leaving a
/// pending lookup/import failure behind.
pub(crate) fn asyncio_exception(name: &str) -> Option<i64> {
    if let Some(value) = globals::lookup("asyncio.exceptions", name) {
        return Some(value);
    }
    let module_name = value::str_alloc("asyncio.exceptions".to_string());
    let _roots = RootGuard::new(&[module_name]);
    let _ = crate::modules::importlib::call("import_module", &[module_name]);
    if exc::pending() {
        exc::clear();
    }
    if let Some(value) = globals::lookup("asyncio.exceptions", name) {
        return Some(value);
    }
    let attribute = crate::modules::module_get_by_name("asyncio.exceptions", name);
    if exc::pending() {
        exc::clear();
        return None;
    }
    if attribute == NONE {
        None
    } else {
        Some(attribute)
    }
}

fn cancelled_error_class() -> i64 {
    asyncio_exception("CancelledError").unwrap_or_else(|| exc::exception_class(CANCELLED_ERROR))
}

fn invalid_state_error_class() -> i64 {
    if let Some(class) = asyncio_exception("InvalidStateError") {
        return class;
    }
    if let Some(cached) = globals::registry_get(INVALID_STATE_ERROR_KEY) {
        return cached;
    }
    let base = exc::exception_class(EXCEPTION);
    if base == NONE && exc::pending() {
        return NONE;
    }
    let class = value::class_new_multi_without_hooks(
        "InvalidStateError".to_string(),
        vec![base],
        NONE,
        Vec::new(),
        Vec::new(),
    );
    if class != NONE && !exc::pending() {
        heap::add_thread_root(class);
        globals::registry_set(INVALID_STATE_ERROR_KEY, class);
    }
    class
}

/// Raises `asyncio.exceptions.InvalidStateError(msg)` and returns the ABI
/// error dummy (`NONE` with a pending exception).
fn raise_invalid_state(message: &str) -> i64 {
    let class = invalid_state_error_class();
    if exc::pending() {
        return NONE;
    }
    if class == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, message);
    }
    let message_value = value::str_alloc(message.to_string());
    let _roots = RootGuard::new(&[class, message_value]);
    let instance = crate::builtins::call(class, 1, &message_value);
    if exc::pending() {
        return NONE;
    }
    heap::push_scoped_root(instance);
    exc::raise_value(instance)
}

fn ensure_alive_runtime(obj: i64) -> bool {
    if future_alive(obj) {
        true
    } else {
        exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
        false
    }
}

fn future_make_cancelled_error(obj: i64) -> i64 {
    let class = cancelled_error_class();
    if class == NONE || exc::pending() {
        return NONE;
    }
    let message = future_cancel_message(obj);
    let root_buf = [class, message];
    let _roots = StackRootGuard::push(&root_buf);
    if message == NONE {
        crate::builtins::call(class, 0, std::ptr::null())
    } else {
        crate::builtins::call(class, 1, &message)
    }
}

// -------------------------------------------------------------------------
// Cross-file state helpers
// -------------------------------------------------------------------------

pub(crate) fn future_alive(obj: i64) -> bool {
    value::instance_attr(obj, FUT_LOOP).is_some_and(|loop_value| loop_value != NONE)
}

/// Reads `FUT_LOOP` and `FUT_STATE` under one attribute-table lock.
///
/// Returns `(loop_value, state)`; a future without a live loop reports state
/// `-1`, matching [`future_state`].
pub(crate) fn future_state_and_loop(obj: i64) -> (i64, i64) {
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_STATE], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    if loop_value == NONE {
        return (NONE, -1);
    }
    let state = out[1]
        .and_then(value::as_integer)
        .unwrap_or(FUTURE_PENDING);
    (loop_value, state)
}

/// Reads `FUT_LOOP` and `FUT_BLOCKING` under one lock; the boolean reports
/// `future_blocking_get(obj) == TRUE`.
pub(crate) fn future_loop_and_blocking(obj: i64) -> (i64, bool) {
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_BLOCKING], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    let alive = out[0].is_some_and(|item| item != NONE);
    (loop_value, alive && out[1] == Some(TRUE))
}

pub(crate) fn future_state(obj: i64) -> i64 {
    future_state_and_loop(obj).1
}

pub(crate) fn future_result_value(obj: i64) -> i64 {
    value::instance_attr(obj, FUT_RESULT).unwrap_or(NONE)
}

pub(crate) fn future_exception_value(obj: i64) -> i64 {
    value::instance_attr(obj, FUT_EXCEPTION).unwrap_or(NONE)
}

pub(crate) fn future_loop_value(obj: i64) -> i64 {
    value::instance_attr(obj, FUT_LOOP).unwrap_or(NONE)
}

pub(crate) fn future_cancel_message(obj: i64) -> i64 {
    value::instance_attr(obj, FUT_CANCEL_MSG).unwrap_or(NONE)
}

pub(crate) fn future_cancelled_exc_take(obj: i64) -> i64 {
    let stored = value::instance_attr(obj, FUT_CANCELLED_EXC).unwrap_or(NONE);
    if stored != NONE {
        value::instance_setattr_str(obj, FUT_CANCELLED_EXC, NONE);
    }
    stored
}

/// Setter backing `_cancel_message` (stores any value verbatim).
pub(crate) fn future_set_cancel_message(obj: i64, value: i64) -> i64 {
    value::instance_setattr_str(obj, FUT_CANCEL_MSG, value);
    NONE
}

pub(crate) fn future_init_internal(obj: i64, loop_arg: i64) -> i64 {
    let root_buf = [obj, loop_arg, NONE, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    // Only the loop and the state are stored eagerly. Every other hidden
    // attribute reads as its default (`None`/`False`) while absent, so a fresh
    // future carries two attributes instead of twelve (each store costs a
    // name allocation and a lock, and more than eight make the table build a
    // name index per object). A repeated `__init__` removes whatever the
    // earlier life left behind first.
    if value::instance_has_reserved_attrs(obj) {
        for name in [
            FUT_RESULT,
            FUT_EXCEPTION,
            FUT_EXCEPTION_TB,
            FUT_CALLBACKS,
            FUT_CALLBACK_FN,
            FUT_CALLBACK_CTX,
            FUT_SOURCE_TB,
            FUT_CANCEL_MSG,
            FUT_CANCELLED_EXC,
            FUT_LOG_TB,
            FUT_BLOCKING,
            FUT_AWAITED_BY,
            FUT_TASK_WAITER,
        ] {
            value::instance_remove_attr(obj, name);
        }
    }
    let loop_value = if loop_arg == NONE {
        let resolved = super::task::get_event_loop_internal();
        if exc::pending() {
            return NONE;
        }
        resolved
    } else {
        loop_arg
    };
    _roots.put(1, loop_value);
    value::instance_set_attrs_str(
        obj,
        &[
            (FUT_STATE, tagged_int(FUTURE_PENDING)),
            (FUT_LOOP, loop_value),
        ],
    );

    let debug = super::loop_get_debug(loop_value);
    if exc::pending() {
        return NONE;
    }
    let is_debug = value::truthy(debug);
    if exc::pending() {
        return NONE;
    }
    if !is_debug {
        return NONE;
    }

    // Capture the creating stack only in debug mode. If the traceback module
    // is not linked into this program, leave `_source_traceback` as None.
    let extract = match globals::lookup("traceback", "extract_stack") {
        Some(value) => Some(value),
        None => {
            let value = crate::modules::module_get_by_name("traceback", "extract_stack");
            if exc::pending() {
                exc::clear();
                None
            } else if value == NONE {
                None
            } else {
                Some(value)
            }
        }
    };
    if let Some(extract) = extract {
        _roots.put(2, extract);
        let captured = crate::builtins::call(extract, 0, std::ptr::null());
        if exc::pending() {
            exc::clear();
        } else {
            _roots.put(3, captured);
            value::instance_setattr_str(obj, FUT_SOURCE_TB, captured);
        }
    }
    NONE
}

/// Resets a private waiter Future back to pending for reuse by another
/// internal wait. The Future is not exposed to Python code (`Lock` keeps it
/// only in its waiter queue); all public fields return their pending defaults.
pub(crate) fn future_reset_pending_for_reuse(obj: i64, loop_value: i64) -> bool {
    if !is_exact_future(obj) {
        return false;
    }
    clear_single_callback_attrs(obj);
    value::instance_set_attrs_str(
        obj,
        &[
            (FUT_STATE, tagged_int(FUTURE_PENDING)),
            (FUT_LOOP, loop_value),
            (FUT_RESULT, NONE),
            (FUT_EXCEPTION, NONE),
            (FUT_CALLBACKS, NONE),
            (FUT_AWAITED_BY, NONE),
            (FUT_TASK_WAITER, NONE),
            (FUT_LOG_TB, FALSE),
            (FUT_BLOCKING, FALSE),
        ],
    );
    !exc::pending()
}

/// Attaches an exact Task as the Future's wakeup waiter without allocating a
/// callback-list entry. Returns `TRUE` on success; `FALSE` keeps the generic
/// callback path (existing callbacks, multiple waiters or a settled Future).
pub(crate) fn future_add_task_waiter_internal(obj: i64, task: i64) -> i64 {
    let root_buf = [obj, task];
    let _roots = StackRootGuard::push(&root_buf);
    let mut out = [None, None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[
            FUT_LOOP,
            FUT_STATE,
            FUT_CALLBACKS,
            FUT_TASK_WAITER,
            FUT_CALLBACK_FN,
        ],
        &mut out,
    );
    if out[0].unwrap_or(NONE) == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "uninitialized Future object");
    }
    let state = out[1].and_then(value::as_integer).unwrap_or(FUTURE_PENDING);
    if state != FUTURE_PENDING
        || out[2].unwrap_or(NONE) != NONE
        || out[3].unwrap_or(NONE) != NONE
        || out[4].unwrap_or(NONE) != NONE
    {
        return FALSE;
    }
    value::instance_setattr_str(obj, FUT_TASK_WAITER, task);
    TRUE
}

pub(crate) fn future_finalize_internal(obj: i64) -> i64 {
    let mut out = [None, None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_LOG_TB, FUT_EXCEPTION], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    if loop_value == NONE || out[1] != Some(TRUE) {
        return NONE;
    }
    value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
    let exception = out[2].unwrap_or(NONE);
    if exception == NONE {
        return NONE;
    }

    // CPython's tp_finalize parks the currently raised exception and restores
    // it afterwards; failure of the loop's exception handler is swallowed.
    let saved = if exc::pending() {
        let parked = exc::take_pending_value();
        let token = heap::root_values(std::slice::from_ref(&parked));
        Some((parked, token))
    } else {
        None
    };
    let _roots = RootGuard::new(&[obj, exception, loop_value]);
    if let Some((parked, _)) = saved {
        heap::push_scoped_root(parked);
    }

    let class_name = value::instance_class_value(obj)
        .and_then(value::class_display_name)
        .unwrap_or("Future")
        .to_string();
    let message = value::str_alloc(format!("{class_name} exception was never retrieved"));
    heap::push_scoped_root(message);
    let message_key = value::str_alloc("message".to_string());
    heap::push_scoped_root(message_key);
    let exception_key = value::str_alloc("exception".to_string());
    heap::push_scoped_root(exception_key);
    let future_key = value::str_alloc("future".to_string());
    heap::push_scoped_root(future_key);
    let mut pairs = vec![
        (message_key, message),
        (exception_key, exception),
        (future_key, obj),
    ];
    let source_tb = value::instance_attr(obj, FUT_SOURCE_TB).unwrap_or(NONE);
    if source_tb != NONE {
        let source_key = value::str_alloc("source_traceback".to_string());
        heap::push_scoped_root(source_key);
        heap::push_scoped_root(source_tb);
        pairs.push((source_key, source_tb));
    }
    let context = value::dict_new(pairs);
    heap::push_scoped_root(context);
    let _ = methods::call(
        loop_value,
        b"call_exception_handler".as_ptr(),
        22,
        1,
        &context as *const i64,
    );
    if exc::pending() {
        exc::clear();
    }

    if let Some((parked, token)) = saved {
        exc::restore_pending_value(parked);
        heap::release_roots(token);
    }
    NONE
}

pub(crate) fn future_make_cancelled_error_internal(obj: i64) -> i64 {
    let stored = value::instance_attr(obj, FUT_CANCELLED_EXC).unwrap_or(NONE);
    if stored != NONE {
        value::instance_setattr_str(obj, FUT_CANCELLED_EXC, NONE);
        return stored;
    }
    let root_buf = [obj];
    let _roots = StackRootGuard::push(&root_buf);
    future_make_cancelled_error(obj)
}

fn future_cancel_pending(obj: i64, msg: i64) -> i64 {
    let root_buf = [obj, msg];
    let _roots = StackRootGuard::push(&root_buf);
    value::instance_set_attrs_str(
        obj,
        &[
            (FUT_LOG_TB, FALSE),
            (FUT_STATE, tagged_int(FUTURE_CANCELLED)),
            (FUT_CANCEL_MSG, msg),
        ],
    );
    future_schedule_callbacks_internal(obj);
    if exc::pending() {
        return NONE;
    }
    TRUE
}

pub(crate) fn future_cancel_internal(obj: i64, msg: i64) -> i64 {
    if future_state(obj) != FUTURE_PENDING {
        value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
        return FALSE;
    }
    future_cancel_pending(obj, msg)
}

fn future_set_result_pending(obj: i64, result: i64) -> i64 {
    let root_buf = [obj, result];
    let _roots = StackRootGuard::push(&root_buf);
    value::instance_set_attrs_str(
        obj,
        &[
            (FUT_RESULT, result),
            (FUT_STATE, tagged_int(FUTURE_FINISHED)),
        ],
    );
    future_schedule_callbacks_internal(obj);
    if exc::pending() {
        return NONE;
    }
    NONE
}

pub(crate) fn future_set_result_internal(obj: i64, result: i64) -> i64 {
    if future_state(obj) != FUTURE_PENDING {
        return raise_invalid_state("invalid state");
    }
    future_set_result_pending(obj, result)
}

pub(crate) fn future_set_exception_internal(obj: i64, exception: i64) -> i64 {
    if future_state(obj) != FUTURE_PENDING {
        return raise_invalid_state("invalid state");
    }
    future_set_exception_pending(obj, exception)
}

fn future_set_exception_pending(obj: i64, exception: i64) -> i64 {
    let root_buf = [obj, exception, NONE, NONE, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    let mut exception_value;
    if exc::is_exception_class(exception) {
        exception_value = crate::builtins::call(exception, 0, std::ptr::null());
        if exc::pending() {
            return NONE;
        }
        _roots.put(2, exception_value);
        if future_state(obj) != FUTURE_PENDING {
            return raise_invalid_state("invalid state");
        }
    } else {
        exception_value = exception;
        _roots.put(2, exception_value);
    }
    if value::exception_data(exception_value).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "invalid exception object");
    }

    let stop_class = exc::exception_class(STOP_ITERATION);
    if exc::pending() {
        return NONE;
    }
    let is_stop = crate::builtins::isinstance(exception_value, stop_class);
    if exc::pending() {
        return NONE;
    }
    if is_stop == TRUE {
        const MESSAGE: &str =
            "StopIteration interacts badly with generators and cannot be raised into a Future";
        let original = exception_value;
        let runtime_error = exc::exception_value(RUNTIME_ERROR, MESSAGE, vec![MESSAGE.to_string()]);
        _roots.put(3, runtime_error);
        let _ = exc::exception_setattr(runtime_error, "__cause__", original);
        if exc::pending() {
            return NONE;
        }
        let _ = exc::exception_setattr(runtime_error, "__context__", original);
        if exc::pending() {
            return NONE;
        }
        exception_value = runtime_error;
        _roots.put(2, exception_value);
    }

    let traceback = exc::exception_attr(exception_value, "__traceback__").unwrap_or(NONE);
    if exc::pending() {
        return NONE;
    }
    if traceback != NONE {
        _roots.put(4, traceback);
    }
    value::instance_set_attrs_str(
        obj,
        &[
            (FUT_EXCEPTION, exception_value),
            (FUT_EXCEPTION_TB, traceback),
            (FUT_STATE, tagged_int(FUTURE_FINISHED)),
        ],
    );
    future_schedule_callbacks_internal(obj);
    if exc::pending() {
        return NONE;
    }
    value::instance_setattr_str(obj, FUT_LOG_TB, TRUE);
    NONE
}

pub(crate) fn future_get_result_internal(obj: i64) -> i64 {
    let mut out = [None, None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[FUT_LOOP, FUT_STATE, FUT_RESULT, FUT_EXCEPTION, FUT_EXCEPTION_TB],
        &mut out,
    );
    let loop_value = out[0].unwrap_or(NONE);
    if loop_value == NONE {
        return raise_invalid_state("Future object is not initialized.");
    }
    let state = out[1]
        .and_then(value::as_integer)
        .unwrap_or(FUTURE_PENDING);
    if state == FUTURE_CANCELLED {
        let error = future_make_cancelled_error_internal(obj);
        if exc::pending() {
            return NONE;
        }
        let root_buf = [obj, error];
        let _roots = StackRootGuard::push(&root_buf);
        return exc::raise_value(error);
    }
    if state != FUTURE_FINISHED {
        return raise_invalid_state("Result is not set.");
    }
    value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
    let exception = out[3].unwrap_or(NONE);
    if exception != NONE {
        let traceback = out[4].unwrap_or(NONE);
        if value::exception_data(exception).is_some() {
            exc::set_exception_traceback(exception, traceback);
        }
        value::instance_setattr_str(obj, FUT_EXCEPTION_TB, NONE);
        let root_buf = [exception];
        let _roots = StackRootGuard::push(&root_buf);
        return exc::raise_value(exception);
    }
    out[2].unwrap_or(NONE)
}

pub(crate) fn future_get_exception_internal(obj: i64) -> i64 {
    let mut out = [None, None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_STATE, FUT_EXCEPTION], &mut out);
    let loop_value = out[0].unwrap_or(NONE);
    if loop_value == NONE {
        return raise_invalid_state("Future object is not initialized.");
    }
    let state = out[1]
        .and_then(value::as_integer)
        .unwrap_or(FUTURE_PENDING);
    if state == FUTURE_CANCELLED {
        let error = future_make_cancelled_error_internal(obj);
        if exc::pending() {
            return NONE;
        }
        let root_buf = [obj, error];
        let _roots = StackRootGuard::push(&root_buf);
        return exc::raise_value(error);
    }
    if state != FUTURE_FINISHED {
        return raise_invalid_state("Exception is not set.");
    }
    let exception = out[2].unwrap_or(NONE);
    if exception != NONE {
        value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
        return exception;
    }
    NONE
}

pub(crate) fn future_add_done_callback_internal(obj: i64, fn_val: i64, context: i64) -> i64 {
    let root_buf = [obj, fn_val, context, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    let mut out = [None, None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[FUT_LOOP, FUT_STATE, FUT_CALLBACKS, FUT_CALLBACK_FN, FUT_CALLBACK_CTX],
        &mut out,
    );
    let loop_value = out[0].unwrap_or(NONE);
    if loop_value == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "uninitialized Future object");
    }
    let state = out[1]
        .and_then(value::as_integer)
        .unwrap_or(FUTURE_PENDING);
    let context_value = if context == NONE {
        let copied = crate::modules::contextvars::copy_context_internal();
        if exc::pending() {
            return NONE;
        }
        _roots.put(2, copied);
        copied
    } else {
        context
    };

    if state != FUTURE_PENDING {
        let _ = call_soon_with_context(loop_value, fn_val, obj, context_value);
        return NONE;
    }

    let callbacks = out[2].unwrap_or(NONE);
    if callbacks != NONE {
        let _ = container::list_append(callbacks, fn_val);
        if exc::pending() {
            return NONE;
        }
        let _ = container::list_append(callbacks, context_value);
        return NONE;
    }
    if let Some(old_fn) = out[3] {
        let old_ctx = out[4].unwrap_or(NONE);
        let list = value::list_new(vec![old_fn, old_ctx, fn_val, context_value]);
        _roots.put(3, list);
        value::instance_setattr_str(obj, FUT_CALLBACKS, list);
        clear_single_callback_attrs(obj);
        NONE
    } else {
        value::instance_set_attrs_str(
            obj,
            &[
                (FUT_CALLBACK_FN, fn_val),
                (FUT_CALLBACK_CTX, context_value),
            ],
        );
        NONE
    }
}

pub(crate) fn future_remove_done_callback_internal(obj: i64, fn_val: i64) -> i64 {
    let root_buf = [obj, fn_val, NONE, NONE, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    let mut out = [None, None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[
            FUT_LOOP,
            FUT_CALLBACKS,
            FUT_TASK_WAITER,
            FUT_CALLBACK_FN,
            FUT_CALLBACK_CTX,
        ],
        &mut out,
    );
    if !out[0].is_some_and(|item| item != NONE) {
        return exc::raise_with_message(RUNTIME_ERROR, "uninitialized Future object");
    }
    let mut removed: i64 = 0;
    let task_waiter = out[2].unwrap_or(NONE);
    if task_waiter != NONE {
        if let Some(receiver) = super::task::wakeup_callback_task(fn_val) {
            if crate::core::ops::identical(receiver, task_waiter) {
                value::instance_setattr_str(obj, FUT_TASK_WAITER, NONE);
                removed = 1;
            }
        }
    }
    let callbacks = out[1].unwrap_or(NONE);
    _roots.put(2, callbacks);
    if callbacks == NONE {
        let Some(single_fn) = out[3] else {
            return tagged_int(removed);
        };
        let single_ctx = out[4].unwrap_or(NONE);
        _roots.put(3, single_fn);
        _roots.put(4, single_ctx);
        if single_fn == fn_val {
            removed += 1;
            clear_single_callback_attrs(obj);
            return tagged_int(removed);
        }
        let equality = container::equals(single_fn, fn_val);
        if exc::pending() {
            return NONE;
        }
        if equality {
            removed += 1;
            // Mirror the list path: the snapshot decision overwrites any
            // re-entrant mutation the equality hook performed.
            value::instance_setattr_str(obj, FUT_CALLBACKS, NONE);
            clear_single_callback_attrs(obj);
            return tagged_int(removed);
        }
        if removed == 0 {
            return tagged_int(0);
        }
        let list = value::list_new(vec![single_fn, single_ctx]);
        _roots.put(2, list);
        value::instance_setattr_str(obj, FUT_CALLBACKS, list);
        clear_single_callback_attrs(obj);
        return tagged_int(removed);
    }
    let Some(items) = value::as_list(callbacks) else {
        return tagged_int(removed);
    };
    let pair_count = items.len() / 2;
    let mut kept: Vec<i64> = Vec::with_capacity(items.len());
    // Copy the list only before an equality hook can re-enter and mutate it.
    let mut snapshot: Option<Vec<i64>> = None;
    let mut index = 0;
    while index < pair_count {
        let (callback, context) = match &snapshot {
            Some(owned) => (owned[index * 2], owned[index * 2 + 1]),
            None => (items[index * 2], items[index * 2 + 1]),
        };
        let equal = if callback == fn_val {
            true
        } else {
            if snapshot.is_none() {
                snapshot = Some(items.to_vec());
            }
            let equality = container::equals(callback, fn_val);
            if exc::pending() {
                return NONE;
            }
            equality
        };
        if equal {
            removed += 1;
        } else {
            kept.push(callback);
            kept.push(context);
        }
        index += 1;
    }
    if removed == 0 {
        return tagged_int(0);
    }
    if kept.is_empty() {
        value::instance_setattr_str(obj, FUT_CALLBACKS, NONE);
    } else {
        let list = value::list_new(kept);
        _roots.put(2, list);
        value::instance_setattr_str(obj, FUT_CALLBACKS, list);
    }
    tagged_int(removed)
}

pub(crate) fn future_schedule_callbacks_internal(obj: i64) -> i64 {
    let root_buf = [obj, NONE, NONE, NONE, NONE, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    super::task::task_unregister_if_task(obj);

    let mut out = [None, None, None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[
            FUT_CALLBACKS,
            FUT_LOOP,
            FUT_TASK_WAITER,
            FUT_CALLBACK_FN,
            FUT_CALLBACK_CTX,
            FUT_STATE,
        ],
        &mut out,
    );
    let callbacks = out[0].unwrap_or(NONE);
    let task_waiter = out[2].unwrap_or(NONE);
    let loop_value = out[1].unwrap_or(NONE);
    let single_fn = out[3];
    let single_ctx = out[4].unwrap_or(NONE);
    let exact_done_task = out[5]
        .and_then(value::as_integer)
        .is_some_and(|state| state != FUTURE_PENDING)
        && super::task::is_exact_task(obj);
    _roots.put(1, loop_value);
    _roots.put(2, task_waiter);
    _roots.put(3, single_fn.unwrap_or(NONE));
    _roots.put(4, single_ctx);
    _roots.put(5, callbacks);
    if task_waiter != NONE {
        value::instance_setattr_str(obj, FUT_TASK_WAITER, NONE);
        let _ = super::task::schedule_task_wakeup(loop_value, task_waiter, obj);
        if exc::pending() {
            return NONE;
        }
    }
    if callbacks != NONE {
        value::instance_setattr_str(obj, FUT_CALLBACKS, NONE);
        let mut step_handle_reused = false;
        if let Some(items) = value::as_list(callbacks) {
            let mut index = 0;
            while index + 1 < items.len() {
                let callback = items[index];
                let context = items[index + 1];
                if super::task::try_schedule_cached_wakeup(loop_value, callback, obj, context)
                    .is_none()
                {
                    let mut scheduled = None;
                    if exact_done_task && !step_handle_reused {
                        if let Some(handle) = super::task::try_reuse_step_handle_for_done_callback(
                            loop_value, obj, callback, context,
                        ) {
                            step_handle_reused = true;
                            scheduled = Some(handle);
                        }
                    }
                    if scheduled.is_none() {
                        let _ = super::schedule_soon(loop_value, callback, obj, context);
                    }
                }
                if exc::pending() {
                    return NONE;
                }
                index += 2;
            }
        }
    } else if let Some(callback) = single_fn {
        clear_single_callback_attrs(obj);
        if super::task::try_schedule_cached_wakeup(loop_value, callback, obj, single_ctx).is_none() {
            let mut scheduled = None;
            if exact_done_task {
                if let Some(handle) = super::task::try_reuse_step_handle_for_done_callback(
                    loop_value, obj, callback, single_ctx,
                ) {
                    scheduled = Some(handle);
                }
            }
            if scheduled.is_none() {
                let _ = super::schedule_soon(loop_value, callback, obj, single_ctx);
            }
        }
        if exc::pending() {
            return NONE;
        }
    }
    NONE
}

pub(crate) fn future_awaited_by_add_internal(fut: i64, waiter: i64) -> i64 {
    let root_buf = [fut, waiter, NONE];
    let _roots = StackRootGuard::push(&root_buf);
    if !is_future_instance(fut) || !is_future_instance(waiter) {
        return NONE;
    }
    let current = value::instance_attr(fut, FUT_AWAITED_BY).unwrap_or(NONE);
    if current == NONE {
        value::instance_setattr_str(fut, FUT_AWAITED_BY, waiter);
        return NONE;
    }
    if value::is_plain_set(current) {
        let _ = container::set_add(current, waiter);
        return NONE;
    }
    let set = value::set_new(vec![current, waiter]);
    if exc::pending() {
        return NONE;
    }
    _roots.put(2, set);
    value::instance_setattr_str(fut, FUT_AWAITED_BY, set);
    NONE
}

pub(crate) fn future_awaited_by_discard_internal(fut: i64, waiter: i64) -> i64 {
    let root_buf = [fut, waiter];
    let _roots = StackRootGuard::push(&root_buf);
    if !is_future_instance(fut) || !is_future_instance(waiter) {
        return NONE;
    }
    let current = value::instance_attr(fut, FUT_AWAITED_BY).unwrap_or(NONE);
    if current == NONE {
        return NONE;
    }
    if current == waiter {
        value::instance_setattr_str(fut, FUT_AWAITED_BY, NONE);
        return NONE;
    }
    if value::is_plain_set(current) {
        let position = container::set_find_value(current, waiter);
        if exc::pending() {
            return NONE;
        }
        if let Some(position) = position {
            if let Some(mut data) = value::set_data_mut(current) {
                data.remove(position);
            }
        }
    }
    NONE
}

pub(crate) fn future_awaited_by_get(obj: i64) -> i64 {
    let current = value::instance_attr(obj, FUT_AWAITED_BY).unwrap_or(NONE);
    if current == NONE {
        return NONE;
    }
    let root_buf = [obj, current];
    let _roots = StackRootGuard::push(&root_buf);
    if value::is_plain_set(current) {
        value::frozenset_from_set(current)
    } else {
        value::frozenset_new(vec![current])
    }
}

pub(crate) fn future_blocking_get(obj: i64) -> i64 {
    if future_loop_and_blocking(obj).1 {
        TRUE
    } else {
        FALSE
    }
}

pub(crate) fn future_blocking_set(obj: i64, value: i64) -> i64 {
    let root_buf = [obj, value];
    let _roots = StackRootGuard::push(&root_buf);
    if !ensure_alive_runtime(obj) {
        return NONE;
    }
    let is_true = value::truthy(value);
    if exc::pending() {
        return NONE;
    }
    value::instance_setattr_str(obj, FUT_BLOCKING, if is_true { TRUE } else { FALSE });
    NONE
}

pub(crate) fn future_log_traceback_get(obj: i64) -> i64 {
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_LOG_TB], &mut out);
    if !out[0].is_some_and(|item| item != NONE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    if out[1] == Some(TRUE) {
        TRUE
    } else {
        FALSE
    }
}

pub(crate) fn future_log_traceback_set(obj: i64, value: i64) -> i64 {
    let root_buf = [obj, value];
    let _roots = StackRootGuard::push(&root_buf);
    let is_true = value::truthy(value);
    if exc::pending() {
        return NONE;
    }
    if is_true {
        return exc::raise_with_message(VALUE_ERROR, "_log_traceback can only be set to False");
    }
    value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
    NONE
}

pub(crate) fn future_get_loop_internal(obj: i64) -> i64 {
    let (loop_value, _) = future_state_and_loop(obj);
    if loop_value == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    loop_value
}

fn call_soon_with_context(loop_value: i64, callback: i64, arg: i64, context: i64) -> i64 {
    super::schedule_soon(loop_value, callback, arg, context)
}

// -------------------------------------------------------------------------
// Future class
// -------------------------------------------------------------------------

pub(crate) fn future_class() -> i64 {
    if let Some(cached) = cached_future_class() {
        return cached;
    }
    let _roots = RootGuard::new(&[]);

    let methods = vec![
        normal_method(
            "__init__",
            "_asyncio_future_init",
            future_init_entry,
            vec![self_parameter(), kw_only_parameter("loop", Some(NONE))],
        ),
        normal_method(
            "cancel",
            "_asyncio_future_cancel",
            future_cancel_entry,
            vec![self_parameter(), optional_positional_parameter("msg")],
        ),
        normal_method(
            "cancelled",
            "_asyncio_future_cancelled",
            future_cancelled_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "done",
            "_asyncio_future_done",
            future_done_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "result",
            "_asyncio_future_result",
            future_result_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "exception",
            "_asyncio_future_exception",
            future_exception_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "set_result",
            "_asyncio_future_set_result",
            future_set_result_entry,
            vec![self_parameter(), pos_only_parameter("result")],
        ),
        normal_method(
            "set_exception",
            "_asyncio_future_set_exception",
            future_set_exception_entry,
            vec![self_parameter(), pos_only_parameter("exception")],
        ),
        normal_method(
            "add_done_callback",
            "_asyncio_future_add_done_callback",
            future_add_done_callback_entry,
            vec![
                self_parameter(),
                pos_only_parameter("fn"),
                kw_only_parameter("context", Some(NONE)),
            ],
        ),
        normal_method(
            "remove_done_callback",
            "_asyncio_future_remove_done_callback",
            future_remove_done_callback_entry,
            vec![self_parameter(), pos_only_parameter("fn")],
        ),
        normal_method(
            "get_loop",
            "_asyncio_future_get_loop",
            future_get_loop_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "_make_cancelled_error",
            "_asyncio_future_make_cancelled_error",
            future_make_cancelled_error_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "__await__",
            "_asyncio_future_await",
            future_await_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "__iter__",
            "_asyncio_future_iter",
            future_iter_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "__repr__",
            "_asyncio_future_repr",
            future_repr_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "__del__",
            "_asyncio_future_del",
            future_del_entry,
            vec![self_parameter()],
        ),
        class_method(
            "__class_getitem__",
            "_asyncio_future_class_getitem",
            2,
            future_class_getitem_entry,
            vec![
                positional_parameter("cls"),
                positional_parameter("item"),
            ],
            MethodKind::Classmethod,
        ),
    ];

    let get_state = property_getter("_asyncio_future_state_get", future_state_get_entry);
    let get_result = property_getter("_asyncio_future_result_get", future_result_get_entry);
    let get_exception = property_getter("_asyncio_future_exception_get", future_exception_get_entry);
    let get_loop = property_getter("_asyncio_future_loop_get", future_loop_get_entry);
    let get_callbacks = property_getter("_asyncio_future_callbacks_get", future_callbacks_get_entry);
    let get_log_tb = property_getter(
        "_asyncio_future_log_traceback_get",
        future_log_traceback_get_entry,
    );
    let set_log_tb = property_setter(
        "_asyncio_future_log_traceback_set",
        future_log_traceback_set_entry,
    );
    let get_source_tb = property_getter(
        "_asyncio_future_source_traceback_get",
        future_source_traceback_get_entry,
    );
    let get_cancel_msg = property_getter(
        "_asyncio_future_cancel_message_get",
        future_cancel_message_get_entry,
    );
    let set_cancel_msg = property_setter(
        "_asyncio_future_cancel_message_set",
        future_cancel_message_set_entry,
    );
    let get_blocking = property_getter("_asyncio_future_blocking_get", future_blocking_get_entry);
    let set_blocking = property_setter("_asyncio_future_blocking_set", future_blocking_set_entry);
    let get_awaited_by = property_getter(
        "_asyncio_future_awaited_by_get",
        future_awaited_by_get_entry,
    );

    let attrs = vec![
        (
            "__module__".to_string(),
            value::str_alloc("_asyncio".to_string()),
        ),
        property_attribute("_state", get_state, NONE),
        property_attribute("_result", get_result, NONE),
        property_attribute("_exception", get_exception, NONE),
        property_attribute("_loop", get_loop, NONE),
        property_attribute("_callbacks", get_callbacks, NONE),
        property_attribute("_log_traceback", get_log_tb, set_log_tb),
        property_attribute("_source_traceback", get_source_tb, NONE),
        property_attribute("_cancel_message", get_cancel_msg, set_cancel_msg),
        property_attribute("_asyncio_future_blocking", get_blocking, set_blocking),
        property_attribute("_asyncio_awaited_by", get_awaited_by, NONE),
    ];

    let class = value::class_new_full("Future".to_string(), NONE, methods, attrs);
    if class != NONE && !exc::pending() {
        globals::registry_set(FUTURE_KEY, class);
        FUTURE_CLASS_CACHE.with(|cell| cell.set((heap::generation(), class)));
    }
    class
}

extern "C" fn future_class_getitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the classmethod binder passes `[cls, item]`.
    let (class, item) = unsafe { (*argv, *argv.add(1)) };
    crate::modules::typing::generic_alias_of_class(class, item)
}

extern "C" fn future_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, loop]`.
    let (obj, loop_arg) = unsafe { (*argv, *argv.add(1)) };
    future_init_internal(obj, loop_arg)
}

extern "C" fn future_cancel_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, msg]`.
    let (obj, msg) = unsafe { (*argv, *argv.add(1)) };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value == NONE {
        let _ = ensure_alive_runtime(obj);
        return NONE;
    }
    if state != FUTURE_PENDING {
        value::instance_setattr_str(obj, FUT_LOG_TB, FALSE);
        return FALSE;
    }
    future_cancel_pending(obj, msg)
}

extern "C" fn future_cancelled_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value != NONE && state == FUTURE_CANCELLED {
        TRUE
    } else {
        FALSE
    }
}

extern "C" fn future_done_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value == NONE || state == FUTURE_PENDING {
        FALSE
    } else {
        TRUE
    }
}

extern "C" fn future_result_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_get_result_internal(unsafe { *argv })
}

extern "C" fn future_exception_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_get_exception_internal(unsafe { *argv })
}

extern "C" fn future_set_result_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, result]`.
    let (obj, result) = unsafe { (*argv, *argv.add(1)) };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value == NONE {
        let _ = ensure_alive_runtime(obj);
        return NONE;
    }
    if state != FUTURE_PENDING {
        return raise_invalid_state("invalid state");
    }
    future_set_result_pending(obj, result)
}

extern "C" fn future_set_exception_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, exception]`.
    let (obj, exception) = unsafe { (*argv, *argv.add(1)) };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value == NONE {
        let _ = ensure_alive_runtime(obj);
        return NONE;
    }
    if state != FUTURE_PENDING {
        return raise_invalid_state("invalid state");
    }
    future_set_exception_pending(obj, exception)
}

extern "C" fn future_add_done_callback_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, fn, context]`.
    let (obj, fn_val, context) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    future_add_done_callback_internal(obj, fn_val, context)
}

extern "C" fn future_remove_done_callback_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, fn]`.
    let (obj, fn_val) = unsafe { (*argv, *argv.add(1)) };
    future_remove_done_callback_internal(obj, fn_val)
}

extern "C" fn future_get_loop_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_get_loop_internal(unsafe { *argv })
}

extern "C" fn future_make_cancelled_error_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_make_cancelled_error_internal(unsafe { *argv })
}

extern "C" fn future_await_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_iter_new(unsafe { *argv })
}

extern "C" fn future_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_iter_new(unsafe { *argv })
}

pub(super) extern "C" fn future_del_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_finalize_internal(unsafe { *argv })
}

extern "C" fn future_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let obj = unsafe { *argv };
    if !ensure_alive_runtime(obj) {
        return NONE;
    }
    let _roots = RootGuard::new(&[obj]);
    let repr_function = crate::modules::module_get_by_name("asyncio.base_futures", "_future_repr");
    if exc::pending() {
        exc::clear();
    } else if repr_function != NONE {
        heap::push_scoped_root(repr_function);
        return crate::builtins::call(repr_function, 1, &obj);
    }
    let state = future_state(obj);
    let label = match state {
        FUTURE_CANCELLED => "cancelled",
        FUTURE_FINISHED => "finished",
        _ => "pending",
    };
    let name = value::instance_class_value(obj)
        .and_then(value::class_display_name)
        .unwrap_or("Future")
        .to_string();
    value::str_alloc(format!("<{name} {label}>"))
}

// -------------------------------------------------------------------------
// Future properties
// -------------------------------------------------------------------------

extern "C" fn future_state_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    let (loop_value, state) = future_state_and_loop(obj);
    if loop_value == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    let label = match state {
        FUTURE_CANCELLED => "CANCELLED",
        FUTURE_FINISHED => "FINISHED",
        _ => "PENDING",
    };
    value::str_alloc(label.to_string())
}

extern "C" fn future_result_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_RESULT], &mut out);
    if !out[0].is_some_and(|item| item != NONE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    out[1].unwrap_or(NONE)
}

extern "C" fn future_exception_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_EXCEPTION], &mut out);
    if !out[0].is_some_and(|item| item != NONE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    out[1].unwrap_or(NONE)
}

extern "C" fn future_loop_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    value::instance_attr(obj, FUT_LOOP).unwrap_or(NONE)
}

extern "C" fn future_callbacks_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    let mut out = [None, None, None, None];
    value::instance_get_attrs(
        obj,
        &[FUT_LOOP, FUT_CALLBACKS, FUT_CALLBACK_FN, FUT_CALLBACK_CTX],
        &mut out,
    );
    if !out[0].is_some_and(|item| item != NONE) {
        return exc::raise_with_message(RUNTIME_ERROR, "Future object is not initialized.");
    }
    let callbacks = out[1].unwrap_or(NONE);
    if callbacks == NONE {
        let Some(single_fn) = out[2] else {
            return NONE;
        };
        let single_ctx = out[3].unwrap_or(NONE);
        let root_buf = [obj, single_fn, single_ctx, NONE];
        let _roots = StackRootGuard::push(&root_buf);
        let tuple = value::tuple_new(vec![single_fn, single_ctx]);
        _roots.put(3, tuple);
        return value::list_new(vec![tuple]);
    }
    let root_buf = [obj, callbacks];
    let _roots = StackRootGuard::push(&root_buf);
    let Some(items) = value::as_list(callbacks) else {
        return NONE;
    };
    let mut tuples = Vec::with_capacity(items.len() / 2);
    let mut index = 0;
    let tuple_mark = heap::root_values(&[]);
    while index + 1 < items.len() {
        let tuple = value::tuple_new(vec![items[index], items[index + 1]]);
        heap::push_scoped_root(tuple);
        tuples.push(tuple);
        index += 2;
    }
    let result = value::list_new(tuples);
    heap::release_roots(tuple_mark);
    result
}

extern "C" fn future_log_traceback_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    future_log_traceback_get(unsafe { *argv })
}

extern "C" fn future_log_traceback_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self, value]`.
    let (obj, value) = unsafe { (*argv, *argv.add(1)) };
    future_log_traceback_set(obj, value)
}

extern "C" fn future_source_traceback_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    let obj = unsafe { *argv };
    let mut out = [None, None];
    value::instance_get_attrs(obj, &[FUT_LOOP, FUT_SOURCE_TB], &mut out);
    if !out[0].is_some_and(|item| item != NONE) {
        return NONE;
    }
    out[1].unwrap_or(NONE)
}

extern "C" fn future_cancel_message_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    value::instance_attr(unsafe { *argv }, FUT_CANCEL_MSG).unwrap_or(NONE)
}

extern "C" fn future_cancel_message_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self, value]`.
    let (obj, value) = unsafe { (*argv, *argv.add(1)) };
    future_set_cancel_message(obj, value)
}

extern "C" fn future_blocking_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    future_blocking_get(unsafe { *argv })
}

extern "C" fn future_blocking_set_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self, value]`.
    let (obj, value) = unsafe { (*argv, *argv.add(1)) };
    future_blocking_set(obj, value)
}

extern "C" fn future_awaited_by_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `[self]`.
    future_awaited_by_get(unsafe { *argv })
}

// -------------------------------------------------------------------------
// FutureIter class
// -------------------------------------------------------------------------

fn future_iter_class() -> i64 {
    if let Some(cached) = globals::registry_get(FUTURE_ITER_KEY) {
        return cached;
    }
    let _roots = RootGuard::new(&[]);
    let methods = vec![
        normal_method(
            "__iter__",
            "_asyncio_future_iter_iter",
            future_iter_iter_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "__next__",
            "_asyncio_future_iter_next",
            future_iter_next_entry,
            vec![self_parameter()],
        ),
        normal_method(
            "send",
            "_asyncio_future_iter_send",
            future_iter_send_entry,
            vec![self_parameter(), positional_parameter("value")],
        ),
        normal_method(
            "throw",
            "_asyncio_future_iter_throw",
            future_iter_throw_entry,
            vec![self_parameter(), vararg_parameter("args")],
        ),
        normal_method(
            "close",
            "_asyncio_future_iter_close",
            future_iter_close_entry,
            vec![self_parameter()],
        ),
    ];
    let attrs = vec![(
        "__module__".to_string(),
        value::str_alloc("_asyncio".to_string()),
    )];
    let class = value::class_new_full("FutureIter".to_string(), NONE, methods, attrs);
    if class != NONE && !exc::pending() {
        globals::registry_set(FUTURE_ITER_KEY, class);
    }
    class
}

fn future_iter_new(fut: i64) -> i64 {
    let _roots = RootGuard::new(&[fut]);
    if !ensure_alive_runtime(fut) {
        return NONE;
    }
    let class = future_iter_class();
    if exc::pending() {
        return NONE;
    }
    if class == NONE {
        return exc::raise_with_message(RUNTIME_ERROR, "FutureIter class unavailable");
    }
    heap::push_scoped_root(class);
    let iterator = value::instance_new(class);
    heap::push_scoped_root(iterator);
    value::instance_setattr_str(iterator, FUTURE_ITER_FUTURE, fut);
    iterator
}

fn future_iter_future(iterator: i64) -> i64 {
    value::instance_attr(iterator, FUTURE_ITER_FUTURE).unwrap_or(NONE)
}

fn future_iter_step(iterator: i64) -> i64 {
    let future = future_iter_future(iterator);
    if future == NONE {
        return exc::raise_stop_iteration(NONE);
    }
    let _roots = RootGuard::new(&[iterator, future]);
    let state = future_state(future);
    if state == FUTURE_PENDING {
        if future_blocking_get(future) != TRUE {
            value::instance_setattr_str(future, FUT_BLOCKING, TRUE);
            return future;
        }
        return exc::raise_with_message(RUNTIME_ERROR, "await wasn't used with future");
    }
    let result = future_get_result_internal(future);
    if exc::pending() {
        return NONE;
    }
    exc::raise_stop_iteration(result)
}

extern "C" fn future_iter_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    unsafe { *argv }
}

extern "C" fn future_iter_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    future_iter_step(unsafe { *argv })
}

extern "C" fn future_iter_send_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, value]`.
    future_iter_step(unsafe { *argv })
}

extern "C" fn future_iter_close_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let iterator = unsafe { *argv };
    value::instance_setattr_str(iterator, FUTURE_ITER_FUTURE, NONE);
    NONE
}

extern "C" fn future_iter_throw_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, args]` where args is the vararg list.
    let (iterator, args) = unsafe { (*argv, *argv.add(1)) };
    future_iter_throw(iterator, args)
}

fn future_iter_throw(iterator: i64, args: i64) -> i64 {
    let _roots = RootGuard::new(&[iterator, args]);
    let items: Vec<i64> = if let Some(list) = value::as_list(args) {
        list.to_vec()
    } else if let Some(tuple) = value::as_tuple(args) {
        tuple.to_vec()
    } else {
        Vec::new()
    };
    let nargs = items.len();
    if nargs == 0 {
        return exc::raise_with_message(TYPE_ERROR, "throw expected at least 1 argument, got 0");
    }
    if nargs > 3 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("throw expected at most 3 arguments, got {nargs}"),
        );
    }
    if nargs > 1 {
        let _ = crate::modules::warnings::warn_category(
            "the (type, exc, tb) signature of throw() is deprecated, \
             use the single-arg signature instead.",
            exc::DEPRECATION_WARNING,
        );
        if exc::pending() {
            return NONE;
        }
    }

    let exception_type = items[0];
    let exc_value = if nargs >= 2 { items[1] } else { NONE };
    let traceback = if nargs == 3 { items[2] } else { NONE };
    if traceback != NONE && !exc::is_traceback(traceback) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "throw() third argument must be a traceback",
        );
    }

    let exception_value;
    if value::exception_data(exception_type).is_some() {
        if exc_value != NONE {
            return exc::raise_with_message(
                TYPE_ERROR,
                "instance exception may not have a separate value",
            );
        }
        if traceback != NONE {
            exc::set_exception_traceback(exception_type, traceback);
        }
        exception_value = exception_type;
        heap::push_scoped_root(exception_value);
    } else if exc::is_exception_class(exception_type) {
        let mut candidate = NONE;
        let mut reused = false;
        if exc_value != NONE && value::exception_data(exc_value).is_some() {
            let matches = crate::builtins::isinstance(exc_value, exception_type);
            if exc::pending() {
                return NONE;
            }
            if value::truthy(matches) {
                candidate = exc_value;
                reused = true;
            }
        }
        if !reused {
            candidate = if exc_value == NONE {
                crate::builtins::call(exception_type, 0, std::ptr::null())
            } else if let Some(tuple) = value::as_tuple(exc_value) {
                let arguments = tuple.to_vec();
                crate::builtins::call(exception_type, arguments.len(), arguments.as_ptr())
            } else {
                crate::builtins::call(exception_type, 1, &exc_value)
            };
            if exc::pending() {
                return NONE;
            }
            if value::exception_data(candidate).is_none() {
                let returned = if value::as_class(candidate).is_some() {
                    "type".to_string()
                } else {
                    value::type_name_of(candidate)
                };
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "calling {} should have returned an instance of BaseException, not {returned}",
                        value::repr(exception_type)
                    ),
                );
            }
        }
        if traceback != NONE {
            exc::set_exception_traceback(candidate, traceback);
        }
        heap::push_scoped_root(candidate);
        exception_value = candidate;
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "exceptions must be classes deriving BaseException or instances of such a class",
        );
    }

    value::instance_setattr_str(iterator, FUTURE_ITER_FUTURE, NONE);
    exc::raise_value(exception_value)
}

// -------------------------------------------------------------------------
// Module-level helpers
// -------------------------------------------------------------------------

extern "C" fn future_add_to_awaited_by_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[fut, waiter]`.
    let (fut, waiter) = unsafe { (*argv, *argv.add(1)) };
    future_awaited_by_add_internal(fut, waiter)
}

extern "C" fn future_discard_from_awaited_by_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[fut, waiter]`.
    let (fut, waiter) = unsafe { (*argv, *argv.add(1)) };
    future_awaited_by_discard_internal(fut, waiter)
}

pub(crate) fn module_value(name: &str) -> Option<i64> {
    match name {
        "Future" => Some(future_class()),
        "future_add_to_awaited_by" => Some(cached_module_function(
            "future_add_to_awaited_by",
            future_add_to_awaited_by_entry,
            vec![positional_parameter("fut"), positional_parameter("waiter")],
        )),
        "future_discard_from_awaited_by" => Some(cached_module_function(
            "future_discard_from_awaited_by",
            future_discard_from_awaited_by_entry,
            vec![positional_parameter("fut"), positional_parameter("waiter")],
        )),
        _ => None,
    }
}

pub(crate) fn call(function: &str, args: &[i64]) -> Option<i64> {
    let fut = args.first().copied().unwrap_or(NONE);
    let waiter = args.get(1).copied().unwrap_or(NONE);
    match function {
        "future_add_to_awaited_by" => Some(future_awaited_by_add_internal(fut, waiter)),
        "future_discard_from_awaited_by" => {
            Some(future_awaited_by_discard_internal(fut, waiter))
        }
        _ => None,
    }
}

// -------------------------------------------------------------------------
// Instance/class predicates
// -------------------------------------------------------------------------

pub(crate) fn is_future_instance(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    if let Some(future) = cached_future_class() {
        return value::is_subclass_of(class, future);
    }
    let _roots = RootGuard::new(&[obj, class]);
    let future = future_class();
    value::is_subclass_of(class, future)
}

pub(crate) fn is_exact_future(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    if let Some(future) = cached_future_class() {
        return class == future;
    }
    let _roots = RootGuard::new(&[obj, class]);
    class == future_class()
}

pub(crate) fn future_class_is(class: i64) -> bool {
    if value::as_class(class).is_none() {
        return false;
    }
    if let Some(future) = cached_future_class() {
        return value::is_subclass_of(class, future);
    }
    let _roots = RootGuard::new(&[class]);
    let future = future_class();
    value::is_subclass_of(class, future)
}

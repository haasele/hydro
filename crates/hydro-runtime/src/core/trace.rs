//! Per-thread trace/profile callbacks and coroutine origin tracking.
//!
//! CPython keeps the `sys.settrace`/`sys.setprofile` callbacks and the
//! coroutine origin-tracking depth in the thread state. Hydro's generated code
//! has no interpreted bytecode, but every activation still crosses the
//! `hydro_frame_bind`/`hydro_set_line`/`hydro_frame_leave` runtime boundary,
//! and generators/coroutines cross the fiber resume/suspend boundary. Those
//! boundaries are the real event sources: a `call` event is dispatched once an
//! activation has published its code metadata, a `line` event when generated
//! code reports a new source line, and a `return` event before the activation
//! is popped. An activation that leaves with an exception in flight reports an
//! `exception` event before its `return`. Native calls report CPython's
//! `c_call`/`c_return`/`c_exception` events through [`c_call_event`] and its
//! siblings; no `opcode` event exists because there is no bytecode.
//!
//! Events are only delivered while the global callback is installed and the
//! runtime is not already inside a callback: CPython suspends tracing/profiling
//! for the duration of the callback, and tracing the tracer would recurse
//! forever. The event sequence itself is never invented.
//!
//! The callbacks and the origin depth are per-thread, matching CPython's
//! thread state; [`reset`] drops them with the rest of a program run's state.

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::core::exc::{self, FrameData};
use crate::core::value;
use crate::value::NONE;

/// One frame of a coroutine's creation site (`cr_origin` entry).
#[derive(Clone)]
pub(crate) struct OriginFrame {
    pub(crate) file: String,
    pub(crate) line: u32,
    pub(crate) name: String,
}

thread_local! {
    /// The installed `sys.settrace` callback, or `None`.
    static TRACE: Cell<i64> = const { Cell::new(NONE) };
    /// Persistent-root slot keeping [`TRACE`] reachable, or [`NO_ROOT`].
    static TRACE_ROOT: Cell<usize> = const { Cell::new(NO_ROOT) };
    /// The installed `sys.setprofile` callback, or `None`.
    static PROFILE: Cell<i64> = const { Cell::new(NONE) };
    /// Persistent-root slot keeping [`PROFILE`] reachable, or [`NO_ROOT`].
    static PROFILE_ROOT: Cell<usize> = const { Cell::new(NO_ROOT) };
    /// Installed hook presence and active-callback nesting in one word so
    /// every event check needs a single TLS load:
    /// `flags = state & 3` (`ANY` installed, `TRACE` installed) and
    /// `callback depth = state >> 2` (non-zero suppresses nested events).
    static HOOK_STATE: Cell<u32> = const { Cell::new(0) };
    /// `sys.set_coroutine_origin_tracking_depth`'s per-thread depth.
    static ORIGIN_DEPTH: Cell<i64> = const { Cell::new(0) };
}

const HOOK_ANY: u32 = 1;
const HOOK_TRACE: u32 = 2;
const HOOK_DEPTH_SHIFT: u32 = 2;
const HOOK_FLAGS_MASK: u32 = HOOK_ANY | HOOK_TRACE;
const HOOK_DEPTH_MAX: u32 = u32::MAX >> HOOK_DEPTH_SHIFT;
/// Exact idle state with a trace hook installed (and no callback running).
const HOOK_TRACE_IDLE: u32 = HOOK_ANY | HOOK_TRACE;

/// Sentinel for "this thread registration owns no persistent root".
///
/// [`crate::heap::add_persistent_root`] returns this outside the runtime, and
/// both root setters would reject it, so every use is guarded.
const NO_ROOT: usize = usize::MAX;

/// Drops every per-thread tracing value. Called from [`exc::init`] before the
/// heap that owns the callback objects is freed.
pub(crate) fn reset() {
    // The heap is about to be freed, so the slots (and the objects they pin)
    // are gone with it; there is nothing to release here.
    let trace_installed = TRACE.with(|slot| {
        let previous = slot.get();
        slot.set(NONE);
        previous != NONE
    });
    let profile_installed = PROFILE.with(|slot| {
        let previous = slot.get();
        slot.set(NONE);
        previous != NONE
    });
    let installed =
        (if trace_installed { 1i64 } else { 0 }) + (if profile_installed { 1i64 } else { 0 });
    if installed != 0 {
        crate::abi::adjust_trace_line_active(-installed);
    }
    TRACE_ROOT.with(|slot| slot.set(NO_ROOT));
    PROFILE_ROOT.with(|slot| slot.set(NO_ROOT));
    HOOK_STATE.with(|slot| slot.set(0));
    ORIGIN_DEPTH.with(|slot| slot.set(0));
    C_EVENT_DEPTH.with(|slot| slot.set(0));
    EXCEPTION_REPORTED.with(|seen| seen.borrow_mut().clear());
}

#[inline]
fn in_hook() -> bool {
    (HOOK_STATE.with(Cell::get) >> HOOK_DEPTH_SHIFT) != 0
}

#[inline]
fn update_hook_state(flags: u32) {
    HOOK_STATE.with(|cell| {
        let depth = cell.get() >> HOOK_DEPTH_SHIFT;
        cell.set((depth << HOOK_DEPTH_SHIFT) | (flags & HOOK_FLAGS_MASK));
    });
}

/// Whether a trace or profile callback is running on this thread.
///
/// CPython's `frame.f_lineno` setter accepts a new line only from inside a
/// trace function; merely attaching `f_trace` (or any other value) is not
/// enough, which is why the frame's `f_trace` slot cannot stand in for this.
pub(crate) fn hook_active() -> bool {
    in_hook()
}

/// Enters the hook state for a unit test that needs to model code running
/// inside a trace function.
#[cfg(test)]
pub(crate) fn test_hook_guard() -> impl Drop {
    HookGuard::enter()
}

/// Keeps event dispatch from re-entering the hook that is running.
struct HookGuard;

impl HookGuard {
    fn enter() -> Self {
        HOOK_STATE.with(|cell| {
            let state = cell.get();
            let depth = (state >> HOOK_DEPTH_SHIFT)
                .saturating_add(1)
                .min(HOOK_DEPTH_MAX);
            cell.set((state & HOOK_FLAGS_MASK) | (depth << HOOK_DEPTH_SHIFT));
        });
        HookGuard
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        HOOK_STATE.with(|cell| {
            let state = cell.get();
            let depth = (state >> HOOK_DEPTH_SHIFT).saturating_sub(1);
            cell.set((state & HOOK_FLAGS_MASK) | (depth << HOOK_DEPTH_SHIFT));
        });
    }
}

/// `sys.gettrace()`: the callback `settrace` installed for this thread.
#[inline]
pub(crate) fn gettrace() -> i64 {
    TRACE.with(Cell::get)
}

/// `sys.getprofile()`: the callback `setprofile` installed for this thread.
pub(crate) fn getprofile() -> i64 {
    PROFILE.with(Cell::get)
}

#[derive(Clone, Copy)]
enum Slot {
    Trace,
    Profile,
}

/// Whether `value` can be called, matching [`crate::builtins::call`]'s
/// dispatch rather than [`crate::builtins::callable`] (which omits instances
/// whose class defines `__call__`, the form `sys.setprofile(A())` uses).
fn is_callable(candidate: i64) -> bool {
    crate::builtins::callable(candidate) == value::TRUE
        || value::as_instance(candidate)
            .is_some_and(|instance| value::class_lookup(instance.class, "__call__").is_some())
}

/// Whether replacing `candidate` can run a `__del__` finalizer, which CPython
/// triggers immediately when the replaced callback loses its last reference.
fn has_finalizer(candidate: i64) -> bool {
    value::as_instance(candidate)
        .is_some_and(|instance| value::class_lookup(instance.class, "__del__").is_some())
}

fn install(slot: Slot, callback: i64) -> i64 {
    if callback != NONE && !is_callable(callback) {
        return exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!("'{}' object is not callable", value::type_name_of(callback)),
        );
    }
    let previous = match slot {
        Slot::Trace => TRACE.with(Cell::get),
        Slot::Profile => PROFILE.with(Cell::get),
    };
    if previous == callback {
        return NONE;
    }
    // CPython's decref can run the replaced callback's `__del__` here; that
    // finalizer may install another hook. A collection only runs it when the
    // object is actually unreachable, so collecting after the replacement
    // preserves CPython's ordering. Limit the pause to the rare
    // finalizer-bearing callback.
    let finalize_previous = previous != NONE && has_finalizer(previous);
    // A replaced callback must stop being rooted: CPython drops the old
    // callable here, and a `__del__` that installs another hook observes the
    // replacement. The slot is overwritten before anything can allocate.
    if previous != NONE {
        let root = match slot {
            Slot::Trace => TRACE_ROOT.with(Cell::get),
            Slot::Profile => PROFILE_ROOT.with(Cell::get),
        };
        if root != NO_ROOT {
            crate::heap::release_persistent_root(root, previous);
        }
        match slot {
            Slot::Trace => TRACE_ROOT.with(|cell| cell.set(NO_ROOT)),
            Slot::Profile => PROFILE_ROOT.with(|cell| cell.set(NO_ROOT)),
        }
    }
    match slot {
        Slot::Trace => TRACE.with(|cell| cell.set(callback)),
        Slot::Profile => PROFILE.with(|cell| cell.set(callback)),
    }
    crate::abi::adjust_trace_line_active(if previous == NONE && callback != NONE {
        1
    } else if previous != NONE && callback == NONE {
        -1
    } else {
        0
    });
    let trace_installed = TRACE.with(Cell::get) != NONE;
    let any_installed = trace_installed || PROFILE.with(Cell::get) != NONE;
    let flags =
        (if any_installed { HOOK_ANY } else { 0 }) | (if trace_installed { HOOK_TRACE } else { 0 });
    update_hook_state(flags);
    if callback != NONE {
        // The callback lives in Rust-side thread state the collector cannot
        // scan. A persistent slot (unlike a permanent root) can be released
        // when the hook is replaced or cleared.
        let root = crate::heap::add_persistent_root(callback);
        match slot {
            Slot::Trace => TRACE_ROOT.with(|cell| cell.set(root)),
            Slot::Profile => PROFILE_ROOT.with(|cell| cell.set(root)),
        }
    }
    if finalize_previous {
        crate::heap::collect();
    }
    NONE
}

/// `sys.settrace(function)`: install or clear (`None`) the thread's trace hook.
pub(crate) fn settrace(callback: i64) -> i64 {
    install(Slot::Trace, callback)
}

/// `sys.setprofile(function)`: install or clear the thread's profile hook.
pub(crate) fn setprofile(callback: i64) -> i64 {
    install(Slot::Profile, callback)
}

/// Whether new coroutines record where they were created on this thread.
pub(crate) fn tracks_coroutine_origin() -> bool {
    ORIGIN_DEPTH.with(Cell::get) != 0
}

/// `sys.get_coroutine_origin_tracking_depth()`.
pub(crate) fn coroutine_origin_depth() -> i64 {
    let depth = ORIGIN_DEPTH.with(Cell::get);
    value::encode_int(depth).unwrap_or_else(|| value::bigint_new(depth.into()))
}

/// `sys.set_coroutine_origin_tracking_depth(depth)`.
///
/// The depth is a C `int`: the argument converts like CPython's Argument
/// Clinic converter, a negative value is a `ValueError` and leaves the
/// previous depth untouched.
pub(crate) fn set_coroutine_origin_depth(argument: i64) -> i64 {
    let depth = if let Some(depth) = value::as_integer(argument) {
        depth
    } else if value::to_bigint(argument).is_some() {
        return exc::raise_with_message(
            crate::exc::OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        );
    } else {
        return exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        );
    };
    if depth < 0 {
        return exc::raise_with_message(crate::exc::VALUE_ERROR, "depth must be >= 0");
    }
    if depth > i64::from(i32::MAX) {
        return exc::raise_with_message(
            crate::exc::OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        );
    }
    ORIGIN_DEPTH.with(|slot| slot.set(depth));
    NONE
}

/// Captures the creating frames of a coroutine when origin tracking is on.
///
/// Returns `None` (the `cr_origin` value) when tracking is disabled; otherwise
/// the innermost `depth` activations, most recent first, as CPython's
/// `cr_origin` tuple.
#[inline]
pub(crate) fn capture_coroutine_origin() -> Option<Vec<OriginFrame>> {
    let depth = ORIGIN_DEPTH.with(Cell::get);
    if depth <= 0 {
        return None;
    }
    let frames = exc::origin_frames(depth as usize);
    if frames.is_empty() {
        return None;
    }
    Some(
        frames
            .into_iter()
            .map(|(file, line, name)| OriginFrame { file, line, name })
            .collect(),
    )
}

/// Builds the Python `cr_origin` tuple from captured frames.
///
/// The tuple is allocated once and cached on the fiber; every allocation is
/// rooted until the tuple owns it.
pub(crate) fn origin_tuple(origin: &[OriginFrame]) -> i64 {
    let start = crate::heap::root_values(&[]);
    let mut items = Vec::with_capacity(origin.len());
    for frame in origin {
        let file = value::str_alloc(frame.file.clone());
        let name = value::str_alloc(frame.name.clone());
        let line = value::encode_int(i64::from(frame.line))
            .unwrap_or_else(|| value::bigint_new(i64::from(frame.line).into()));
        crate::heap::push_scoped_root(file);
        crate::heap::push_scoped_root(name);
        crate::heap::push_scoped_root(line);
        let entry = value::tuple_new(vec![file, line, name]);
        crate::heap::push_scoped_root(entry);
        items.push(entry);
    }
    let tuple = value::tuple_new(items);
    crate::heap::push_scoped_root(tuple);
    crate::heap::release_roots(start);
    tuple
}

/// Runs one callback with the current pending exception parked, then restores
/// it. A callback may raise; its exception replaces the parked one, exactly
/// like a trace function failing while a frame unwinds.
///
/// CPython's `trace_trampoline`/`profile_trampoline` uninstall the hook when
/// the callback raises (`_PyEval_SetTrace/Profile(NULL)`; the trace trampoline
/// also clears the frame's `f_trace`). The raising exception still propagates,
/// but no later event is delivered to the same or any other frame.
fn invoke(slot: Slot, callback: i64, data: &Arc<FrameData>, event: &[u8], argument: i64) -> i64 {
    let frame = exc::frame_object(data.clone());
    let event = value::str_from_bytes(event);
    let start = crate::heap::root_values(&[callback, frame, event, argument]);
    // The callback runs with its own exception state. Keep the caller's
    // pending exception (and its GC root) owned here meanwhile.
    let saved = exc::take_pending_value();
    let saved_root = (saved != NONE).then(|| crate::heap::root_values(&[saved]));
    let _guard = HookGuard::enter();
    let mut argv = [frame, event, argument];
    let result = crate::builtins::call(callback, argv.len(), argv.as_mut_ptr());
    drop(_guard);
    let raised = exc::take_pending_value();
    if raised != NONE {
        // Only the slot that raised is uninstalled; a trace callback that
        // fails also drops this frame's local trace function.
        if matches!(slot, Slot::Trace) {
            *data
                .trace
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = NONE;
        }
        install(slot, NONE);
        exc::restore_pending_value(raised);
    } else {
        exc::restore_pending_value(saved);
    }
    if let Some(root) = saved_root {
        crate::heap::release_roots(root);
    }
    crate::heap::release_roots(start);
    result
}

/// Dispatches a `call` event for an activation whose metadata is available.
///
/// The trace callback's return value becomes the frame's local trace function
/// (`f_trace`), which drives the later `line`/`return` events; `None` stops
/// tracing that frame exactly like CPython.
pub(crate) fn call_event_for(data: Option<Arc<FrameData>>) {
    if !hooks_active() {
        return;
    }
    dispatch_call_event(data);
}

/// Dispatches a `call` event for an activation whose metadata is available,
/// with the hook-state check already done by the caller.
#[cold]
#[inline(never)]
fn dispatch_call_event(data: Option<Arc<FrameData>>) {
    let trace = gettrace();
    let profile = getprofile();
    if trace == NONE && profile == NONE {
        return;
    }
    let Some(data) = data else {
        return;
    };
    let in_flight = exc::pending_value();
    if profile != NONE {
        let _ = invoke(Slot::Profile, profile, &data, b"call", NONE);
        if exc::pending_value() != in_flight {
            return;
        }
    }
    if trace != NONE {
        let local = invoke(Slot::Trace, trace, &data, b"call", NONE);
        if exc::pending_value() != in_flight {
            // A raising trace function's exception must not be reported back
            // to the same frame while it unwinds.
            mark_exception(&data, exc::pending_value());
            return;
        }
        if local != NONE {
            // Deduplicated permanent root: the same callback value is returned
            // on every call event, so a plain root push would grow without
            // bound.
            crate::heap::add_thread_root(local);
        }
        *data
            .trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = local;
    }
}

/// Whether a trace or profile hook could be interested in events on this
/// thread right now.
///
/// Checking the thread-local hook slots before touching the activation chain
/// keeps the no-hook hot path free of frame materialisation and string
/// decoding.
#[inline]
pub(crate) fn hooks_active() -> bool {
    let state = HOOK_STATE.with(Cell::get);
    state == HOOK_ANY || state == HOOK_TRACE_IDLE
}

/// Dispatches a `call` event for the innermost activation on this thread.
///
/// The inline shell only reads the global trace-active counter; with no hook
/// installed on any thread the call returns after one relaxed atomic load.
#[inline]
pub(crate) fn call_event() {
    if crate::abi::trace_line_active() {
        call_event_slow();
    }
}

#[cold]
#[inline(never)]
fn call_event_slow() {
    if !hooks_active() {
        return;
    }
    let data = exc::top_frame();
    dispatch_call_event(data);
}

/// Dispatches a `line` event for the innermost activation.
///
/// Only the frame's local trace function runs; a frame whose `f_trace` is
/// `None` (the call callback returned `None`) receives no line events.
#[inline]
pub(crate) fn line_event() {
    // The inline shell only reads the global trace-active counter; the exact
    // per-thread hook-state check and dispatch stay out of line.
    if crate::abi::trace_line_active() {
        line_event_slow();
    }
}

#[inline(never)]
fn line_event_slow() {
    // `line` events only exist for the trace hook; with no trace hook (or a
    // callback running) return before touching the activation chain.
    if HOOK_STATE.with(Cell::get) != HOOK_TRACE_IDLE {
        return;
    }
    let Some(data) = exc::top_frame() else {
        return;
    };
    if !data.trace_lines.load(Ordering::Relaxed) {
        return;
    }
    let local = *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if local == NONE {
        return;
    }
    let in_flight = exc::pending_value();
    let next = invoke(Slot::Trace, local, &data, b"line", NONE);
    if exc::pending_value() != in_flight {
        mark_exception(&data, exc::pending_value());
        return;
    }
    if next != NONE {
        crate::heap::add_thread_root(next);
    }
    *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
}

/// Dispatches a `return` event for the innermost activation.
///
/// `argument` is the yielded value for a generator suspension and `None`
/// elsewhere: generated code reports the ABI return value before the epilogue
/// pops the activation, but not as an argument of `hydro_frame_leave`.
///
/// The inline shell only reads the global trace-active counter; with no hook
/// installed on any thread the no-hook return path is one relaxed atomic load.
#[inline(always)]
pub(crate) fn return_event(argument: i64) {
    if crate::abi::trace_line_active() {
        return_event_slow(argument);
    }
}

#[cold]
#[inline(never)]
fn return_event_slow(argument: i64) {
    if !hooks_active() {
        return;
    }
    let trace = gettrace();
    let profile = getprofile();
    if trace == NONE && profile == NONE {
        return;
    }
    let Some(data) = exc::top_frame() else {
        return;
    };
    let _forget = ForgetException(&data);
    let mut local = *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // An activation unwinding with an exception in flight reports that
    // exception before its return. When an earlier hook (codegen's raise path)
    // already reported it, do not deliver it twice.
    let in_flight = exc::pending_value();
    if trace != NONE && local != NONE && in_flight != NONE && !exception_seen(&data, in_flight) {
        local = deliver_exception(&data, local, in_flight);
        if exc::pending_value() != in_flight {
            // The trace function raised: like CPython, the new exception
            // replaces the one the frame was unwinding.
            return;
        }
    }
    if in_hook() {
        return;
    }
    if profile != NONE {
        let _ = invoke(Slot::Profile, profile, &data, b"return", argument);
        if exc::pending_value() != in_flight {
            return;
        }
    }
    // The local trace function reports its own frame's return, never the
    // global one; a frame that disabled tracing gets no event.
    if trace != NONE && local != NONE {
        let _ = invoke(Slot::Trace, local, &data, b"return", argument);
    }
}

/// Clears an activation's "exception already reported" marker when the
/// activation leaves, including on the early returns of [`return_event`].
struct ForgetException<'a>(&'a Arc<FrameData>);

impl Drop for ForgetException<'_> {
    fn drop(&mut self) {
        forget_exception(self.0);
    }
}

/// Dispatches a `return` half of a generator/coroutine suspension.
pub(crate) fn suspend_event(yielded: i64) {
    if !hooks_active() {
        return;
    }
    return_event(yielded);
}

/// Dispatches an `exception` trace event for the innermost activation.
///
/// `exception` is the value being raised. The callback receives CPython's
/// `(type, value, traceback)` triple. Profile hooks never observe exception
/// events; the caller must invoke this from the instruction that raised, while
/// the raising activation is still the innermost one.
pub(crate) fn exception_event(exception: i64) {
    if exception == NONE || gettrace() == NONE || in_hook() {
        return;
    }
    let Some(data) = exc::top_frame() else {
        return;
    };
    let local = *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if local == NONE {
        return;
    }
    mark_exception(&data, exception);
    let in_flight = exc::pending_value();
    let next = deliver_exception(&data, local, exception);
    if exc::pending_value() != in_flight {
        mark_exception(&data, exc::pending_value());
        return;
    }
    if next != NONE {
        crate::heap::add_thread_root(next);
    }
    *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
}

/// Like [`exception_event`], but does nothing when this activation already
/// reported `exception`.
///
/// A runtime that observes a pending exception through a general
/// `pending()`/call-result check would otherwise deliver the same event again
/// for every probe. The raise site itself should still use
/// [`exception_event`] (a bare `raise` of the same object is a new event).
#[inline]
pub(crate) fn exception_event_once(exception: i64) {
    if exception == NONE || gettrace() == NONE || in_hook() {
        return;
    }
    let Some(data) = exc::top_frame() else {
        return;
    };
    if exception_seen(&data, exception) {
        return;
    }
    let local = *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if local == NONE {
        return;
    }
    exception_event(exception);
}

/// Delivers one `exception` event to `local` and returns its replacement
/// (`f_trace`). Both the exception and every temporary are rooted.
fn deliver_exception(data: &Arc<FrameData>, local: i64, exception: i64) -> i64 {
    let start = crate::heap::root_values(&[exception, local]);
    let type_ = if value::as_exc_instance(exception).is_some() {
        value::type_class(exception)
    } else {
        NONE
    };
    crate::heap::push_scoped_root(type_);
    let traceback = exc::exception_attr(exception, "__traceback__").unwrap_or(NONE);
    crate::heap::push_scoped_root(traceback);
    let argument = value::tuple_new(vec![type_, exception, traceback]);
    crate::heap::push_scoped_root(argument);
    let next = invoke(Slot::Trace, local, data, b"exception", argument);
    crate::heap::release_roots(start);
    next
}

thread_local! {
    /// `(activation, exception)` pairs already reported by
    /// [`exception_event`], keyed by the `FrameData` address. `return_event`
    /// consults it so unwinding the same exception does not report it twice,
    /// while a different exception raised later in the same frame still gets
    /// its event.
    static EXCEPTION_REPORTED: std::cell::RefCell<Vec<(usize, i64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn exception_seen(data: &Arc<FrameData>, exception: i64) -> bool {
    let key = Arc::as_ptr(data) as usize;
    EXCEPTION_REPORTED.with(|seen| {
        seen.borrow()
            .iter()
            .any(|&(frame, reported)| frame == key && reported == exception)
    })
}

fn mark_exception(data: &Arc<FrameData>, exception: i64) {
    let key = Arc::as_ptr(data) as usize;
    EXCEPTION_REPORTED.with(|seen| {
        let mut seen = seen.borrow_mut();
        if !seen
            .iter()
            .any(|&(frame, reported)| frame == key && reported == exception)
        {
            seen.push((key, exception));
        }
    });
}

fn forget_exception(data: &Arc<FrameData>) {
    let key = Arc::as_ptr(data) as usize;
    EXCEPTION_REPORTED.with(|seen| {
        seen.borrow_mut().retain(|&(frame, _)| frame != key);
    });
}

thread_local! {
    /// Non-zero while a `CALL_FUNCTION_EX`-style star call dispatches.
    ///
    /// CPython 3.14 profiles the callee of an instrumented
    /// `CALL_FUNCTION_EX` before unpacking the callable, so that call emits no
    /// `c_call`/`c_return` pair. Generated code runs the same operation
    /// through [`without_c_events`] to keep the observable event sequence
    /// identical.
    static C_EVENT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Runs a star-call dispatch with native `c_*` profile events suppressed.
pub(crate) fn without_c_events<T>(dispatch: impl FnOnce() -> T) -> T {
    C_EVENT_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
    let _guard = CEventGuard;
    dispatch()
}

struct CEventGuard;

impl Drop for CEventGuard {
    fn drop(&mut self) {
        C_EVENT_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

fn c_events_suppressed() -> bool {
    C_EVENT_DEPTH.with(Cell::get) != 0
}

/// `c_call`: a native (C) callable is about to run from the innermost frame.
///
/// The caller must invoke this from the native-call boundary; generated Python
/// frames report their own `call` event through [`call_event`] instead, so a
/// wrapper must not emit both. Only the profile hook observes `c_*` events.
pub(crate) fn c_call_event(callable: i64) {
    profile_c_event(b"c_call", callable);
}

/// `c_return`: the native callable returned normally.
pub(crate) fn c_return_event(callable: i64) {
    profile_c_event(b"c_return", callable);
}

/// `c_exception`: the native callable raised. CPython reports no `c_return`
/// for the same call.
pub(crate) fn c_exception_event(callable: i64) {
    profile_c_event(b"c_exception", callable);
}

fn profile_c_event(event: &[u8], callable: i64) {
    let profile = getprofile();
    if profile == NONE || in_hook() || c_events_suppressed() {
        return;
    }
    let Some(data) = exc::top_frame() else {
        return;
    };
    // CPython's argument for every `c_*` event is the C callable itself.
    let _ = invoke(Slot::Profile, profile, &data, event, callable);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// `(event, f_lineno at the event, argument)` of every delivered event.
    type Event = (String, i64, i64);

    thread_local! {
        static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
        static TRACE_RESULT: Cell<i64> = const { Cell::new(NONE) };
    }

    fn clear_events() {
        EVENTS.with(|events| events.borrow_mut().clear());
    }

    fn events() -> Vec<Event> {
        EVENTS.with(|events| events.borrow().clone())
    }

    fn names() -> Vec<String> {
        events().into_iter().map(|(event, _, _)| event).collect()
    }

    fn record(argv: *const i64) {
        if argv.is_null() {
            return;
        }
        // The trace/profile ABI is `(frame, event, arg)`; the tests install
        // three-argument wrapper functions.
        let args = unsafe { std::slice::from_raw_parts(argv, 3) };
        let event = value::as_str(args[1]).unwrap_or("?").to_string();
        let line = exc::frame_attr(args[0], "f_lineno")
            .and_then(value::as_integer)
            .unwrap_or(-1);
        EVENTS.with(|events| events.borrow_mut().push((event, line, args[2])));
    }

    extern "C" fn trace_recorder(argv: *const i64) -> i64 {
        record(argv);
        TRACE_RESULT.with(Cell::get)
    }

    extern "C" fn trace_none_recorder(argv: *const i64) -> i64 {
        record(argv);
        NONE
    }

    extern "C" fn profile_recorder(argv: *const i64) -> i64 {
        record(argv);
        NONE
    }

    fn callback(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        value::function_new(entry as *const () as usize, 3, "hook".to_string())
    }

    fn enter(name: &[u8], line: u32) {
        exc::set_line(line);
        exc::frame_enter_ptr(name.as_ptr(), name.len());
        exc::frame_bind(
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null(),
            0,
            line,
        );
    }

    #[test]
    fn install_accepts_callable_instances_and_rejects_non_callables() {
        exc::init();
        let not_callable = value::encode_int(1).expect("tagged int");
        assert_eq!(setprofile(not_callable), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'int' object is not callable"
        );
        assert_eq!(getprofile(), NONE, "a failed install leaves the hook alone");
        exc::clear();

        // `sys.setprofile(A())` where `A.__call__` exists is callable even
        // though it is not a function, class or extension callable.
        let profile = callback(profile_recorder);
        let class = value::class_new(
            "A".to_string(),
            NONE,
            vec![("__call__".to_string(), profile)],
        );
        let instance = value::instance_new(class);
        assert_eq!(setprofile(instance), NONE);
        assert!(!exc::pending());
        assert_eq!(getprofile(), instance);

        // Clearing releases the hook and the getter follows.
        assert_eq!(setprofile(NONE), NONE);
        assert_eq!(getprofile(), NONE);

        // A replaced callback is observable immediately, like CPython's
        // decref; the getter returns the newest hook.
        let first = callback(profile_recorder);
        let second = callback(trace_recorder);
        assert_eq!(setprofile(first), NONE);
        assert_eq!(setprofile(second), NONE);
        assert_eq!(getprofile(), second);
        assert_eq!(setprofile(NONE), NONE);
        exc::init();
    }

    #[test]
    fn trace_dispatch_reports_call_line_and_return() {
        exc::init();
        clear_events();
        let trace = callback(trace_recorder);
        TRACE_RESULT.with(|slot| slot.set(trace));
        assert_eq!(settrace(trace), NONE);
        assert_eq!(gettrace(), trace);

        enter(b"outer", 1);
        exc::set_line(2);
        exc::frame_leave();

        assert_eq!(names(), ["call", "line", "return"]);
        let events = events();
        assert_eq!(events[0].1, 1, "call reports the first body line");
        assert_eq!(events[1].1, 2, "line reports the new source line");
        assert_eq!(events[2].1, 2, "return reports the current line");
        assert_eq!(events[0].2, NONE, "call argument is None");
        assert_eq!(events[2].2, NONE, "non-generator return argument is None");
        assert_eq!(gettrace(), trace);
        assert_eq!(settrace(NONE), NONE);
        exc::init();
    }

    #[test]
    fn trace_call_returning_none_stops_line_and_return_events() {
        exc::init();
        clear_events();
        let trace = callback(trace_none_recorder);
        assert_eq!(settrace(trace), NONE);

        enter(b"quiet", 3);
        exc::set_line(4);
        exc::frame_leave();

        assert_eq!(names(), ["call"], "no local callback means no later events");
        assert_eq!(settrace(NONE), NONE);
        exc::init();
    }

    #[test]
    fn profile_dispatch_reports_call_return_and_c_events() {
        exc::init();
        clear_events();
        let profile = callback(profile_recorder);
        assert_eq!(setprofile(profile), NONE);

        enter(b"profiled", 5);
        // Profile hooks never receive line events.
        exc::set_line(6);
        c_call_event(profile);
        c_return_event(profile);
        c_exception_event(profile);
        exc::frame_leave();

        assert_eq!(
            names(),
            ["call", "c_call", "c_return", "c_exception", "return"]
        );
        let events = events();
        assert_eq!(events[0].2, NONE, "profile call argument is None");
        assert_eq!(events[1].2, profile, "c_call argument is the callable");
        assert_eq!(events[2].2, profile, "c_return argument is the callable");
        assert_eq!(events[3].2, profile, "c_exception argument is the callable");
        assert_eq!(events[4].2, NONE, "profile return argument is None");
        assert_eq!(setprofile(NONE), NONE);
        exc::init();
    }

    #[test]
    fn c_events_are_suppressed_during_star_call_dispatch() {
        exc::init();
        clear_events();
        let profile = callback(profile_recorder);
        assert_eq!(setprofile(profile), NONE);

        enter(b"star", 8);
        without_c_events(|| {
            c_call_event(profile);
            c_return_event(profile);
        });
        c_call_event(profile);
        exc::frame_leave();

        assert_eq!(
            names(),
            ["call", "c_call", "return"],
            "the star-call callee emits no c events, later calls still do"
        );
        assert_eq!(setprofile(NONE), NONE);
        exc::init();
    }

    #[test]
    fn exception_event_reports_the_cpython_triple_and_unwinding_does_not_duplicate() {
        exc::init();
        clear_events();
        let trace = callback(trace_recorder);
        TRACE_RESULT.with(|slot| slot.set(trace));
        assert_eq!(settrace(trace), NONE);

        enter(b"raising", 7);
        let exception = exc::exception_value(crate::exc::VALUE_ERROR, "boom", Vec::new());
        exception_event(exception);
        // A general pending-exception probe must not repeat the event the
        // raise site already delivered.
        exception_event_once(exception);
        // The caller (codegen's raise path) already reported the exception, so
        // the frame's return must not report it again.
        exc::frame_leave();

        assert_eq!(names(), ["call", "exception", "return"]);
        let events = events();
        let triple = value::as_tuple(events[1].2).expect("exception argument is a triple");
        assert_eq!(triple.len(), 3);
        assert_eq!(triple[1], exception);
        assert_eq!(setprofile(NONE), NONE);
        assert_eq!(settrace(NONE), NONE);
        exc::init();
    }

    #[test]
    fn unwinding_with_a_pending_exception_reports_it_before_return() {
        exc::init();
        clear_events();
        let trace = callback(trace_recorder);
        TRACE_RESULT.with(|slot| slot.set(trace));
        assert_eq!(settrace(trace), NONE);

        enter(b"unwinding", 9);
        exc::set_line(10);
        exc::raise_with_message(crate::exc::TYPE_ERROR, "boom");
        let pending = exc::pending_value();
        exc::frame_leave();

        assert_eq!(names(), ["call", "line", "exception", "return"]);
        let events = events();
        assert_eq!(events[2].1, 10, "exception reports the raising line");
        let triple = value::as_tuple(events[2].2).expect("exception argument is a triple");
        assert_eq!(triple[1], pending);
        assert!(exc::pending(), "delivering the event keeps the exception");
        exc::clear();
        assert_eq!(settrace(NONE), NONE);
        exc::init();
    }
}

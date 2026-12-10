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
//! is popped. No event is fabricated for a boundary the runtime does not cross
//! (there is no `exception` or `opcode` hook).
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
    /// The installed `sys.setprofile` callback, or `None`.
    static PROFILE: Cell<i64> = const { Cell::new(NONE) };
    /// `sys.set_coroutine_origin_tracking_depth`'s per-thread depth.
    static ORIGIN_DEPTH: Cell<i64> = const { Cell::new(0) };
    /// Non-zero while a trace/profile callback runs; suppresses nested events.
    static HOOK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Drops every per-thread tracing value. Called from [`exc::init`] before the
/// heap that owns the callback objects is freed.
pub(crate) fn reset() {
    TRACE.with(|slot| slot.set(NONE));
    PROFILE.with(|slot| slot.set(NONE));
    ORIGIN_DEPTH.with(|slot| slot.set(0));
    HOOK_DEPTH.with(|slot| slot.set(0));
}

fn in_hook() -> bool {
    HOOK_DEPTH.with(Cell::get) != 0
}

/// Keeps event dispatch from re-entering the hook that is running.
struct HookGuard;

impl HookGuard {
    fn enter() -> Self {
        HOOK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        HookGuard
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        HOOK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// `sys.gettrace()`: the callback `settrace` installed for this thread.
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

fn install(slot: Slot, callback: i64) -> i64 {
    if callback != NONE && crate::builtins::callable(callback) != value::TRUE {
        return exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!("'{}' object is not callable", value::type_name_of(callback)),
        );
    }
    match slot {
        Slot::Trace => TRACE.with(|cell| cell.set(callback)),
        Slot::Profile => PROFILE.with(|cell| cell.set(callback)),
    }
    if callback != NONE {
        // The callback lives in Rust-side thread state the collector cannot
        // scan; keep it reachable for the lifetime of the thread registration.
        crate::heap::add_thread_root(callback);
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
fn invoke(callback: i64, frame: i64, event: &[u8], argument: i64) -> i64 {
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
    if in_hook() {
        return;
    }
    let trace = gettrace();
    let profile = getprofile();
    if trace == NONE && profile == NONE {
        return;
    }
    let Some(data) = data else {
        return;
    };
    let frame = exc::frame_object(data.clone());
    if profile != NONE {
        let _ = invoke(profile, frame, b"call", NONE);
        if exc::pending() {
            return;
        }
    }
    if trace != NONE {
        let local = invoke(trace, frame, b"call", NONE);
        if exc::pending() {
            return;
        }
        if local != NONE {
            crate::heap::add_global_root(local);
        }
        *data
            .trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = local;
    }
}

/// Dispatches a `call` event for the innermost activation on this thread.
pub(crate) fn call_event() {
    let data = exc::top_frame();
    call_event_for(data);
}

/// Dispatches a `line` event for the innermost activation.
///
/// Only the frame's local trace function runs; a frame whose `f_trace` is
/// `None` (the call callback returned `None`) receives no line events.
pub(crate) fn line_event() {
    if in_hook() || gettrace() == NONE {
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
    let frame = exc::frame_object(data.clone());
    let next = invoke(local, frame, b"line", NONE);
    if exc::pending() {
        return;
    }
    if next != NONE {
        crate::heap::add_global_root(next);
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
pub(crate) fn return_event(argument: i64) {
    if in_hook() {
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
    let frame = exc::frame_object(data.clone());
    let local = *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if profile != NONE {
        let _ = invoke(profile, frame, b"return", argument);
        if exc::pending() {
            return;
        }
    }
    // The local trace function reports its own frame's return, never the
    // global one; a frame that disabled tracing gets no event.
    if trace != NONE && local != NONE {
        let _ = invoke(local, frame, b"return", argument);
    }
}

/// Dispatches the `return` half of a generator/coroutine suspension.
pub(crate) fn suspend_event(yielded: i64) {
    if in_hook() {
        return;
    }
    if gettrace() == NONE && getprofile() == NONE {
        return;
    }
    return_event(yielded);
}

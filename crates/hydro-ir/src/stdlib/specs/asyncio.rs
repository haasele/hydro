//! `asyncio` stdlib module spec.

use super::super::prelude::*;

/// Cooperative asyncio layer over stackful coroutine fibers.
///
/// `run(coro)` drives the root coroutine on a persistent loop,
/// `sleep(seconds)` suspends only the calling fiber, `create_task(coro)`
/// schedules a concurrent task, `current_task()` reports the running task and
/// `gather(*awaitables)` returns the results in input order.
/// `TaskGroup` is a native class whose instances wait for and cancel their
/// tasks at `async with` exit. `new_event_loop()` returns a native loop object
/// whose `run_until_complete(coro)` drives the thread's loop, and
/// `set_event_loop`/`get_event_loop`/`get_running_loop` manage the current and
/// running loop handles. Unsupported APIs surface as `AttributeError` from the
/// runtime.
pub(crate) static ASYNCIO_FUNCTIONS: [FunctionSpec; 15] = [
        f("run", 1, 1, Type::Any),
        f("sleep", 1, 1, Type::None),
        f("gather", 0, usize::MAX, Type::List),
        f("create_task", 1, 1, Type::Any),
        f("current_task", 0, 0, Type::Any),
        // Event-loop handles. Each thread owns one native loop; the loop
        // objects are handles on it.
        f("new_event_loop", 0, 0, Type::Any),
        f("set_event_loop", 1, 1, Type::None),
        f("get_event_loop", 0, 0, Type::Any),
        f("get_running_loop", 0, 0, Type::Any),
        // `TaskGroup` is a native class; the frontend types module members
        // uniformly as functions, so expose the constructor as one. The
        // runtime dispatch arm returns a TaskGroup instance, keeping
        // `from asyncio import TaskGroup; TaskGroup()` callable.
        f("TaskGroup", 0, 0, Type::Any),
        // `Runner(*, debug=None, loop_factory=None)`: the 3.11+ run helper.
        kw("Runner", 0, 2, Type::Any, &["debug", "loop_factory"]),
        // `wait_for(aw, timeout)` and `timeout(delay)`.
        kw("wait_for", 2, 2, Type::Any, &["aw", "timeout"]),
        kw("timeout", 1, 1, Type::Any, &["delay"]),
        // Deprecated coroutine predicates re-exported from
        // `asyncio.coroutines`; they also honour the `_is_coroutine` marker.
        f("iscoroutinefunction", 1, 1, Type::Bool),
        f("iscoroutine", 1, 1, Type::Bool),
];

pub(crate) static ASYNCIO_CONSTANTS: [ConstantSpec; 4] = [
        c("CancelledError", Type::Any),
        // `from asyncio import coroutines` resolves the nested module; the
        // attribute value is the native submodule itself.
        c("coroutines", Type::Any),
        // `import asyncio.events` / `asyncio.events._event_loop_policy`: the
        // event-loop policy submodule. Hydro has one native event loop and no
        // pluggable policy, so the module's only member reports `None`.
        c("events", Type::Any),
        // `asyncio.staggered`: the staggered-race helper submodule.
        c("staggered", Type::Any),
];

pub static ASYNCIO: ModuleSpec = ModuleSpec {
    name: "asyncio",
    functions: &ASYNCIO_FUNCTIONS,
    constants: &ASYNCIO_CONSTANTS,
};

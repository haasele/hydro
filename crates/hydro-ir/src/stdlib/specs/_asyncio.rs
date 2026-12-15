//! `_asyncio` stdlib module spec.

use super::super::prelude::*;
use super::asyncio::ASYNCIO;

/// `_asyncio` additions: the accelerator exports the `Future`/`Task` classes
/// and the event-loop/task bookkeeping helpers, which the `asyncio` package
/// imports from it (`futures.py`, `tasks.py`, `events.py`). The runtime
/// resolves each of them through the alias to the pure-Python implementation,
/// so the package keeps using the objects it already defined. Every name is
/// a constant so a `from _asyncio import name` binds a runtime module read
/// (which resolves to the pure-Python object) instead of a fixed native
/// function with the accelerator's narrower signature.
pub(crate) static _ASYNCIO_CONSTANTS: [ConstantSpec; 23] = [
    // The package's own constants, mirrored so `_asyncio` keeps them.
    c("CancelledError", Type::Any),
    c("coroutines", Type::Any),
    c("events", Type::Any),
    c("staggered", Type::Any),
    // `futures.py`: `Future = _CFuture = _asyncio.Future`, plus the
    // awaited-by bookkeeping helpers.
    c("Future", Type::Any),
    c("future_add_to_awaited_by", Type::Any),
    c("future_discard_from_awaited_by", Type::Any),
    // `tasks.py`: `Task = _CTask = _asyncio.Task` and the task registry hooks.
    c("Task", Type::Any),
    c("all_tasks", Type::Any),
    c("current_task", Type::Any),
    c("_register_task", Type::Any),
    c("_register_eager_task", Type::Any),
    c("_unregister_task", Type::Any),
    c("_unregister_eager_task", Type::Any),
    c("_enter_task", Type::Any),
    c("_leave_task", Type::Any),
    c("_swap_current_task", Type::Any),
    // `events.py`: the running-loop accessors.
    c("get_running_loop", Type::Any),
    c("get_event_loop", Type::Any),
    c("_get_running_loop", Type::Any),
    c("_set_running_loop", Type::Any),
    // `asyncio.coroutines` object predicates.
    c("isfuture", Type::Any),
    c("iscoroutine", Type::Any),
];

/// `_asyncio`: the C accelerator behind `asyncio`.
pub static _ASYNCIO: ModuleSpec = ModuleSpec {
    name: "_asyncio",
    functions: ASYNCIO.functions,
    constants: &_ASYNCIO_CONSTANTS,
};

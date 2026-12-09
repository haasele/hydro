//! `asyncio.staggered` stdlib module spec.

use super::super::prelude::*;

/// `asyncio.staggered`: the staggered-race helper.
///
/// `staggered_race(coro_fns, delay, *, loop=None)` starts the coroutine
/// factories one at a time and returns `(winner, index, exceptions)`.
pub static ASYNCIO_STAGGERED: ModuleSpec = ModuleSpec {
    name: "asyncio.staggered",
    functions: &[kw(
        "staggered_race",
        2,
        3,
        Type::Any,
        &["coro_fns", "delay", "loop"],
    )],
    constants: &[
        // Submodules imported by this module in CPython.
        c("contextlib", Type::Any),
        c("asyncio", Type::Any),
        c("__all__", Type::Any),
    ],
};

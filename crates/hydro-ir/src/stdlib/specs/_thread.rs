//! `_thread` stdlib module spec.

use super::super::prelude::*;

pub static THREAD: ModuleSpec = ModuleSpec {
    name: "_thread",
    functions: &[
        f("start_new_thread", 2, 2, Type::Int),
        f("join", 1, 1, Type::None),
        f("get_ident", 0, 0, Type::Int),
        f("allocate_lock", 0, 0, Type::Any),
        // `_thread.RLock`: the reentrant lock class used by `threading`.
        f("RLock", 0, 0, Type::Any),
        // `_thread.interrupt_main(signum=SIGINT)`: deliver SIGINT to the
        // process (the main thread in CPython). asyncio's Runner uses it to
        // exercise its SIGINT handling.
        f("interrupt_main", 0, 1, Type::None),
        // `_count()`: the number of live threads (`test.support.threading_helper`
        // polls it while waiting for workers to exit).
        f("_count", 0, 0, Type::Int),
        // `stack_size([size])`: the stack size of threads created afterwards.
        // Positional-only, and shared with `threading.stack_size`.
        f("stack_size", 0, 1, Type::Int),
    ],
    constants: &[
        // `_thread._local`: the per-thread attribute storage type behind
        // `threading.local`.
        c("_local", Type::Any),
        // `_thread.TIMEOUT_MAX`: the largest accepted lock timeout, in
        // seconds.
        c("TIMEOUT_MAX", Type::Float),
        // `_thread.error`: the alias of `RuntimeError` CPython publishes for
        // callers written against the old module.
        c("error", Type::Any),
    ],
};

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
        // `_count()`: the number of live threads (`test.support.threading_helper`
        // polls it while waiting for workers to exit).
        f("_count", 0, 0, Type::Int),
    ],
    constants: &[
        // `_thread._local`: the per-thread attribute storage type behind
        // `threading.local`.
        c("_local", Type::Any),
        // `_thread.TIMEOUT_MAX`: the largest accepted lock timeout, in
        // seconds.
        c("TIMEOUT_MAX", Type::Float),
    ],
};

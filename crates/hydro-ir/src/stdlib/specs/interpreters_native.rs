//! `_interpreters` / `_interpqueues` stdlib module specs.
//!
//! Hydro has no subinterpreter support, so these tables expose the CPython
//! 3.14 surface the stdlib's `concurrent.interpreters` package imports and
//! calls, with the operations themselves reporting that subinterpreters are
//! unavailable. The query helpers (`get_current`, `is_shareable`, ...) report
//! the single main interpreter honestly.

use super::super::prelude::*;

/// `_interpreters`: the low-level subinterpreter API.
pub static _INTERPRETERS: ModuleSpec = ModuleSpec {
    name: "_interpreters",
    functions: &[
        kw("create", 0, 1, Type::Any, &["reqrefs"]),
        kw("destroy", 1, 2, Type::None, &["restrict"]),
        kw_dynamic("exec", 2, 3, Type::Any, &[]),
        kw_dynamic("call", 2, 5, Type::Any, &[]),
        kw_dynamic("run_func", 2, 5, Type::Any, &[]),
        kw_dynamic("run_string", 2, 5, Type::Any, &[]),
        f("is_shareable", 1, 1, Type::Bool),
        f("get_current", 0, 0, Type::Any),
        f("get_main", 0, 0, Type::Any),
        kw("list_all", 0, 1, Type::List, &["require_ready"]),
        f("whence", 1, 1, Type::Int),
        f("incref", 1, 1, Type::None),
        f("decref", 1, 1, Type::None),
        f("is_running", 1, 1, Type::Bool),
        kw("set___main___attrs", 2, 3, Type::None, &["restrict"]),
        f("capture_exception", 1, 1, Type::Any),
        f("get_config", 1, 1, Type::Any),
        f("new_config", 0, 0, Type::Any),
    ],
    constants: &[
        c("InterpreterError", Type::Any),
        c("InterpreterNotFoundError", Type::Any),
        c("NotShareableError", Type::Any),
        c("CrossInterpreterBufferView", Type::Any),
        c("WHENCE_UNKNOWN", Type::Int),
        c("WHENCE_RUNTIME", Type::Int),
        c("WHENCE_LEGACY_CAPI", Type::Int),
        c("WHENCE_CAPI", Type::Int),
        c("WHENCE_XI", Type::Int),
        c("WHENCE_STDLIB", Type::Int),
    ],
};

/// `_interpqueues`: cross-interpreter queues.
pub static _INTERPQUEUES: ModuleSpec = ModuleSpec {
    name: "_interpqueues",
    functions: &[
        kw_dynamic("create", 2, 3, Type::Int, &[]),
        kw_dynamic("destroy", 1, 2, Type::None, &[]),
        f("bind", 1, 1, Type::None),
        f("get", 1, 1, Type::Any),
        f("put", 2, 3, Type::None),
        f("list_all", 0, 0, Type::List),
        f("get_count", 1, 1, Type::Int),
        f("get_maxsize", 1, 1, Type::Int),
        f("get_queue_defaults", 1, 1, Type::Any),
        f("is_full", 1, 1, Type::Bool),
        f("release", 1, 1, Type::None),
        f("_register_heap_types", 3, 3, Type::None),
    ],
    constants: &[
        c("QueueError", Type::Any),
        c("QueueNotFoundError", Type::Any),
    ],
};

//! `multiprocessing` stdlib module spec.

use super::super::prelude::*;

pub(crate) static MULTIPROCESSING_FUNCTIONS: [FunctionSpec; 12] = [
        kw("Process", 1, 3, Type::Any, &["target", "args", "name"]),
        kw("Queue", 0, 1, Type::Any, &["maxsize"]),
        // `multiprocessing.RLock`: the reentrant lock factory re-exported from
        // the synchronize module.
        f("RLock", 0, 0, Type::Any),
        kw("Pool", 0, 1, Type::Any, &["processes"]),
        f("cpu_count", 0, 0, Type::Int),
        // `get_start_method(allow_none=False)` / `set_start_method(method,
        // force=False)`: the package-level start-method selectors. `force`
        // lets a spawned child replace the method its parent chose.
        kw("get_start_method", 0, 1, Type::Str, &["allow_none"]),
        // `get_context(method=None)`: the process-start context. Hydro's
        // single-process runtime exposes the module's own factories.
        kw("get_context", 0, 1, Type::Any, &["method"]),
        kw(
            "set_start_method",
            1,
            2,
            Type::None,
            &["method", "force"],
        ),
        // `_multiprocessing` descriptor helpers. CPython declares
        // `send(handle, buf)` / `recv(handle, size)` only on Windows, where
        // `multiprocessing.connection.Connection` binds them inside
        // `if _winapi:`. The vendored `connection.py` names those attributes
        // while compiling on every platform, so the shared table declares them
        // and the runtime serves the equivalent descriptor read/write on POSIX.
        f("send", 2, 2, Type::Int),
        f("recv", 2, 2, Type::Bytes),
        // `_multiprocessing.sem_unlink(name)`: removes a named POSIX
        // semaphore. `multiprocessing.resource_tracker` binds it for its
        // semaphore cleanup table, and `synchronize` imports it alongside
        // `SemLock`.
        f("sem_unlink", 1, 1, Type::None),
        // `_multiprocessing.closesocket(handle)`: closes a socket handle.
        // Windows-only in CPython; the vendored `connection.py` binds it as a
        // default argument inside `if _winapi:`, so the shared table declares
        // it and the POSIX runtime closes the descriptor.
        f("closesocket", 1, 1, Type::None),
];

/// Exception classes the package initializer re-exports from
/// `multiprocessing.context` (`ProcessError` and its public subclasses).
pub(crate) static MULTIPROCESSING_CONSTANTS: [ConstantSpec; 4] = [
        c("ProcessError", Type::Any),
        c("BufferTooShort", Type::Any),
        c("TimeoutError", Type::Any),
        c("AuthenticationError", Type::Any),
];

/// `_multiprocessing` additions: the extension exports the native `SemLock`
/// type, which `multiprocessing.synchronize` imports and subclasses.
pub(crate) static _MULTIPROCESSING_CONSTANTS: [ConstantSpec; 5] = [
        c("ProcessError", Type::Any),
        c("BufferTooShort", Type::Any),
        c("TimeoutError", Type::Any),
        c("AuthenticationError", Type::Any),
        c("SemLock", Type::Any),
];

pub static MULTIPROCESSING: ModuleSpec = ModuleSpec {
    name: "multiprocessing",
    functions: &MULTIPROCESSING_FUNCTIONS,
    constants: &MULTIPROCESSING_CONSTANTS,
};

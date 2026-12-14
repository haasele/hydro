//! `_testcapi` stdlib module spec.

use super::super::prelude::*;

/// `_testcapi`: the CPython test-support queries this runtime can answer.
///
/// Only the configuration query and the allocator flags used by
/// `test.support`'s skip helpers are declared; the surface grows when a real
/// implementation exists.
pub static _TESTCAPI: ModuleSpec = ModuleSpec {
    name: "_testcapi",
    functions: &[
        f("config_get", 1, 1, Type::Any),
        f("err_formatunraisable", 2, 12, Type::None),
        f("pyobject_vectorcall", 3, 3, Type::Any),
        // `pyvectorcall_call(func, args, kwargs)` is an ordinary call;
        // `function_setvectorcall(func)` installs the `"overridden"` stub the
        // vectorcall tests expect.
        f("pyvectorcall_call", 2, 3, Type::Any),
        f("function_setvectorcall", 1, 1, Type::None),
        f("remove_mem_hooks", 0, 0, Type::None),
        f("set_nomemory", 1, 2, Type::None),
        f("run_in_subinterp", 1, 1, Type::Any),
        // The methods of the `awaitType` class above: `__init__(self, obj)`
        // stores one object and `__await__(self)` returns it.
        f("awaitType.__init__", 2, 2, Type::None),
        f("awaitType.__await__", 1, 1, Type::Any),
    ],
    constants: &[
        c("WITH_PYMALLOC", Type::Bool),
        c("WITH_MIMALLOC", Type::Bool),
        // C integer limits of the platform Hydro is built for, as used by
        // `test_clinic`.
        c("UCHAR_MAX", Type::Int),
        c("SHRT_MIN", Type::Int),
        c("SHRT_MAX", Type::Int),
        c("USHRT_MAX", Type::Int),
        c("INT_MIN", Type::Int),
        c("INT_MAX", Type::Int),
        c("UINT_MAX", Type::Int),
        c("LONG_MIN", Type::Int),
        c("LONG_MAX", Type::Int),
        c("ULONG_MAX", Type::Int),
        c("LLONG_MIN", Type::Int),
        c("LLONG_MAX", Type::Int),
        c("ULLONG_MAX", Type::Int),
        c("PY_SSIZE_T_MIN", Type::Int),
        c("PY_SSIZE_T_MAX", Type::Int),
        // `test_coroutines`' custom awaitable: instances wrap one object and
        // return it from `__await__()`.
        c("awaitType", Type::Any),
    ],
};

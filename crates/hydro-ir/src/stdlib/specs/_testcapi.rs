//! `_testcapi` stdlib module spec.

use super::super::prelude::*;

/// One `METH_*` calling-convention method (`test_call`).
///
/// The spec is deliberately permissive about positional arity and keywords:
/// CPython reports `METH_NOARGS`/`METH_O` argument mistakes and keyword
/// rejection with per-convention messages (`meth_o() takes exactly one
/// argument (0 given)`), which the runtime dispatcher reproduces after the
/// receiver has been separated. The central spec's generic arity error would
/// otherwise name the dotted internal spelling instead.
const fn meth(name: &'static str) -> FunctionSpec {
    kw_dynamic(name, 0, usize::MAX, Type::Any, &[])
}

/// `_testcapi`: the CPython test-support queries this runtime can answer.
///
/// The configuration/allocator queries used by `test.support`'s skip helpers
/// are declared here, together with the `METH_*` calling-convention surface
/// `test_call` drives. Dotted names (`MethInstance.meth_varargs`) are internal
/// dispatch spellings, exactly like `awaitType.__await__`; `module_dict`
/// filters them out of the module namespace.
pub static _TESTCAPI: ModuleSpec = ModuleSpec {
    name: "_testcapi",
    functions: &[
        f("config_get", 1, 1, Type::Any),
        f("err_formatunraisable", 2, 12, Type::None),
        f("pyobject_vectorcall", 3, 3, Type::Any),
        // `PyObject_VectorcallDict`: positional tuple plus a keyword mapping.
        f("pyobject_fastcalldict", 2, 3, Type::Any),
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
        // `test_call`'s calling conventions. The module-level functions take
        // the `_testcapi` module object as `self`; the class entries name the
        // binding kind in the prefix (`MethInstance` binds the instance,
        // `MethClass` the owner class, `MethStatic` binds nothing).
        meth("meth_varargs"),
        meth("meth_varargs_keywords"),
        meth("meth_fastcall"),
        meth("meth_fastcall_keywords"),
        meth("meth_noargs"),
        meth("meth_o"),
        meth("MethInstance.meth_varargs"),
        meth("MethInstance.meth_varargs_keywords"),
        meth("MethInstance.meth_fastcall"),
        meth("MethInstance.meth_fastcall_keywords"),
        meth("MethInstance.meth_noargs"),
        meth("MethInstance.meth_o"),
        meth("MethClass.meth_varargs"),
        meth("MethClass.meth_varargs_keywords"),
        meth("MethClass.meth_fastcall"),
        meth("MethClass.meth_fastcall_keywords"),
        meth("MethClass.meth_noargs"),
        meth("MethClass.meth_o"),
        meth("MethStatic.meth_varargs"),
        meth("MethStatic.meth_varargs_keywords"),
        meth("MethStatic.meth_fastcall"),
        meth("MethStatic.meth_fastcall_keywords"),
        meth("MethStatic.meth_noargs"),
        meth("MethStatic.meth_o"),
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
        // `test_call`'s instance/class/static method holders. The class
        // objects are cached in the runtime registry so repeated reads share
        // one identity.
        c("MethInstance", Type::Any),
        c("MethClass", Type::Any),
        c("MethStatic", Type::Any),
    ],
};

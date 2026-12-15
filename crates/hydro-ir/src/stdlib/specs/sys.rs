//! `sys` stdlib module spec.

use super::super::prelude::*;

pub static SYS: ModuleSpec = ModuleSpec {
    name: "sys",
    functions: &[
        f("exit", 0, 1, Type::None),
        // `sys.exc_info()` returns the `(type, value, traceback)` triple of
        // the exception being handled; `sys.excepthook` is the default hook
        // `sys.excepthook(type, value, traceback)`.
        f("exc_info", 0, 0, Type::Tuple),
        // `sys.exception()`: the instance of the exception being handled
        // (`None` outside a handler), the `exc_info()[1]` shorthand.
        f("exception", 0, 0, Type::Any),
        f("excepthook", 3, 3, Type::None),
        // Process-wide recursion limit. `setrecursionlimit` validates the new
        // limit like CPython (integer, above the current recursion depth) and
        // stores it for the whole process.
        f("getrecursionlimit", 0, 0, Type::Int),
        // `getsizeof(obj, default=None)`: the object's shallow size. Hydro
        // reports its own representation sizes, not CPython's.
        f("getsizeof", 1, 2, Type::Int),
        // `getrefcount(obj)`: the number of references to `obj`. Hydro has a
        // tracing collector and no per-object reference count, so the runtime
        // reports two references (the value's stored reference plus the
        // argument slot) — CPython's count for a singly referenced object —
        // instead of a fabricated ownership total.
        f("getrefcount", 1, 1, Type::Int),
        f("setrecursionlimit", 1, 1, Type::None),
        // `sys._getframemodulename(depth=0)` reports the module name of a
        // caller frame, and `sys._getframe(depth=0)` returns that frame.
        // Hydro has no reified frame objects, so the first reports `None`
        // (module metadata is unavailable) and the second raises instead of
        // fabricating a frame.
        kw("_getframemodulename", 0, 1, Type::Any, &["depth"]),
        // `sys._getframe()` rejects keywords in CPython (it is C-level), so
        // this stays positional-only.
        f("_getframe", 0, 1, Type::Any),
        // `sys._clear_internal_caches()`: a cache flush no-op here.
        f("_clear_internal_caches", 0, 0, Type::None),
        f("intern", 1, 1, Type::Str),
        f("getdefaultencoding", 0, 0, Type::Str),
        // `sys.audit(event, *args)`: raises if a hook vetoes the event; the
        // trailing arguments are event-specific.
        f("audit", 1, usize::MAX, Type::None),
        // `sys.addaudithook(hook)`: appends a callable audit hook.
        f("addaudithook", 1, 1, Type::None),
        f("getfilesystemencoding", 0, 0, Type::Str),
        // Name of the filesystem error handler (`surrogateescape` on POSIX).
        f("getfilesystemencodeerrors", 0, 0, Type::Str),
        // Maximum number of decimal digits used when converting an int to
        // text (`sys.set_int_max_str_digits`'s companion). Hydro's own
        // conversions are unbounded, so the default is `0`; a program that
        // saves/restores the limit (as `test.support` does) observes the value
        // it set.
        f("get_int_max_str_digits", 0, 0, Type::Int),
        // `sys.set_int_max_str_digits(maxdigits)`: `0` disables the limit,
        // anything else must be at least 640 decimal digits.
        f("set_int_max_str_digits", 1, 1, Type::None),
        // `sys.is_remote_debug_enabled()`: PEP 768 remote debugging. Hydro has
        // no attach/debugger-injection protocol, so no `-X remote_debug`
        // configuration can be active and the predicate reports `False`.
        f("is_remote_debug_enabled", 0, 0, Type::Bool),
        // `sys.is_finalizing()`: true only while interpreter shutdown is
        // running finalizers. A Hydro program observes its own body, so the
        // predicate is false for every call it can make.
        f("is_finalizing", 0, 0, Type::Bool),
        // `sys.unraisablehook(unraisable)`: the default unraisable-exception
        // reporter. The attribute is writable (programs save and restore it);
        // this value writes CPython's "Exception ignored in:" report to
        // stderr.
        f("unraisablehook", 1, 1, Type::None),
        f("getswitchinterval", 0, 0, Type::Float),
        f("setswitchinterval", 1, 1, Type::None),
        // `settrace(function)` / `setprofile(function)`: install (or clear,
        // with `None`) the thread's trace/profile callback. The runtime
        // dispatches the events it can observe at its activation and line
        // boundaries; the getters below return exactly what was installed.
        f("settrace", 1, 1, Type::None),
        f("setprofile", 1, 1, Type::None),
        // `gettrace()` / `getprofile()`: the installed callback, or `None`.
        f("gettrace", 0, 0, Type::Any),
        f("getprofile", 0, 0, Type::Any),
        // Per-thread coroutine origin tracking: the depth applied when a
        // coroutine object is created; `cr_origin` reports the captured
        // creation frames while the depth is non-zero.
        f("get_coroutine_origin_tracking_depth", 0, 0, Type::Int),
        f("set_coroutine_origin_tracking_depth", 1, 1, Type::None),
        // Async-generator lifecycle hooks read and installed by asyncio's
        // event loop. `set_asyncgen_hooks` accepts `firstiter`/`finalizer`
        // positionally or by keyword; omitted hooks keep their prior value.
        f("get_asyncgen_hooks", 0, 0, Type::Any),
        kw_dynamic("set_asyncgen_hooks", 0, 2, Type::None, &[]),
        // `displayhook(value)`: the interactive display hook. `None` prints
        // nothing; any other value binds `builtins._` and writes `repr(value)`
        // plus a newline to the current `sys.stdout`.
        f("displayhook", 1, 1, Type::None),
        // `call_tracing(func, args)`: calls `func(*args)` while tracing is
        // enabled. The installed callbacks stay installed across the call, so
        // the callee is traced like any other activation.
        f("call_tracing", 2, 2, Type::Any),
        // `remote_exec(pid, script)`: PEP 768 remote debugging. Hydro has no
        // attach/debugger-injection protocol, so the attribute exists and the
        // call reports that limitation instead of claiming success.
        f("remote_exec", 2, 2, Type::None),
        // `sys._is_gil_enabled()`: whether the GIL is enabled (Hydro's
        // runtime is single-threaded with no free-threading build, so `True`).
        f("_is_gil_enabled", 0, 0, Type::Bool),
    ],
    constants: &[
        c("argv", Type::List),
        // `sys.warnoptions`: the warning filters requested by the
        // environment (identity-stable list).
        c("warnoptions", Type::List),
        // `sys.float_info`: the platform IEEE-754 binary64 limits.
        c("float_info", Type::Any),
        // `sys.float_repr_style`: "short" for this build's repr algorithm.
        c("float_repr_style", Type::Str),
        // `sys.thread_info`: native thread-library metadata.
        c("thread_info", Type::Any),
        // `sys.hash_info`: the stable numeric hash parameters.
        c("hash_info", Type::Any),
        // Process-wide importer cache; native modules and path entries may
        // stay absent, but the dict identity is stable.
        c("path_importer_cache", Type::Dict),
        c("executable", Type::Str),
        c("_base_executable", Type::Str),
        c("__excepthook__", Type::Any),
        // The original display hook, read by programs (doctest, code) that
        // temporarily replace `sys.displayhook` and restore this value.
        c("__displayhook__", Type::Any),
        // Interactive prompt strings read by `code`/`pdb`.
        c("ps1", Type::Str),
        c("ps2", Type::Str),
        // "little" or "big": the byte order of the target the program runs on.
        c("byteorder", Type::Str),
        c("platform", Type::Str),
        c("version", Type::Str),
        c("version_info", Type::Tuple),
        // `sys._git`: the `(implementation, branch, revision)` build tuple
        // read by `platform`.
        c("_git", Type::Tuple),
        // `sys.hexversion`: the packed `0xMMmmppF0` version number.
        c("hexversion", Type::Int),
        // `sys._stdlib_dir`: the directory holding the standard library, read
        // by `test_sys` and by tooling that locates `os.py`.
        c("_stdlib_dir", Type::Any),
        // `sys.api_version`: the C API version the interpreter is compatible
        // with (CPython 3.14's `PYTHON_API_VERSION` is 1013).
        c("api_version", Type::Int),
        // `sys.implementation`: a namespace with `name`, `cache_tag`,
        // `version` and `hexversion`; wheel discovery reads `cache_tag`.
        c("implementation", Type::Any),
        c("hydro_version", Type::Str),
        c("hydro_version_info", Type::Tuple),
        c("maxsize", Type::Int),
        // `sys.maxunicode`: the largest Unicode code point (strict UTF-8
        // build), `0x10FFFF`.
        c("maxunicode", Type::Int),
        // Native text streams over the standard descriptors (`read`,
        // `readline`, `write`, `flush`, `isatty`, `fileno`). The static type
        // is dynamic because Hydro has no stream class hierarchy.
        // `__stdin__`/`__stdout__`/`__stderr__` are the originals; this
        // runtime never rebinds them, so both spellings resolve alike.
        c("stdin", Type::Any),
        c("stdout", Type::Any),
        c("stderr", Type::Any),
        c("__stdin__", Type::Any),
        c("__stdout__", Type::Any),
        c("__stderr__", Type::Any),
        // Runtime module registry. `path` is the search path reported to user
        // code (observation only: there is no runtime importer that would
        // consult mutations yet), `modules` maps every known module name to
        // its module value, and `builtin_module_names` lists the native
        // modules from `stdlib::MODULES`.
        c("path", Type::List),
        c("modules", Type::Dict),
        c("builtin_module_names", Type::Tuple),
        // `sys.stdlib_module_names`: the frozenset of standard-library module
        // names this interpreter knows.
        c("stdlib_module_names", Type::Set),
        // `sys.path_hooks`: the path-entry finder hook list.
        c("path_hooks", Type::List),
        // `sys.flags`: the interpreter's command-line flag namespace.
        c("flags", Type::Any),
        // `sys._jit`: the JIT-control namespace. Hydro compiles whole programs
        // ahead of time and has no runtime bytecode JIT, so `_jit.is_enabled()`
        // reports `False`.
        c("_jit", Type::Any),
        // `sys.monitoring`/`sys.meta_path`: the monitor tool registry and the
        // ordered list of meta path finders.
        c("monitoring", Type::Any),
        c("meta_path", Type::Any),
        // Installation prefixes: `base_prefix`/`exec_prefix` describe the
        // Hydro installation, `prefix` the active virtual environment.
        c("prefix", Type::Str),
        c("base_prefix", Type::Str),
        c("exec_prefix", Type::Str),
        // `base_exec_prefix`: the base installation's exec prefix;
        // `platlibdir`: the platform library directory name.
        c("base_exec_prefix", Type::Str),
        c("platlibdir", Type::Str),
        // `sys.int_info`: the `int` implementation parameters structseq.
        c("int_info", Type::Any),
        c("dont_write_bytecode", Type::Bool),
        c("pycache_prefix", Type::Any),
        // Last uncaught exception. Hydro is a batch compiler with no
        // interactive frame that survives an uncaught exception, so these
        // resolve to `None`. They exist (rather than raising
        // `AttributeError`) because libraries such as `dis` and `code` read
        // them behind `hasattr`.
        c("last_exc", Type::Any),
        c("last_type", Type::Any),
        c("last_value", Type::Any),
        c("last_traceback", Type::Any),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn sys_implementation_specs_are_registered() {
        assert_eq!(constant("sys", "implementation").unwrap().ty, Type::Any);
        assert_eq!(constant("sys", "hexversion").unwrap().ty, Type::Int);
        let depth = function("sys", "get_coroutine_origin_tracking_depth").expect("get depth spec");
        assert_eq!((depth.min_args, depth.max_args), (0, 0));
        assert_eq!(depth.ret, Type::Int);
        let set_depth =
            function("sys", "set_coroutine_origin_tracking_depth").expect("set depth spec");
        assert_eq!((set_depth.min_args, set_depth.max_args), (1, 1));
        assert_eq!(set_depth.ret, Type::None);
        assert_eq!(function("sys", "settrace").expect("settrace spec").ret, Type::None);
        assert_eq!(
            function("sys", "getprofile").expect("getprofile spec").ret,
            Type::Any
        );
        assert_eq!(constant("sys", "warnoptions").unwrap().ty, Type::List);
    }
}

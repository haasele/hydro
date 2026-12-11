//! `contextlib` stdlib module spec.

use super::super::prelude::*;

/// `contextlib`: the `suppress`/`nullcontext` context managers and the
/// `contextmanager` decorator used by rich/ansi, numpy and other libraries.
/// `suppress`'s `__exit__` never suppresses exceptions in this subset; the
/// common no-error path is supported. `nullcontext` is CPython's no-op
/// manager: `__enter__` returns its `enter_result` and `__exit__` returns
/// `False`, so exceptions propagate.
///
/// `contextmanager(func)` returns a callable that invokes `func` and wraps the
/// generator it returns in a real `_GeneratorContextManager`. The wrapper
/// forwards every keyword argument to `func`, so `_contextmanager_call` is
/// declared with dynamic keywords.
///
/// `closing(thing)` wraps an object's `close()` method, and `ExitStack`
/// registers exits dynamically (`enter_context`/`push`/`callback`), unwinds
/// them LIFO and transfers them with `pop_all`. `callback` keeps its call-site
/// keywords for the registered callable, so its spec also declares dynamic
/// keywords.
pub static CONTEXTLIB: ModuleSpec = ModuleSpec {
    name: "contextlib",
    functions: &[
        f("suppress", 0, usize::MAX, Type::Any),
        kw("nullcontext", 0, 1, Type::Any, &["enter_result"]),
        f("contextmanager", 1, 1, Type::Any),
        // `asynccontextmanager(func)`: the async spelling of `contextmanager`.
        // The decorated coroutine/generator function is invoked with the
        // call's positional and keyword arguments, like the sync helper.
        f("asynccontextmanager", 1, 1, Type::Any),
        // `aclosing(thing)`: the async equivalent of `closing`, awaiting
        // `thing.aclose()` from `__aexit__`.
        f("aclosing", 1, 1, Type::Any),
        // `chdir(path)`: temporarily change `os.getcwd()`, restoring the
        // previous directory on exit (re-entrant through its own stack).
        f("chdir", 1, 1, Type::Any),
        // `redirect_stdout(new_target)` / `redirect_stderr(new_target)`: the
        // `_RedirectStream` managers that rebind `sys.stdout`/`sys.stderr` for
        // the duration of the block and restore the previous target on exit.
        f("redirect_stdout", 1, 1, Type::Any),
        f("redirect_stderr", 1, 1, Type::Any),
        // `ContextDecorator`: the base class whose `__call__` wraps a function
        // in `with self:`; `_recreate_cm` is CPython's per-call hook.
        f("ContextDecorator", 0, 0, Type::Any),
        f("_redirect_stdout_enter", 1, 1, Type::Any),
        f("_redirect_stdout_exit", 4, 4, Type::Bool),
        f("_redirect_stderr_enter", 1, 1, Type::Any),
        f("_redirect_stderr_exit", 4, 4, Type::Bool),
        f("_contextdecorator_call", 2, 2, Type::Any),
        f("_contextdecorator_recreate_cm", 1, 1, Type::Any),
        // `_contextdecorator_invoke(context, func, *args, **kwargs)` forwards
        // every call-site keyword to the decorated function.
        kw_dynamic("_contextdecorator_invoke", 2, usize::MAX, Type::Any, &[]),
        // The native methods of the three context-manager classes; the
        // runtime values carry these names, so the central table must know
        // their arities. `_contextmanager_call` receives the decorated
        // generator function as its first (bound) argument plus the call's
        // positional and keyword arguments.
        f("_suppress_enter", 1, 1, Type::Any),
        f("_suppress_exit", 4, 4, Type::None),
        f("_nullcontext_enter", 1, 1, Type::Any),
        f("_nullcontext_exit", 4, 4, Type::Bool),
        kw_dynamic("_contextmanager_call", 1, usize::MAX, Type::Any, &[]),
        f("_contextmanager_decorate", 2, 2, Type::Any),
        f("_contextmanager_init", 4, 4, Type::None),
        f("_contextmanager_enter", 1, 1, Type::Any),
        f("_contextmanager_exit", 4, 4, Type::Bool),
        // `closing(thing)`: a context manager whose `__exit__` closes the
        // wrapped object and never suppresses the block exception.
        f("closing", 1, 1, Type::Any),
        f("_closing_enter", 1, 1, Type::Any),
        f("_closing_exit", 4, 4, Type::Bool),
        // `ExitStack()`: the native stack class. Its methods take the stack
        // first, so the central table declares the receiver-inclusive
        // arities. `callback(callback, *args, **kwargs)` forwards the
        // call-site keywords to the registered callback, hence the dynamic
        // keyword support.
        f("ExitStack", 0, 0, Type::Any),
        f("_exitstack_enter", 1, 1, Type::Any),
        f("_exitstack_exit", 4, 4, Type::Bool),
        f("_exitstack_close", 1, 1, Type::None),
        f("_exitstack_enter_context", 2, 2, Type::Any),
        f("_exitstack_push", 2, 2, Type::Any),
        kw_dynamic("_exitstack_callback", 2, usize::MAX, Type::Any, &[]),
        f("_exitstack_pop_all", 1, 1, Type::Any),
        // The `AbstractContextManager`/`AbstractAsyncContextManager` protocol
        // bodies. `typing_extensions` imports both classes for its
        // `ContextManager`/`AsyncContextManager` aliases; the methods are the
        // CPython definitions (enter hands back the manager, exit never
        // suppresses, the subclass hook answers structurally).
        f("_abstract_cm_enter", 1, 1, Type::Any),
        f("_abstract_cm_exit", 4, 4, Type::None),
        f("_abstract_cm_subclasshook", 2, 2, Type::Any),
        f("_abstract_acm_aenter", 1, 1, Type::Any),
        f("_abstract_acm_aexit", 4, 4, Type::None),
        f("_abstract_acm_subclasshook", 2, 2, Type::Any),
    ],
    constants: &[
        // Real class values at runtime; see `contextlib_class_value`.
        c("AbstractContextManager", Type::Any),
        c("AbstractAsyncContextManager", Type::Any),
        // The concrete manager `contextmanager` wraps generators in.
        c("_GeneratorContextManager", Type::Any),
        // The async exit stack: a class value (subclassed by tests and by
        // `SyncAsyncExitStack`), constructed with no arguments.
        c("AsyncExitStack", Type::Any),
        // The concrete manager `asynccontextmanager` wraps async generators
        // in.
        c("_AsyncGeneratorContextManager", Type::Any),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn contextlib_contextmanager_specs_are_registered() {
        let decorate = function("contextlib", "contextmanager").expect("contextmanager");
        assert_eq!((decorate.min_args, decorate.max_args), (1, 1));
        let call = function("contextlib", "_contextmanager_call").expect("_contextmanager_call");
        // The decorated function is the bound first argument; every further
        // positional and keyword argument belongs to the call.
        assert_eq!(call.min_args, 1);
        assert_eq!(call.max_args, usize::MAX);
        assert!(call.dynamic_keywords);
        for (name, arity) in [
            ("_contextmanager_decorate", 2),
            ("_contextmanager_init", 4),
            ("_contextmanager_enter", 1),
            ("_contextmanager_exit", 4),
        ] {
            let spec = function("contextlib", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (arity, arity));
        }
    }

#[test]
    fn contextlib_closing_and_exitstack_specs_are_registered() {
        let closing = function("contextlib", "closing").expect("closing");
        assert_eq!(
            (closing.min_args, closing.max_args, closing.ret),
            (1, 1, Type::Any)
        );

        let stack = function("contextlib", "ExitStack").expect("ExitStack");
        assert_eq!((stack.min_args, stack.max_args), (0, 0));

        // The native methods take the receiver first, so their arities
        // include it; `callback` additionally forwards keyword names.
        for (name, min, max) in [
            ("_closing_enter", 1, 1),
            ("_closing_exit", 4, 4),
            ("_exitstack_enter", 1, 1),
            ("_exitstack_exit", 4, 4),
            ("_exitstack_close", 1, 1),
            ("_exitstack_enter_context", 2, 2),
            ("_exitstack_push", 2, 2),
            ("_exitstack_pop_all", 1, 1),
        ] {
            let spec = function("contextlib", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (min, max), "{name}");
        }
        let callback = function("contextlib", "_exitstack_callback").expect("callback");
        assert_eq!((callback.min_args, callback.max_args), (2, usize::MAX));
        assert!(callback.dynamic_keywords);

        // The abstract protocol classes `typing_extensions` imports for its
        // `ContextManager`/`AsyncContextManager` aliases.
        for name in ["AbstractContextManager", "AbstractAsyncContextManager"] {
            assert_eq!(constant("contextlib", name).expect(name).ty, Type::Any);
        }
        for (name, min, max) in [
            ("_abstract_cm_enter", 1, 1),
            ("_abstract_cm_exit", 4, 4),
            ("_abstract_cm_subclasshook", 2, 2),
            ("_abstract_acm_aenter", 1, 1),
            ("_abstract_acm_aexit", 4, 4),
            ("_abstract_acm_subclasshook", 2, 2),
        ] {
            let spec = function("contextlib", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (min, max), "{name}");
        }
    }
}

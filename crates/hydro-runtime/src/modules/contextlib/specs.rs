//! Function/arity table for `contextlib` values the central spec does not
//! model.
//!
//! The async managers, `aclosing`, `chdir` and every internal native method
//! they dispatch through are materialised by this directory at runtime. A
//! native function value validates its arguments against this table
//! (`resolve_native` consults [`function_spec`] before the central spec), so
//! calls through `contextlib.<name>` and through a value that escaped into a
//! variable both work.


const fn spec(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
    dynamic_keywords: bool,
) -> hydro_ir::stdlib::FunctionSpec {
    hydro_ir::stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords,
    }
}

static SPECS: &[(&str, hydro_ir::stdlib::FunctionSpec)] = &[
    // Constructors that are exposed as native functions rather than classes
    // (a class value called with arguments goes through the generic class
    // instantiation path, which cannot reach a native constructor).
    ("suppress", spec("suppress", 0, usize::MAX, &[], true)),
    (
        "nullcontext",
        spec("nullcontext", 0, 1, &["enter_result"], false),
    ),
    ("closing", spec("closing", 1, 1, &[], false)),
    ("redirect_stdout", spec("redirect_stdout", 1, 1, &[], false)),
    ("redirect_stderr", spec("redirect_stderr", 1, 1, &[], false)),
    ("aclosing", spec("aclosing", 1, 1, &[], false)),
    ("chdir", spec("chdir", 1, 1, &[], false)),
    ("contextmanager", spec("contextmanager", 1, 1, &[], false)),
    (
        "asynccontextmanager",
        spec("asynccontextmanager", 1, 1, &[], false),
    ),
    // `suppress` methods.
    ("_suppress_enter", spec("_suppress_enter", 1, 1, &[], false)),
    ("_suppress_exit", spec("_suppress_exit", 4, 4, &[], false)),
    // `nullcontext` methods, sync and async spellings.
    (
        "_nullcontext_enter",
        spec("_nullcontext_enter", 1, 1, &[], false),
    ),
    (
        "_nullcontext_exit",
        spec("_nullcontext_exit", 4, 4, &[], false),
    ),
    (
        "_nullcontext_aenter",
        spec("_nullcontext_aenter", 1, 1, &[], false),
    ),
    (
        "_nullcontext_aexit",
        spec("_nullcontext_aexit", 4, 4, &[], false),
    ),
    // `_RedirectStream` methods.
    (
        "_redirect_stdout_enter",
        spec("_redirect_stdout_enter", 1, 1, &[], false),
    ),
    (
        "_redirect_stdout_exit",
        spec("_redirect_stdout_exit", 4, 4, &[], false),
    ),
    (
        "_redirect_stderr_enter",
        spec("_redirect_stderr_enter", 1, 1, &[], false),
    ),
    (
        "_redirect_stderr_exit",
        spec("_redirect_stderr_exit", 4, 4, &[], false),
    ),
    // `closing`/`aclosing` methods.
    ("_closing_enter", spec("_closing_enter", 1, 1, &[], false)),
    ("_closing_exit", spec("_closing_exit", 4, 4, &[], false)),
    (
        "_aclosing_enter",
        spec("_aclosing_enter", 1, 1, &[], false),
    ),
    ("_aclosing_exit", spec("_aclosing_exit", 4, 4, &[], false)),
    // `chdir` methods.
    ("_chdir_enter", spec("_chdir_enter", 1, 1, &[], false)),
    ("_chdir_exit", spec("_chdir_exit", 4, 4, &[], false)),
    // `ExitStack` methods (receiver inclusive).
    ("_exitstack_enter", spec("_exitstack_enter", 1, 1, &[], false)),
    ("_exitstack_exit", spec("_exitstack_exit", 4, 4, &[], false)),
    ("_exitstack_close", spec("_exitstack_close", 1, 1, &[], false)),
    (
        "_exitstack_enter_context",
        spec("_exitstack_enter_context", 2, 2, &[], false),
    ),
    ("_exitstack_push", spec("_exitstack_push", 2, 2, &[], false)),
    (
        "_exitstack_callback",
        spec("_exitstack_callback", 2, usize::MAX, &[], true),
    ),
    (
        "_exitstack_pop_all",
        spec("_exitstack_pop_all", 1, 1, &[], false),
    ),
    (
        "_exitstack_getattr",
        spec("_exitstack_getattr", 2, 2, &[], false),
    ),
    (
        "_exitstack_create_exit_wrapper",
        spec("_exitstack_create_exit_wrapper", 2, 2, &[], false),
    ),
    (
        "_exitstack_create_cb_wrapper",
        spec("_exitstack_create_cb_wrapper", 1, usize::MAX, &[], true),
    ),
    (
        "_exitstack_push_cm_exit",
        spec("_exitstack_push_cm_exit", 3, 3, &[], false),
    ),
    (
        "_exitstack_push_async_cm_exit",
        spec("_exitstack_push_async_cm_exit", 3, 3, &[], false),
    ),
    (
        "_exitstack_push_exit_callback",
        spec("_exitstack_push_exit_callback", 2, 3, &[], false),
    ),
    // `AsyncExitStack` methods (receiver inclusive).
    (
        "_async_exitstack_enter",
        spec("_async_exitstack_enter", 1, 1, &[], false),
    ),
    (
        "_async_exitstack_exit",
        spec("_async_exitstack_exit", 4, 4, &[], false),
    ),
    (
        "_async_exitstack_aclose",
        spec("_async_exitstack_aclose", 1, 1, &[], false),
    ),
    (
        "_async_exitstack_enter_context",
        spec("_async_exitstack_enter_context", 2, 2, &[], false),
    ),
    (
        "_async_exitstack_push_exit",
        spec("_async_exitstack_push_exit", 2, 2, &[], false),
    ),
    (
        "_async_exitstack_push_callback",
        spec("_async_exitstack_push_callback", 2, usize::MAX, &[], true),
    ),
    (
        "_async_exitstack_getattr",
        spec("_async_exitstack_getattr", 2, 2, &[], false),
    ),
    // `@asynccontextmanager` machinery.
    (
        "_asynccontextmanager_call",
        spec("_asynccontextmanager_call", 1, usize::MAX, &[], true),
    ),
    (
        "_async_contextmanager_decorate",
        spec("_async_contextmanager_decorate", 2, 2, &[], false),
    ),
    (
        "_async_contextmanager_enter",
        spec("_async_contextmanager_enter", 1, 1, &[], false),
    ),
    (
        "_async_contextmanager_exit",
        spec("_async_contextmanager_exit", 4, 4, &[], false),
    ),
    (
        "_async_contextmanager_wrapper",
        spec("_async_contextmanager_wrapper", 2, usize::MAX, &[], true),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

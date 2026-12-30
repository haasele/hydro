//! `contextlib`: native context managers and the `contextmanager` decorator.
//!
//! The module values are real classes (`suppress`, `nullcontext`, `closing`,
//! `ContextDecorator`, `redirect_stdout`/`redirect_stderr`, `ExitStack` and the
//! abstract manager bases) so `isinstance`/subclassing and attribute reads keep
//! working, while module calls construct the same instances.

use super::ModuleDef;
use super::*;

mod specs;

pub(crate) fn contextlib_class_value(module: &str, name: &str) -> Option<i64> {
    if module != "contextlib" {
        return None;
    }
    match name {
        "AbstractContextManager" => Some(abstract_manager_class(false)),
        "AbstractAsyncContextManager" => Some(abstract_manager_class(true)),
        // Real class returned by `contextmanager(func)`/`asynccontextmanager`.
        "_GeneratorContextManager" => Some(context_manager_class()),
        "_AsyncGeneratorContextManager" => Some(async_context_manager_class()),
        // `ContextDecorator` and the exit stacks are classes: tests and
        // libraries subclass them (`class SyncAsyncExitStack(AsyncExitStack)`).
        "ContextDecorator" => Some(contextdecorator_class()),
        "ExitStack" => Some(exitstack_class()),
        "AsyncExitStack" => Some(async_exitstack_class()),
        // CPython spells the remaining managers as classes, but Hydro's
        // generic class-call path cannot reach a native constructor that
        // accepts arguments. They are exposed as native functions instead: a
        // function value called from a variable or stored as a class
        // attribute keeps the module dispatch and constructs the same
        // instance the module call does.
        _ => native_constructor(name),
    }
}

/// Native function values for the module's callable managers.
fn native_constructor(name: &str) -> Option<i64> {
    let supported = matches!(
        name,
        "suppress"
            | "nullcontext"
            | "closing"
            | "redirect_stdout"
            | "redirect_stderr"
            | "aclosing"
            | "chdir"
    );
    if !supported {
        return None;
    }
    let key = format!("contextlib.{name}.function");
    if let Some(cached) = globals::registry_get(&key) {
        return Some(cached);
    }
    let function = value::native_function_new("contextlib", static_name(name), usize::MAX);
    let roots = heap::root_values(&[function]);
    globals::registry_set(&key, function);
    heap::release_roots(roots);
    Some(function)
}

/// Maps a contextlib attribute name to the `'static` spelling the native
/// function body stores.
fn static_name(name: &str) -> &'static str {
    match name {
        "suppress" => "suppress",
        "nullcontext" => "nullcontext",
        "closing" => "closing",
        "redirect_stdout" => "redirect_stdout",
        "redirect_stderr" => "redirect_stderr",
        "aclosing" => "aclosing",
        "chdir" => "chdir",
        _ => "",
    }
}

/// Returns (creating on first use) one of the two abstract manager classes.
///
/// The classes inherit `abc.ABC`, so `ABC.register` records real virtual
/// subclasses, and they carry CPython's concrete protocol bodies. The
/// `__subclasshook__` classmethod answers the structural check directly; the
/// builtin `issubclass` path does not consult user hooks, so structural
/// results are reachable through the hook (and through registration) rather
/// than being assumed by `issubclass`.
fn abstract_manager_class(asynchronous: bool) -> i64 {
    let key = if asynchronous {
        "contextlib.AbstractAsyncContextManager.class"
    } else {
        "contextlib.AbstractContextManager.class"
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let class_name = if asynchronous {
        "AbstractAsyncContextManager"
    } else {
        "AbstractContextManager"
    };
    let (enter_name, exit_name, enter_function, exit_function) = if asynchronous {
        (
            "__aenter__",
            "__aexit__",
            "_abstract_acm_aenter",
            "_abstract_acm_aexit",
        )
    } else {
        (
            "__enter__",
            "__exit__",
            "_abstract_cm_enter",
            "_abstract_cm_exit",
        )
    };
    let hook_function = if asynchronous {
        "_abstract_acm_subclasshook"
    } else {
        "_abstract_cm_subclasshook"
    };
    let base = abc::constant("ABC");
    if exc::pending() {
        return NONE;
    }
    let enter = value::native_function_new("contextlib", enter_function, 1);
    let exit = value::native_function_new("contextlib", exit_function, 4);
    // CPython's `AbstractContextManager.__exit__` is decorated with
    // `@abstractmethod`, so a subclass that only defines `__enter__` stays
    // abstract and cannot be instantiated.
    abc::mark_abstract(exit);
    let hook = value::native_function_new("contextlib", hook_function, 2);
    // CPython publishes `__class_getitem__ = classmethod(types.GenericAlias)`,
    // so `AbstractContextManager[...]`/`AbstractAsyncContextManager[...]` are
    // legal annotation and base-class forms. The shared `_collections_abc`
    // hook builds the same alias value.
    let getitem = value::native_function_new("_collections_abc", "_abc_class_getitem", 2);
    // `__slots__ = ()`, as in CPython's definition.
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[base, enter, exit, hook, getitem, slots]);
    let methods = vec![
        (enter_name.to_string(), enter, hydro_ir::MethodKind::Normal),
        (exit_name.to_string(), exit, hydro_ir::MethodKind::Normal),
        (
            "__subclasshook__".to_string(),
            hook,
            hydro_ir::MethodKind::Classmethod,
        ),
        (
            "__class_getitem__".to_string(),
            getitem,
            hydro_ir::MethodKind::Classmethod,
        ),
    ];
    let attrs = vec![("__slots__".to_string(), slots)];
    let class = value::class_new_multi(class_name.to_string(), vec![base], NONE, methods, attrs);
    if !exc::pending() {
        let class_roots = heap::root_values(&[class]);
        globals::registry_set(key, class);
        heap::release_roots(class_roots);
    }
    heap::release_roots(roots);
    class
}

/// `AbstractContextManager.__subclasshook__(cls, candidate)` and its async
/// spelling: `True` when the candidate defines every protocol method, else
/// `NotImplemented` (CPython's `_check_methods` contract).
fn abstract_manager_subclasshook(args: &[i64], asynchronous: bool) -> i64 {
    let name = if asynchronous {
        "AbstractAsyncContextManager"
    } else {
        "AbstractContextManager"
    };
    let Some(&candidate) = args.get(1) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}.__subclasshook__() takes 2 arguments"),
        );
    };
    if value::as_class(candidate).is_none() {
        return value::NOT_IMPLEMENTED;
    }
    let required: [&str; 2] = if asynchronous {
        ["__aenter__", "__aexit__"]
    } else {
        ["__enter__", "__exit__"]
    };
    // CPython's `_check_methods` requires the attribute to exist *and* not be
    // `None`; `class C(AbstractContextManager): __enter__ = None` is not a
    // structural subclass.
    let defines = |method: &str| match value::class_lookup(candidate, method) {
        Some(value::ClassEntry::Attr(item)) => item != NONE,
        Some(_) => true,
        None => false,
    };
    if required.iter().all(|&method| defines(method)) {
        TRUE
    } else {
        value::NOT_IMPLEMENTED
    }
}

/// Cached `contextlib.suppress` class. The constructor stores the accepted
/// exception classes in `_exceptions`; `__exit__` suppresses the block
/// exception when the raised type derives from any of them.
fn suppress_class() -> i64 {
    const KEY: &str = "contextlib.suppress.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_suppress_enter", 1);
    let exit = value::native_function_new("contextlib", "_suppress_exit", 4);
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
    let class = value::class_new("suppress".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.suppress(*exceptions)`: a reusable manager holding the
/// accepted classes. `__enter__` returns `None`, like CPython.
fn suppress_new(args: &[i64]) -> i64 {
    let class = suppress_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let exceptions = value::tuple_new(args.to_vec());
    let exception_roots = heap::root_values(&[exceptions]);
    value::instance_setattr(instance, "_exceptions".to_string(), exceptions);
    // CPython's `suppress` class docstring is inherited by instances; the
    // native class has none, so publish the concrete `None` slot the class
    // attribute reports instead of leaving `__doc__` absent.
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(exception_roots);
    heap::release_roots(roots);
    instance
}

/// `suppress.__exit__(exc_type, exc, tb)`: `True` when the block exception's
/// type is one of the stored classes (or a subclass), `False` otherwise.
fn suppress_exit(manager: i64, exc_type: i64, exception: i64) -> i64 {
    if exc_type == NONE {
        return FALSE;
    }
    let Some(exceptions) = value::instance_attr(manager, "_exceptions") else {
        return FALSE;
    };
    let Some(classes) = value::as_tuple(exceptions) else {
        return FALSE;
    };
    let suppressed = classes
        .iter()
        .any(|&class| value::is_subclass_of(exc_type, class));
    if suppressed {
        return TRUE;
    }
    // `ExceptionGroup` members are matched individually: `suppress(ValueError)`
    // around a group raises the remaining `KeyError`s as their own group, and
    // suppresses the whole group when every leaf matched.
    let is_group = value::exception_data(exception)
        .is_some_and(|data| exc::is_group_tag(data.tag));
    if !is_group {
        return FALSE;
    }
    let matcher = [exceptions];
    let roots = heap::root_values(&matcher);
    let result = crate::core::methods::call(
        exception,
        b"split".as_ptr(),
        5,
        matcher.len(),
        matcher.as_ptr(),
    );
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    let Some(pair) = value::as_tuple(result) else {
        return NONE;
    };
    match pair.get(1).copied().unwrap_or(NONE) {
        NONE => TRUE,
        rest => {
            let roots = heap::root_values(&[rest]);
            let raised = exc::raise_value(rest);
            heap::release_roots(roots);
            raised
        }
    }
}

/// Cached `contextlib.nullcontext` class. `__enter__` returns `enter_result`
/// (read back from the instance, so one manager is reusable) and `__exit__`
/// returns `False`, which keeps exceptions propagating.
fn nullcontext_class() -> i64 {
    const KEY: &str = "contextlib.nullcontext.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_nullcontext_enter", 1);
    let exit = value::native_function_new("contextlib", "_nullcontext_exit", 4);
    let aenter = value::native_function_new("contextlib", "_nullcontext_aenter", 1);
    let aexit = value::native_function_new("contextlib", "_nullcontext_aexit", 4);
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
        ("__aenter__".to_string(), aenter),
        ("__aexit__".to_string(), aexit),
    ];
    let method_roots = heap::root_values(&[enter, exit, aenter, aexit]);
    let class = value::class_new("nullcontext".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.nullcontext(enter_result=None)`.
fn nullcontext_new(enter_result: i64) -> i64 {
    let class = nullcontext_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, enter_result]);
    value::instance_setattr(instance, "enter_result".to_string(), enter_result);
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(roots);
    instance
}

/// Entry of the coroutine returned by `nullcontext.__aenter__`.
extern "C" fn nullcontext_aenter_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is the `[enter_result]` buffer created by
    // `coroutine_new`.
    unsafe { *argv }
}

/// `nullcontext.__aenter__`: CPython declares it `async def`, so the call
/// returns a coroutine. Awaiting the `enter_result` directly instead would
/// treat a generator or async generator result as the awaitable itself.
fn nullcontext_aenter(manager: i64) -> i64 {
    let result = value::instance_attr(manager, "enter_result").unwrap_or(NONE);
    let roots = heap::root_values(&[result]);
    let coroutine = coroutine_new(nullcontext_aenter_entry, vec![result]);
    heap::release_roots(roots);
    coroutine
}

/// Cached `redirect_stdout`/`redirect_stderr` class. The manager keeps a
/// stack of previous targets in `_old_targets`, so one instance is both
/// reusable and re-entrant, matching CPython's `_RedirectStream`.
fn redirect_class(stdout: bool) -> i64 {
    let key = if stdout {
        "contextlib.redirect_stdout.class"
    } else {
        "contextlib.redirect_stderr.class"
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let (class_name, enter_name, exit_name) = if stdout {
        (
            "redirect_stdout",
            "_redirect_stdout_enter",
            "_redirect_stdout_exit",
        )
    } else {
        (
            "redirect_stderr",
            "_redirect_stderr_enter",
            "_redirect_stderr_exit",
        )
    };
    let enter = value::native_function_new("contextlib", enter_name, 1);
    let exit = value::native_function_new("contextlib", exit_name, 4);
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
    let class = value::class_new(class_name.to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `redirect_stdout(new_target)` / `redirect_stderr(new_target)`. Constructing
/// the manager never rebinds the stream; only `__enter__` does.
fn redirect_new(stdout: bool, new_target: i64) -> i64 {
    let class = redirect_class(stdout);
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, new_target]);
    let old_targets = value::list_new(Vec::new());
    let list_roots = heap::root_values(&[old_targets]);
    value::instance_setattr(instance, "_new_target".to_string(), new_target);
    value::instance_setattr(instance, "_old_targets".to_string(), old_targets);
    // The class docstring is `None` in this subset; expose the slot so an
    // instance reports it instead of raising `AttributeError`.
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    instance
}

/// `_RedirectStream.__enter__`: save the live `sys.<stream>` value on the
/// instance's stack, rebind the module attribute and return the new target.
fn redirect_enter(manager: i64, stream: &str) -> i64 {
    let previous = module_get_by_name("sys", stream);
    let new_target = value::instance_attr(manager, "_new_target").unwrap_or(NONE);
    let roots = heap::root_values(&[manager, previous, new_target]);
    if let Some(old_targets) = value::instance_attr(manager, "_old_targets") {
        let _ = container::list_append(old_targets, previous);
    }
    set_sys_stream(stream, new_target);
    heap::release_roots(roots);
    new_target
}

/// `_RedirectStream.__exit__`: restore the most recent saved target and
/// report `False`, so the block exception keeps propagating.
fn redirect_exit(manager: i64, stream: &str) -> i64 {
    let previous = value::instance_attr(manager, "_old_targets")
        .and_then(|old_targets| {
            let mut items = value::list_items_mut(old_targets)?;
            items.pop()
        })
        .unwrap_or(NONE);
    let roots = heap::root_values(&[previous]);
    set_sys_stream(stream, previous);
    heap::release_roots(roots);
    FALSE
}

/// Rebinds one of `sys`'s standard streams through the module override table,
/// which is what `module.name` reads resolve first.
fn set_sys_stream(stream: &str, target: i64) {
    globals::set_attribute_override("sys", stream, target);
    if let Some(dict) = cached_module_dict("sys") {
        insert_namespace_entry(dict, stream, target);
    }
}

/// Shared `sys.stdin`/`stdout`/`stderr` value.
///
/// CPython's standard streams are stable objects: repeated reads return the
/// same stream, which `contextlib.redirect_stdout` relies on when it compares
/// the restored target with the original one.
pub(crate) fn std_stream_constant(fd: i64) -> i64 {
    let key = match fd {
        0 => "sys.stdin.stream",
        1 => "sys.stdout.stream",
        _ => "sys.stderr.stream",
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let stream = value::std_stream_new(fd as i32);
    globals::registry_set(key, stream);
    stream
}

/// Cached `contextlib.ContextDecorator` base class. Subclasses provide
/// `__enter__`/`__exit__`; `__call__` wraps a function in `with self:` and
/// `_recreate_cm` is the per-call hook (CPython returns `self`).
fn contextdecorator_class() -> i64 {
    const KEY: &str = "contextlib.ContextDecorator.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let call = value::native_function_new("contextlib", "_contextdecorator_call", 2);
    let recreate = value::native_function_new("contextlib", "_contextdecorator_recreate_cm", 1);
    let methods = vec![
        ("__call__".to_string(), call),
        ("_recreate_cm".to_string(), recreate),
    ];
    let method_roots = heap::root_values(&[call, recreate]);
    let class = value::class_new("ContextDecorator".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `ContextDecorator.__call__(func)`: a wrapper that runs `func` inside the
/// manager. The bound `(manager, func)` pair reaches
/// `_contextdecorator_invoke`, which keeps the call-site keywords for `func`.
fn contextdecorator_call(args: &[i64]) -> i64 {
    let (Some(&manager), Some(&function)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "contextlib.ContextDecorator.__call__() missing the decorated function",
        );
    };
    let wrapper = value::native_function_new("contextlib", "_contextdecorator_invoke", usize::MAX);
    let roots = heap::root_values(&[manager, function, wrapper]);
    let result = value::partial_new(wrapper, vec![manager, function]);
    heap::release_roots(roots);
    result
}

/// Body of the wrapper `ContextDecorator.__call__` returns: enter the
/// manager's `_recreate_cm()`, call the decorated function, then exit with
/// the in-flight exception (if any), re-raising it unless the exit suppresses
/// it.
fn contextdecorator_invoke(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let (Some(&context), Some(&function)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "contextlib._contextdecorator_invoke() missing the decorated function",
        );
    };
    let positional = args.get(2..).unwrap_or(&[]);
    let roots = heap::root_values(&[context, function]);
    let manager =
        crate::core::methods::call(context, b"_recreate_cm".as_ptr(), 12, 0, std::ptr::null());
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let manager_roots = heap::root_values(&[manager]);
    let entered =
        crate::core::methods::call(manager, b"__enter__".as_ptr(), 9, 0, std::ptr::null());
    if exc::pending() {
        heap::release_roots(manager_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let entered_roots = heap::root_values(&[entered]);
    let result = if keywords.is_empty() {
        crate::core::builtins::call(function, positional.len(), positional.as_ptr())
    } else {
        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
        let mut keyword_values: Vec<i64> = positional.to_vec();
        for (name, keyword) in keywords {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*keyword);
            keyword_values.push(*keyword);
        }
        let keyword_roots = heap::root_values(&keyword_values);
        let result = crate::core::builtins::call_kw(
            function,
            positional.len(),
            positional.as_ptr(),
            keywords.len(),
            pairs.as_ptr(),
        );
        heap::release_roots(keyword_roots);
        result
    };
    heap::release_roots(entered_roots);
    if !exc::pending() {
        let details = [NONE, NONE, NONE];
        let _ = crate::core::methods::call(manager, b"__exit__".as_ptr(), 8, 3, details.as_ptr());
        heap::release_roots(manager_roots);
        heap::release_roots(roots);
        return if exc::pending() { NONE } else { result };
    }
    let tag = exc::pending_tag();
    let error = exc::pending_value();
    let _ = exc::clear();
    let error_roots = heap::root_values(&[error]);
    let details = [exc::exception_class(tag as u32), error, NONE];
    let outcome = crate::core::methods::call(manager, b"__exit__".as_ptr(), 8, 3, details.as_ptr());
    if exc::pending() {
        heap::release_roots(error_roots);
        heap::release_roots(manager_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let suppressed = value::truthy(outcome);
    let raised = if suppressed {
        NONE
    } else {
        exc::raise_value(error)
    };
    heap::release_roots(error_roots);
    heap::release_roots(manager_roots);
    heap::release_roots(roots);
    raised
}

/// `contextlib.nullcontext(enter_result=None)`: CPython's no-op context
/// manager as a native class instance. `__enter__` returns `enter_result`
/// (read back from the instance, so the same manager can be reused) and
/// `__exit__` returns `False`, which keeps exceptions propagating.
///
/// `contextlib.suppress` returns a native context manager too. The subset does
/// not suppress exceptions; its `__exit__` returns `None` and the normal block
/// path is supported.
///
/// `contextlib.contextmanager(func)` returns a `functools.partial`-shaped
/// callable that binds `func` to `_contextmanager_call`. Calling it invokes
/// `func` with the call arguments (keywords included) and wraps the resulting
/// generator in a `_GeneratorContextManager`. `__enter__` advances the
/// generator once; `__exit__` throws the block's exception into it (or calls
/// `next` on the normal path) and reports whether the exception was
/// suppressed, following CPython's `_GeneratorContextManager` rules.
///
/// `contextlib.closing(thing)` and `contextlib.ExitStack()` are native
/// context managers; their helpers live below.
fn contextlib_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "suppress" => suppress_new(args),
        "_suppress_enter" => NONE,
        "_suppress_exit" => suppress_exit(args[0], args[1], args[2]),
        "nullcontext" => nullcontext_new(args.first().copied().unwrap_or(NONE)),
        // `redirect_stdout(new_target)`/`redirect_stderr(new_target)`: the
        // constructor only records the target; `__enter__` rebinds the stream.
        "redirect_stdout" => redirect_new(true, args[0]),
        "redirect_stderr" => redirect_new(false, args[0]),
        "_redirect_stdout_enter" => redirect_enter(args[0], "stdout"),
        "_redirect_stdout_exit" => redirect_exit(args[0], "stdout"),
        "_redirect_stderr_enter" => redirect_enter(args[0], "stderr"),
        "_redirect_stderr_exit" => redirect_exit(args[0], "stderr"),
        "ContextDecorator" => value::instance_new(contextdecorator_class()),
        "_contextdecorator_call" => contextdecorator_call(args),
        "_contextdecorator_recreate_cm" => args.first().copied().unwrap_or(NONE),
        "_contextdecorator_invoke" => contextdecorator_invoke(args, &[]),
        "_nullcontext_enter" => value::instance_attr(args[0], "enter_result").unwrap_or(NONE),
        "_nullcontext_aenter" => nullcontext_aenter(args[0]),
        // Returning false keeps the exception raised by the block.
        "_nullcontext_exit" | "_nullcontext_aexit" => value::bool_value(false),
        // The decorator keeps `func` as the partial's bound argument; the
        // wrapper value does not need its own class.
        "contextmanager" => {
            let Some(&function) = args.first() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "contextlib.contextmanager() missing required argument 'func'",
                );
            };
            let roots = heap::root_values(&[function]);
            let wrapper =
                value::native_function_new("contextlib", "_contextmanager_call", usize::MAX);
            let wrapper_roots = heap::root_values(&[wrapper]);
            let result = value::partial_new(wrapper, vec![function]);
            contextlib_copy_function_metadata(function, result);
            heap::release_roots(wrapper_roots);
            heap::release_roots(roots);
            result
        }
        "_contextmanager_call" => match args.split_first() {
            Some((&function, rest)) => contextmanager_wrap(function, rest, &[]),
            None => exc::raise_with_message(
                TYPE_ERROR,
                "contextlib._contextmanager_call() missing the decorated function",
            ),
        },
        "_contextmanager_decorate" => match args {
            [manager, function] => value::context_function_new(*manager, *function),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_GeneratorContextManager.__call__() takes exactly 2 arguments",
            ),
        },
        "_contextmanager_init" => contextmanager_init(args),
        "_contextmanager_enter" => contextmanager_enter(args[0]),
        "_contextmanager_exit" => contextmanager_exit(args[0], args[1], args[2], args[3]),
        "closing" => closing_new(args[0]),
        "_closing_enter" => closing_enter(args[0]),
        "_closing_exit" => closing_exit(args[0]),
        "aclosing" => aclosing_new(args[0]),
        "_aclosing_enter" => aclosing_enter(args[0]),
        "_aclosing_exit" => aclosing_exit(args[0]),
        "chdir" => chdir_new(args[0]),
        "_chdir_enter" => chdir_enter(args[0]),
        "_chdir_exit" => chdir_exit(args[0]),
        "ExitStack" => exitstack_new(),
        "AsyncExitStack" => async_exitstack_new(),
        "_exitstack_enter" => exitstack_enter(args[0]),
        "_exitstack_getattr" => exitstack_getattr_impl(args[0], args[1]),
        "_exitstack_exit" => exitstack_exit(args[0], args[1], args[2], args[3]),
        "_exitstack_close" => exitstack_close(args[0]),
        "_exitstack_enter_context" => exitstack_enter_context(args[0], args[1]),
        "_exitstack_push" => exitstack_push(args[0], args[1]),
        "_exitstack_callback" => match args.split_first() {
            Some((&stack, rest)) => exitstack_callback(stack, rest, &[]),
            None => missing_attribute("contextlib", function),
        },
        "_exitstack_pop_all" => exitstack_pop_all(args[0]),
        "_exitstack_create_exit_wrapper" => match args {
            [cm, cm_exit] => exitstack_create_exit_wrapper(*cm, *cm_exit),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_create_exit_wrapper() takes exactly 2 arguments",
            ),
        },
        "_exitstack_create_cb_wrapper" => exitstack_create_cb_wrapper(args, &[]),
        "_exitstack_push_cm_exit" => match args {
            [stack, cm, cm_exit] => exitstack_push_cm_exit(*stack, *cm, *cm_exit),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_push_cm_exit() takes exactly 3 arguments",
            ),
        },
        "_exitstack_push_async_cm_exit" => match args {
            [stack, cm, cm_exit] => exitstack_push_async_cm_exit(*stack, *cm, *cm_exit),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_push_async_cm_exit() takes exactly 3 arguments",
            ),
        },
        "_exitstack_push_exit_callback" => match args {
            [stack, callback, is_sync] => {
                exitstack_push_exit_callback(*stack, *callback, value::truthy(*is_sync))
            }
            [stack, callback] => exitstack_push_exit_callback(*stack, *callback, true),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_push_exit_callback() takes 2 or 3 arguments",
            ),
        },
        // `asynccontextmanager(func)` and its manager.
        "asynccontextmanager" => {
            let Some(&function) = args.first() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "contextlib.asynccontextmanager() missing required argument 'func'",
                );
            };
            let roots = heap::root_values(&[function]);
            let wrapper = value::native_function_new(
                "contextlib",
                "_asynccontextmanager_call",
                usize::MAX,
            );
            let wrapper_roots = heap::root_values(&[wrapper]);
            let result = value::partial_new(wrapper, vec![function]);
            contextlib_copy_function_metadata(function, result);
            heap::release_roots(wrapper_roots);
            heap::release_roots(roots);
            result
        }
        "_asynccontextmanager_call" => match args.split_first() {
            Some((&function, rest)) => async_contextmanager_wrap(function, rest, &[]),
            None => exc::raise_with_message(
                TYPE_ERROR,
                "contextlib._asynccontextmanager_call() missing the decorated function",
            ),
        },
        "_async_contextmanager_decorate" => async_contextdecorator_call(args),
        "_async_contextmanager_enter" => async_manager_enter(args[0]),
        "_async_contextmanager_exit" => {
            async_manager_exit(args[0], args[1], args[2], args[3])
        }
        "_async_contextmanager_wrapper" => async_contextdecorator_invoke(args, &[]),
        // `AsyncExitStack` methods.
        "_async_exitstack_enter" => async_exitstack_enter(args[0]),
        "_async_exitstack_exit" => {
            async_exitstack_exit(args[0], args[1], args[2], args[3])
        }
        "_async_exitstack_aclose" => async_exitstack_aclose(args[0]),
        "_async_exitstack_enter_context" => {
            async_exitstack_enter_context(args[0], args[1])
        }
        "_async_exitstack_push_exit" => async_exitstack_push_exit(args[0], args[1]),
        "_async_exitstack_push_callback" => match args.split_first() {
            Some((&stack, rest)) => async_exitstack_push_callback(stack, rest, &[]),
            None => missing_attribute("contextlib", function),
        },
        "_async_exitstack_getattr" => exitstack_getattr_impl(args[0], args[1]),
        // `AbstractContextManager`/`AbstractAsyncContextManager` bodies.
        // Enter hands the manager back and exit returns `None`, so the block
        // exception keeps propagating; the async spellings are synchronous
        // native methods (Hydro's native method layer has no suspension
        // point), which matches what the coroutine would return.
        "_abstract_cm_enter" | "_abstract_acm_aenter" => args.first().copied().unwrap_or(NONE),
        "_abstract_cm_exit" | "_abstract_acm_aexit" => NONE,
        "_abstract_cm_subclasshook" => abstract_manager_subclasshook(args, false),
        "_abstract_acm_subclasshook" => abstract_manager_subclasshook(args, true),
        _ => missing_attribute("contextlib", function),
    }
}

/// Keyword-aware `contextlib` dispatch: `_contextmanager_call` forwards the
/// call-site keywords to the decorated generator function, and
/// `_exitstack_callback` keeps them for the registered callback.
fn contextlib_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        // The wrapper `ContextDecorator.__call__` returns forwards every
        // call-site keyword to the decorated function.
        "_contextdecorator_invoke" => contextdecorator_invoke(args, keywords),
        "_contextmanager_call" => match args.split_first() {
            Some((&decorated, rest)) => contextmanager_wrap(decorated, rest, keywords),
            None => exc::raise_with_message(
                TYPE_ERROR,
                "contextlib._contextmanager_call() missing the decorated function",
            ),
        },
        // `ExitStack.callback(callback, *args, **kwargs)` keeps the keyword
        // names for the registered callback.
        "_exitstack_callback" => match args.split_first() {
            Some((&stack, rest)) => exitstack_callback(stack, rest, keywords),
            None => missing_attribute("contextlib", function),
        },
        "_async_exitstack_push_callback" => match args.split_first() {
            Some((&stack, rest)) => async_exitstack_push_callback(stack, rest, keywords),
            None => missing_attribute("contextlib", function),
        },
        // `_create_cb_wrapper(callback, *args, **kwargs)` keeps the keyword
        // names for the generated `_exit_wrapper`.
        "_exitstack_create_cb_wrapper" => exitstack_create_cb_wrapper(args, keywords),
        // The async decorator wrapper forwards every call-site keyword to the
        // decorated coroutine function.
        "_async_contextmanager_wrapper" => async_contextdecorator_invoke(args, keywords),
        "_asynccontextmanager_call" => match args.split_first() {
            Some((&function, rest)) => async_contextmanager_wrap(function, rest, keywords),
            None => exc::raise_with_message(
                TYPE_ERROR,
                "contextlib._asynccontextmanager_call() missing the decorated function",
            ),
        },
        // The generic binder already moved declared parameter names into their
        // positional slots (`nullcontext(enter_result=...)`), so a call with no
        // remaining names dispatches positionally.
        _ => {
            if keywords.is_empty() {
                return contextlib_call(function, args);
            }
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("contextlib.{function}() does not accept keyword arguments"),
            )
        }
    }
}

// `closing` and `ExitStack`

/// The cached `closing` class. `closing(thing)` stores the wrapped object in
/// `thing`; `__enter__` returns it and `__exit__` calls its `close()` method
/// before reporting `False`, so an exception raised by the block still
/// propagates.
fn closing_class() -> i64 {
    const KEY: &str = "contextlib.closing.class";
    if let Some(cached) = crate::core::globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_closing_enter", 1);
    let exit = value::native_function_new("contextlib", "_closing_exit", 4);
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
    let class = value::class_new("closing".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.closing(thing)`.
fn closing_new(thing: i64) -> i64 {
    let class = closing_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, thing]);
    value::instance_setattr(instance, "thing".to_string(), thing);
    // The class's `__doc__` is `None`; instances report it like CPython's
    // inherited class docstring rather than raising `AttributeError`.
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(roots);
    instance
}

/// `closing.__enter__`: hand back the wrapped object.
fn closing_enter(closer: i64) -> i64 {
    value::instance_attr(closer, "thing").unwrap_or_else(|| {
        exc::raise_with_message(ATTRIBUTE_ERROR, "'closing' object has no attribute 'thing'")
    })
}

/// `closing.__exit__`: call `thing.close()` on both the normal and the
/// exceptional path, then report `False` so the block exception keeps
/// propagating. An exception raised by `close()` replaces it.
fn closing_exit(closer: i64) -> i64 {
    let Some(thing) = value::instance_attr(closer, "thing") else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'closing' object has no attribute 'thing'",
        );
    };
    let roots = heap::root_values(&[thing]);
    let close = crate::core::methods::getattr(thing, b"close".as_ptr(), 5);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let close_roots = heap::root_values(&[close]);
    let _ = crate::core::builtins::call(close, 0, std::ptr::null());
    heap::release_roots(close_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    FALSE
}

/// The cached `ExitStack` class. Every registered callback is stored in the
/// instance's `callbacks` list as
/// `(callable, args_tuple, kwargs_dict, suppresses)` and invoked
/// last-in-first-out, mirroring CPython's `_exit_callbacks` deque.
fn exitstack_class() -> i64 {
    const KEY: &str = "contextlib.ExitStack.class";
    if let Some(cached) = crate::core::globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_exitstack_enter", 1);
    let exit = value::native_function_new("contextlib", "_exitstack_exit", 4);
    let enter_context = value::native_function_new("contextlib", "_exitstack_enter_context", 2);
    let push = value::native_function_new("contextlib", "_exitstack_push", 2);
    let callback = value::native_function_new("contextlib", "_exitstack_callback", usize::MAX);
    let pop_all = value::native_function_new("contextlib", "_exitstack_pop_all", 1);
    let close = value::native_function_new("contextlib", "_exitstack_close", 1);
    let getattr = value::native_function_new("contextlib", "_exitstack_getattr", 2);
    let create_exit_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_exit_wrapper", 2);
    let create_cb_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_cb_wrapper", usize::MAX);
    let push_cm_exit =
        value::native_function_new("contextlib", "_exitstack_push_cm_exit", 3);
    let push_exit_callback =
        value::native_function_new("contextlib", "_exitstack_push_exit_callback", 3);
    let methods = vec![
        ("__enter__".to_string(), enter, hydro_ir::MethodKind::Normal),
        ("__exit__".to_string(), exit, hydro_ir::MethodKind::Normal),
        (
            "enter_context".to_string(),
            enter_context,
            hydro_ir::MethodKind::Normal,
        ),
        ("push".to_string(), push, hydro_ir::MethodKind::Normal),
        (
            "callback".to_string(),
            callback,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "pop_all".to_string(),
            pop_all,
            hydro_ir::MethodKind::Normal,
        ),
        ("close".to_string(), close, hydro_ir::MethodKind::Normal),
        (
            "_create_exit_wrapper".to_string(),
            create_exit_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_create_cb_wrapper".to_string(),
            create_cb_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_push_cm_exit".to_string(),
            push_cm_exit,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "_push_exit_callback".to_string(),
            push_exit_callback,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__getattr__".to_string(),
            getattr,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let method_roots = heap::root_values(&[
        enter,
        exit,
        enter_context,
        push,
        callback,
        pop_all,
        close,
        getattr,
        create_exit_wrapper,
        create_cb_wrapper,
        push_cm_exit,
        push_exit_callback,
    ]);
    // `__doc__` is a class slot so an instance created by the generic class
    // call (no native constructor runs) still reports the class docstring
    // instead of raising `AttributeError`.
    let attrs = vec![("__doc__".to_string(), NONE)];
    let class = value::class_new_full("ExitStack".to_string(), NONE, methods, attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.ExitStack()`.
fn exitstack_new() -> i64 {
    let class = exitstack_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let callbacks = value::list_new(Vec::new());
    let callback_roots = heap::root_values(&[callbacks]);
    value::instance_setattr(instance, "_exit_callbacks".to_string(), callbacks);
    heap::release_roots(callback_roots);
    heap::release_roots(roots);
    instance
}

/// The stack's callback list, or `None` when `stack` is not an `ExitStack`.
fn exitstack_callbacks(stack: i64) -> Option<i64> {
    if let Some(callbacks) = value::instance_attr(stack, "_exit_callbacks") {
        return Some(callbacks);
    }
    let callbacks = value::list_new(Vec::new());
    let roots = heap::root_values(&[callbacks]);
    value::instance_setattr(stack, "_exit_callbacks".to_string(), callbacks);
    heap::release_roots(roots);
    if exc::pending() {
        let _ = exc::clear();
        return None;
    }
    Some(callbacks)
}

/// Pops the most recently registered callback entry.
///
/// The tuple layout is `[callable, exposed, args, kwargs, suppress, await]`:
/// `exposed` is the value CPython stores in `_exit_callbacks` (a bound
/// `__exit__`/`__aexit__` method or the `_exit_wrapper` function), while
/// `callable` names the plain callback for callbacks. Tests inspect the
/// stored tuple directly, so `exposed` keeps CPython's position.
fn exitstack_pop_entry(stack: i64) -> Option<(i64, i64, i64, i64, bool, bool)> {
    let callbacks = exitstack_callbacks(stack)?;
    let entry = {
        let mut items = value::list_items_mut(callbacks)?;
        items.pop()?
    };
    match value::as_tuple(entry)? {
        [function, exposed, args, keywords, suppress, awaits] => Some((
            *function,
            *exposed,
            *args,
            *keywords,
            *suppress == TRUE,
            *awaits == TRUE,
        )),
        _ => None,
    }
}

/// Registers a callback entry.
///
/// `callable` is the plain target (the callback itself for `callback`), and
/// `exposed` is the value CPython keeps in `_exit_callbacks`: a bound
/// `__exit__`/`__aexit__` method or the generated `_exit_wrapper`. `suppress`
/// says whether a truthy result suppresses the block exception
/// (`push`/`enter_context` yes, `callback` no); `awaits` says the call returns
/// an awaitable whose result has to be driven before it is inspected.
fn exitstack_push_entry(
    stack: i64,
    callable: i64,
    exposed: i64,
    positional: &[i64],
    keywords: &[(String, i64)],
    suppress: bool,
    awaits: bool,
) -> i64 {
    let mut rooted: Vec<i64> = Vec::with_capacity(positional.len() + keywords.len() + 2);
    rooted.push(callable);
    rooted.push(exposed);
    rooted.extend_from_slice(positional);
    rooted.extend(keywords.iter().map(|(_, keyword)| *keyword));
    let roots = heap::root_values(&rooted);
    let args = value::tuple_new(positional.to_vec());
    let args_roots = heap::root_values(&[args]);
    let pairs: Vec<(i64, i64)> = keywords
        .iter()
        .map(|(name, keyword)| (value::str_alloc(name.clone()), *keyword))
        .collect();
    let kwargs = value::dict_new(pairs);
    let keyword_roots = heap::root_values(&[kwargs]);
    let entry = value::tuple_new(vec![
        callable,
        exposed,
        args,
        kwargs,
        value::bool_value(suppress),
        value::bool_value(awaits),
    ]);
    let entry_roots = heap::root_values(&[entry]);
    if let Some(callbacks) = exitstack_callbacks(stack) {
        let _ = container::list_append(callbacks, entry);
    }
    heap::release_roots(entry_roots);
    heap::release_roots(keyword_roots);
    heap::release_roots(args_roots);
    heap::release_roots(roots);
    NONE
}

/// Body of CPython's `_exit_wrapper`.
///
/// The wrapper is a closure over `(callback, args, kwargs)` and takes the
/// three exception details, discarding them: `callback(*args, **kwargs)`.
/// Keeping it a real function value preserves `__wrapped__` and the
/// introspection attributes the tests read.
extern "C" fn exitstack_callback_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is the wrapper's capture/argument buffer. The first three
    // entries are the captures installed by `exitstack_callback_wrapper`; the
    // remaining three are the exception details, which the wrapper ignores.
    let (callback, args, keywords) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    let result = exitstack_invoke(callback, args, keywords, &[]);
    if exc::pending() {
        let error = exc::pending_value();
        exc::prepend_synthetic_traceback(
            error,
            "_exit_wrapper",
            contextlib_source_path(),
            482,
        );
    }
    result
}

/// Vendored contextlib source path used by synthetic traceback frames so
/// `traceback.extract_tb` can resolve the expected source lines.
fn contextlib_source_path() -> String {
    crate::modules::bundled_stdlib_root()
        .map(|root| root.join("contextlib.py").to_string_lossy().into_owned())
        .unwrap_or_else(|| "contextlib.py".to_string())
}

/// Builds the `_exit_wrapper` function for `ExitStack.callback`.
fn exitstack_callback_wrapper(
    function: i64,
    positional: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let mut rooted: Vec<i64> = Vec::with_capacity(positional.len() + keywords.len() + 1);
    rooted.push(function);
    rooted.extend_from_slice(positional);
    rooted.extend(keywords.iter().map(|(_, keyword)| *keyword));
    let roots = heap::root_values(&rooted);
    let args = value::tuple_new(positional.to_vec());
    let args_roots = heap::root_values(&[args]);
    let pairs: Vec<(i64, i64)> = keywords
        .iter()
        .map(|(name, keyword)| (value::str_alloc(name.clone()), *keyword))
        .collect();
    let kwargs = value::dict_new(pairs);
    let keyword_roots = heap::root_values(&[kwargs]);
    let captures = heap::root_values(&[function, args, kwargs]);
    let wrapper = value::closure_new_with_flags(
        exitstack_callback_entry as *const () as usize,
        3,
        "_exit_wrapper".to_string(),
        vec![function, args, kwargs],
        0,
    );
    heap::release_roots(captures);
    let _ = value::function_setattr(wrapper, "__wrapped__", function);
    heap::release_roots(keyword_roots);
    heap::release_roots(args_roots);
    heap::release_roots(roots);
    wrapper
}

/// Invokes a stored callback entry with the exception details.
fn exitstack_invoke_entry(exposed: i64, details: [i64; 3], awaits: bool) -> i64 {
    let mut buffer = details;
    let result = crate::core::builtins::call(exposed, buffer.len(), buffer.as_mut_ptr());
    if awaits {
        crate::fiber::await_value(result)
    } else {
        result
    }
}

/// Invokes a stored callback, prefixing `prefix` to its bound positional
/// arguments and appending its bound keyword arguments.
fn exitstack_invoke(function: i64, args: i64, keywords: i64, prefix: &[i64]) -> i64 {
    let stored = value::as_tuple(args).unwrap_or(&[]);
    let mut positional: Vec<i64> = Vec::with_capacity(prefix.len() + stored.len());
    positional.extend_from_slice(prefix);
    positional.extend_from_slice(stored);
    let binding: Vec<(String, i64)> = value::as_dict(keywords)
        .map(|entries| {
            entries
                .iter()
                .map(|(name, keyword)| (value::as_str(*name).unwrap_or("").to_string(), *keyword))
                .collect()
        })
        .unwrap_or_default();
    let roots = heap::root_values(&positional);
    let result = if binding.is_empty() {
        crate::core::builtins::call(function, positional.len(), positional.as_ptr())
    } else {
        let mut pairs: Vec<i64> = Vec::with_capacity(binding.len() * 2);
        for (name, keyword) in &binding {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*keyword);
        }
        crate::core::builtins::call_kw(
            function,
            positional.len(),
            positional.as_ptr(),
            binding.len(),
            pairs.as_ptr(),
        )
    };
    heap::release_roots(roots);
    result
}

/// `ExitStack.__enter__`: the stack is its own manager.
fn exitstack_enter(stack: i64) -> i64 {
    stack
}

/// Resolves a context-manager protocol method the way the `with` statement
/// does: special methods are looked up on the type, so an instance attribute
/// named `__enter__` never shadows the protocol. Returns the callable target
/// and the value CPython exposes in `_exit_callbacks` (a bound method for
/// class-level methods).
fn protocol_method(object: i64, name: &str) -> Option<(i64, i64)> {
    if let Some(class) = value::instance_class_value(object) {
        let entry = value::class_lookup(class, name)?;
        return Some(match entry {
            value::ClassEntry::Method(kind, function) => {
                let target = match kind {
                    hydro_ir::MethodKind::Staticmethod => function,
                    hydro_ir::MethodKind::Classmethod => {
                        value::partial_new(function, vec![class])
                    }
                    hydro_ir::MethodKind::Normal | hydro_ir::MethodKind::Property => {
                        value::partial_new(function, vec![object])
                    }
                };
                let exposed = match kind {
                    hydro_ir::MethodKind::Staticmethod => function,
                    _ => value::bound_method_new(object, name.to_string()),
                };
                (target, exposed)
            }
            value::ClassEntry::Attr(item) => {
                // A descriptor installed as a class attribute (`unittest.mock`'s
                // `MagicProxy`) must run `__get__(None, owner)` for the special
                // method lookup, exactly like the `with` statement and `getattr`.
                if let Some(resolved) =
                    crate::core::methods::descriptor_get(item, object, class)
                {
                    return Some((resolved, resolved));
                }
                if value::as_function(item).is_some() {
                    (
                        value::partial_new(item, vec![object]),
                        value::bound_method_new(object, name.to_string()),
                    )
                } else {
                    (item, item)
                }
            }
        });
    }
    // Native receivers without a Hydro class (files, sockets, ...) expose
    // their protocol methods through the per-type method dispatch.
    let method = crate::core::methods::getattr(object, name.as_ptr(), name.len());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            let _ = exc::clear();
        }
        return None;
    }
    Some((method, method))
}

/// Reports CPython's `TypeError` when `enter_context` receives an object
/// without the context-manager protocol.
fn missing_context_protocol(manager: i64, asynchronous: bool) -> i64 {
    let protocol = if asynchronous {
        "asynchronous context manager"
    } else {
        "the context manager"
    };
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object does not support {protocol} protocol",
            value::type_name(manager)
        ),
    )
}

/// `ExitStack.enter_context(cm)`: enter `cm`, register its `__exit__` and
/// return the entry value. The protocol methods are resolved before
/// `__enter__` runs, so an object whose `__enter__` fails is not registered.
fn exitstack_enter_context(stack: i64, manager: i64) -> i64 {
    let Some((enter, _)) = protocol_method(manager, "__enter__") else {
        if exc::pending() {
            return NONE;
        }
        return missing_context_protocol(manager, false);
    };
    let Some((exit, exposed)) = protocol_method(manager, "__exit__") else {
        if exc::pending() {
            return NONE;
        }
        return missing_context_protocol(manager, false);
    };
    let roots = heap::root_values(&[manager, enter, exit, exposed]);
    let result = crate::core::builtins::call(enter, 0, std::ptr::null());
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[result]);
    exitstack_push_entry(stack, exit, exposed, &[], &[], true, false);
    heap::release_roots(roots);
    result
}

/// `ExitStack.push(cm_or_callable)`: register `cm.__exit__`, or the callable
/// itself when it has no `__exit__` attribute, and return the registered
/// object so `push` also works as a decorator.
fn exitstack_push(stack: i64, exit: i64) -> i64 {
    if let Some((target, exposed)) = protocol_method(exit, "__exit__") {
        exitstack_push_entry(stack, target, exposed, &[], &[], true, false);
        return exit;
    }
    if exc::pending() {
        return NONE;
    }
    exitstack_push_entry(stack, exit, exit, &[], &[], true, false);
    exit
}

/// `_BaseExitStack._create_exit_wrapper(cm, cm_exit)`: CPython's
/// `MethodType(cm_exit, cm)`, which binds the receiver to the unbound
/// `__exit__` method. The native partial performs the same call.
fn exitstack_create_exit_wrapper(cm: i64, cm_exit: i64) -> i64 {
    if value::as_function(cm_exit).is_some() {
        value::partial_new(cm_exit, vec![cm])
    } else {
        cm_exit
    }
}

/// `_BaseExitStack._create_cb_wrapper(callback, *args, **kwargs)`: the
/// `_exit_wrapper` closure CPython's `callback` registers.
fn exitstack_create_cb_wrapper(
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let Some((&function, positional)) = args.split_first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_create_cb_wrapper() missing required argument 'callback'",
        );
    };
    exitstack_callback_wrapper(function, positional, keywords)
}

/// `_BaseExitStack._push_cm_exit(cm, cm_exit)`: register the manager's exit
/// method as a suppressing callback.
fn exitstack_push_cm_exit(stack: i64, cm: i64, cm_exit: i64) -> i64 {
    let roots = heap::root_values(&[cm, cm_exit]);
    let wrapper = exitstack_create_exit_wrapper(cm, cm_exit);
    let wrapper_roots = heap::root_values(&[wrapper]);
    exitstack_push_entry(stack, cm_exit, wrapper, &[], &[], true, false);
    heap::release_roots(wrapper_roots);
    heap::release_roots(roots);
    NONE
}

/// `AsyncExitStack._push_async_cm_exit(cm, cm_exit)`: the awaitable spelling
/// of `_push_cm_exit`.
fn exitstack_push_async_cm_exit(stack: i64, cm: i64, cm_exit: i64) -> i64 {
    let roots = heap::root_values(&[cm, cm_exit]);
    let wrapper = exitstack_create_exit_wrapper(cm, cm_exit);
    let wrapper_roots = heap::root_values(&[wrapper]);
    exitstack_push_entry(stack, cm_exit, wrapper, &[], &[], true, true);
    heap::release_roots(wrapper_roots);
    heap::release_roots(roots);
    NONE
}

/// `_BaseExitStack._push_exit_callback(callback, is_sync=True)`: register an
/// already-built callback. `is_sync` false marks an awaitable callback.
fn exitstack_push_exit_callback(stack: i64, callback: i64, is_sync: bool) -> i64 {
    let roots = heap::root_values(&[callback]);
    exitstack_push_entry(stack, callback, callback, &[], &[], true, !is_sync);
    heap::release_roots(roots);
    NONE
}

/// `ExitStack.callback(function, *args, **kwargs)`: register a plain callable
/// and return it. The callback runs with exactly the bound arguments through
/// CPython's `_exit_wrapper`, which cannot suppress the block exception.
fn exitstack_callback(stack: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some((&function, positional)) = args.split_first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "ExitStack.callback() missing required argument 'callback'",
        );
    };
    exitstack_async_callback_entry(stack, function, positional, keywords, false);
    function
}

/// Shared body of `callback`/`push_async_callback`: builds the `_exit_wrapper`
/// closure and registers it. `awaits` drives the callback's coroutine inside
/// the unwinding loop.
fn exitstack_async_callback_entry(
    stack: i64,
    function: i64,
    positional: &[i64],
    keywords: &[(String, i64)],
    awaits: bool,
) -> i64 {
    let roots = heap::root_values(&[function]);
    let wrapper = exitstack_callback_wrapper(function, positional, keywords);
    heap::release_roots(roots);
    exitstack_push_entry(
        stack,
        function,
        wrapper,
        positional,
        keywords,
        false,
        awaits,
    );
    NONE
}

/// `ExitStack.pop_all()`: move the pending callbacks to a fresh stack and
/// return it, leaving this stack empty. The old stack keeps working; callbacks
/// registered on it later run before the transferred ones.
fn exitstack_pop_all(stack: i64) -> i64 {
    let Some(callbacks) = exitstack_callbacks(stack) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'ExitStack' object has no attribute '_exit_callbacks'",
        );
    };
    // CPython builds `type(self)()`, so a subclass keeps its own type (and
    // any overridden `__init__` runs) on the transferred stack. Construct it
    // before touching the receiver's list, matching CPython when the
    // constructor raises.
    let class = value::instance_class_value(stack).unwrap_or_else(exitstack_class);
    let roots = heap::root_values(&[stack, callbacks, class]);
    let new_stack = crate::core::builtins::call(class, 0, std::ptr::null());
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let new_roots = heap::root_values(&[new_stack]);
    let fresh = value::list_new(Vec::new());
    let fresh_roots = heap::root_values(&[fresh]);
    value::instance_setattr(stack, "_exit_callbacks".to_string(), fresh);
    value::instance_setattr(new_stack, "_exit_callbacks".to_string(), callbacks);
    heap::release_roots(new_roots);
    heap::release_roots(fresh_roots);
    heap::release_roots(roots);
    new_stack
}

/// `ExitStack.close()`: immediately unwind the stack with no exception
/// information, in LIFO order. Returns `None`; an exception raised by a
/// callback propagates.
fn exitstack_close(stack: i64) -> i64 {
    let _ = exitstack_exit(stack, NONE, NONE, NONE);
    NONE
}

/// Restores CPython's exception-context chain while unwinding a stack.
///
/// A callback that raises is implicitly chained to the exception its handler
/// is running under (`sys.exception()` at `__exit__` entry), but CPython's
/// `ExitStack.__exit__` presents the callbacks as nested `with` statements, so
/// the new exception's context points at the exception previously being
/// unwound instead. Walking past an already-correct context keeps an explicit
/// `__context__ = None` intact (see CPython issue 20317/20335).
fn fix_exception_context(mut new_exc: i64, old_exc: i64, frame_exc: i64) {
    loop {
        let Some(context) = exc::exception_attr(new_exc, "__context__") else {
            return;
        };
        if context == NONE || context == old_exc {
            return;
        }
        if context == frame_exc {
            break;
        }
        new_exc = context;
    }
    let _ = crate::core::methods::setattr(new_exc, b"__context__".as_ptr(), 11, old_exc);
}

/// `ExitStack.__exit__(exc_type, exc, tb)`: unwind the registered callbacks
/// LIFO, passing the in-flight exception to each exit. A truthy exit result
/// suppresses the block exception (subsequent callbacks then see `None`);
/// plain `callback` entries never suppress, like CPython's wrapper. A failing
/// exit replaces the exception being unwound and is chained in front of it;
/// unwinding continues so every manager still gets its cleanup. Returns `True`
/// only when the block exception was received and suppressed.
fn exitstack_exit(stack: i64, exc_type: i64, exception: i64, traceback: i64) -> i64 {
    let received = exception != NONE;
    let frame_exc = value::as_tuple(exc::exc_info())
        .and_then(|items| items.get(1).copied())
        .unwrap_or(NONE);
    let type_of = |exception: i64| {
        value::exception_data(exception)
            .map(|data| exc::exception_class(data.tag))
            .unwrap_or(NONE)
    };
    let mut current = if received { exception } else { NONE };
    let mut details = if received {
        // CPython derives the first argument from the exception itself, so a
        // caller that passes only the value still gives the exits a type.
        let exception_type = if exc_type != NONE {
            exc_type
        } else {
            type_of(exception)
        };
        [exception_type, exception, traceback]
    } else {
        [NONE, NONE, NONE]
    };
    let mut suppressed = false;
    let mut pending_raise: Option<i64> = None;
    // The exception being unwound stays out of the pending slot while the
    // remaining callbacks run, so root it explicitly.
    let scope = heap::root_values(&[]);
    while let Some((function, exposed, args, keywords, suppress, awaits)) =
        exitstack_pop_entry(stack)
    {
        let roots = heap::root_values(&[
            function, exposed, args, keywords, details[0], details[1], details[2],
        ]);
        let result = exitstack_invoke_entry(exposed, details, awaits);
        heap::release_roots(roots);
        if exc::pending() {
            let tag = exc::pending_tag();
            let error = exc::pending_value();
            let _ = exc::clear();
            // CPython's ExitStack.__exit__ calls each callback at line 604;
            // the propagated exception records that frame before the handler
            // below catches it.
            exc::prepend_synthetic_traceback(error, "__exit__", contextlib_source_path(), 604);
            fix_exception_context(error, current, frame_exc);
            heap::push_scoped_root(error);
            pending_raise = Some(error);
            current = error;
            details = [
                if value::exception_data(error).is_some() {
                    type_of(error)
                } else {
                    exc::exception_class(tag as u32)
                },
                error,
                NONE,
            ];
            continue;
        }
        if suppress && value::truthy(result) {
            suppressed = true;
            pending_raise = None;
            current = NONE;
            details = [NONE, NONE, NONE];
        }
    }
    let result = match pending_raise {
        Some(error) => {
            // The outer `raise exc` in CPython's ExitStack.__exit__ adds its
            // frame at line 619 before propagating the pending exception.
            exc::prepend_synthetic_traceback(error, "__exit__", contextlib_source_path(), 619);
            // CPython's `raise exc` inside `except BaseException` keeps the
            // chain built above: it re-raises the captured object rather than
            // performing a source-level `raise`, which would add the active
            // handler as `__context__` again. Publishing the object unchanged
            // is the equivalent of `RERAISE`/`_PyErr_SetRaisedException`.
            exc::raise_value_unchained(error)
        }
        None => value::bool_value(received && suppressed),
    };
    heap::release_roots(scope);
    result
}

/// `functools.wraps` for the native `contextmanager` helper.
///
/// CPython decorates the helper with `@wraps(func)`, so the callable returned
/// by `contextmanager(func)` carries the decorated function's name, qualified
/// name, documentation, module, annotations and function dictionary. Hydro
/// represents that helper as a partial-shaped native value, which otherwise
/// exposes none of them; copy the metadata it can carry.
fn contextlib_copy_function_metadata(source: i64, target: i64) {
    let name = value::function_name(source);
    if !name.is_empty() {
        let _ = value::function_setattr(target, "__name__", value::str_alloc(name));
    }
    let qualname = value::function_qualname(source);
    if !qualname.is_empty() {
        let _ = value::function_setattr(target, "__qualname__", value::str_alloc(qualname));
    }
    let doc = value::function_doc(source);
    if doc != NONE {
        let _ = value::function_setattr(target, "__doc__", doc);
    }
    if let Some(module) = value::function_module(source) {
        let _ = value::function_setattr(target, "__module__", module);
    }
    if let Some(annotations) = value::function_annotations(source) {
        let _ = value::function_setattr(target, "__annotations__", annotations);
    }
    for name in value::function_attribute_names(source) {
        if let Some(attribute) = value::function_attribute(source, &name) {
            let _ = value::function_setattr(target, &name, attribute);
        }
    }
}

/// Calls the decorated generator function and wraps the resulting generator.
///
/// The call may raise (a normal function used as a context manager can fail
/// before returning), in which case the exception propagates unchanged. A
/// non-generator result is wrapped anyway; `__enter__` reports the `TypeError`
/// at the point CPython does.
fn contextmanager_wrap(function: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // Keep the operands rooted for `_recreate_cm`'s stored copies while the
    // manager class and instance below may allocate (and collect).
    let mut rooted: Vec<i64> = Vec::with_capacity(args.len() + keywords.len() + 1);
    rooted.push(function);
    rooted.extend_from_slice(args);
    rooted.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&rooted);
    let generator = contextmanager_invoke(function, args, keywords);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let generator_roots = heap::root_values(&[generator]);
    let class = context_manager_class();
    let manager = value::instance_new(class);
    value::instance_setattr(manager, "gen".to_string(), generator);
    // `_GeneratorContextManagerBase.__init__` keeps the call operands for
    // `_recreate_cm` and gives the instance the decorated function's
    // docstring (falling back to the helper class's own doc).
    value::instance_setattr(manager, "func".to_string(), function);
    let args_tuple = value::tuple_new(args.to_vec());
    let args_roots = heap::root_values(&[args_tuple]);
    value::instance_setattr(manager, "args".to_string(), args_tuple);
    heap::release_roots(args_roots);
    let keyword_pairs: Vec<(i64, i64)> = keywords
        .iter()
        .map(|(name, value)| (value::str_alloc(name.clone()), *value))
        .collect();
    let keyword_dict = value::dict_new(keyword_pairs);
    let keyword_roots = heap::root_values(&[keyword_dict]);
    value::instance_setattr(manager, "kwds".to_string(), keyword_dict);
    heap::release_roots(keyword_roots);
    let mut doc = value::function_doc(function);
    if doc == NONE {
        doc = match value::class_own_lookup(class, "__doc__") {
            Some(value::ClassEntry::Attr(doc)) => doc,
            _ => NONE,
        };
    }
    value::instance_setattr(manager, "__doc__".to_string(), doc);
    heap::release_roots(generator_roots);
    heap::release_roots(roots);
    manager
}

/// Calls the decorated function with the stored operands, expanding `args`
/// positionally and `keywords` by name (`func(*args, **keywords)`).
///
/// The call is routed through the keyword binder even without keywords: a
/// generated generator function stores its parameter metadata on the value,
/// and the binder validates the arguments at call time (CPython raises
/// `TypeError` for a bad `woohoo()` call, not at the first `next()`).
fn contextmanager_invoke(function: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut rooted: Vec<i64> = Vec::with_capacity(args.len() + keywords.len() + 1);
    rooted.push(function);
    rooted.extend_from_slice(args);
    rooted.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&rooted);
    let result = if keywords.is_empty() {
        crate::core::builtins::call_kw(function, args.len(), args.as_ptr(), 0, std::ptr::null())
    } else {
        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
        for (name, value) in keywords {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*value);
        }
        crate::core::builtins::call_kw(
            function,
            args.len(),
            args.as_ptr(),
            keywords.len(),
            pairs.as_ptr(),
        )
    };
    heap::release_roots(roots);
    result
}

/// `_GeneratorContextManager.__init__(func, args, kwds)`.
///
/// CPython's `_GeneratorContextManagerBase.__init__` keeps the call operands
/// for `_recreate_cm`, and `_GeneratorContextManager.__init__` calls
/// `func(*args, **kwds)` and stores the generator it returns. Registering the
/// body as the class's `__init__` lets a user subclass
/// `class Mock(_GeneratorContextManager): def __init__(self, *args):
/// super().__init__(*args)` reach it.
fn contextmanager_init(args: &[i64]) -> i64 {
    let [manager, function, call_args, call_kwds] = args else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_GeneratorContextManager.__init__() takes exactly 4 arguments",
        );
    };
    let (manager, function, call_args, call_kwds) = (*manager, *function, *call_args, *call_kwds);
    if !value::truthy(crate::core::builtins::callable(function)) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_GeneratorContextManager.__init__() argument 'func' must be callable, not '{}'",
                value::type_name(function)
            ),
        );
    }
    let Some(positional) = value::as_tuple(call_args) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_GeneratorContextManager.__init__() argument 'args' must be a tuple, not '{}'",
                value::type_name(call_args)
            ),
        );
    };
    let positional = positional.to_vec();
    let Some(mapping) = value::as_dict(call_kwds) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_GeneratorContextManager.__init__() argument 'kwds' must be a dict, not '{}'",
                value::type_name(call_kwds)
            ),
        );
    };
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(mapping.len());
    for (name, item) in mapping {
        let Some(name) = value::as_str(*name) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "_GeneratorContextManager.__init__() keyword names must be strings",
            );
        };
        keywords.push((name.to_string(), *item));
    }
    let mut rooted = Vec::with_capacity(4 + positional.len() + keywords.len());
    rooted.extend([manager, function, call_args, call_kwds]);
    rooted.extend_from_slice(&positional);
    rooted.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&rooted);
    let generator = contextmanager_invoke(function, &positional, &keywords);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let generator_roots = heap::root_values(&[generator]);
    value::instance_setattr(manager, "gen".to_string(), generator);
    // `_GeneratorContextManagerBase.__init__` keeps the operands for
    // `_recreate_cm`; `_GeneratorContextManager.__init__` also gives the
    // instance the decorated function's docstring (falling back to the
    // manager class's own doc).
    value::instance_setattr(manager, "func".to_string(), function);
    value::instance_setattr(manager, "args".to_string(), call_args);
    value::instance_setattr(manager, "kwds".to_string(), call_kwds);
    let mut doc = value::function_doc(function);
    if doc == NONE {
        doc = value::instance_class_value(manager)
            .and_then(|class| match value::class_lookup(class, "__doc__") {
                Some(value::ClassEntry::Attr(doc)) => Some(doc),
                _ => None,
            })
            .unwrap_or(NONE);
    }
    value::instance_setattr(manager, "__doc__".to_string(), doc);
    heap::release_roots(generator_roots);
    heap::release_roots(roots);
    NONE
}

/// Recreates a manager used as a decorator (`ContextDecorator.__call__`).
///
/// `_GeneratorContextManager` is one-shot: both `_recreate_cm` and the
/// decorator path build a fresh manager from the stored `func`/`args`/`kwds`,
/// which is what makes a decorated function reusable (and recursive).
fn contextmanager_recreate(manager: i64) -> Option<i64> {
    let function = value::instance_attr(manager, "func")?;
    let args = value::instance_attr(manager, "args").and_then(value::as_tuple)?;
    let kwds = value::instance_attr(manager, "kwds").and_then(value::as_dict)?;
    let args: Vec<i64> = args.to_vec();
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwds.len());
    for (name, value) in kwds {
        keywords.push((value::as_str(*name)?.to_string(), *value));
    }
    let mut roots_source = args.clone();
    roots_source.push(function);
    roots_source.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&roots_source);
    let created = contextmanager_wrap(function, &args, &keywords);
    heap::release_roots(roots);
    Some(created)
}

/// Runs a `_GeneratorContextManager` used as a decorator: enter the context,
/// call the decorated function, then exit (including exception suppression).
pub(crate) fn contextmanager_run(
    manager: i64,
    function: i64,
    argc: usize,
    argv: *const i64,
) -> i64 {
    // A manager used as a decorator is a one-shot template: every call enters
    // a fresh manager built from the stored operands, like CPython's
    // `ContextDecorator.__call__`/`_recreate_cm`.
    let manager = if value::instance_attr(manager, "func").is_some() {
        match contextmanager_recreate(manager) {
            Some(fresh) if !exc::pending() => fresh,
            _ => return NONE,
        }
    } else {
        manager
    };
    let _ = contextmanager_enter(manager);
    if exc::pending() {
        return NONE;
    }
    let result = crate::core::builtins::call(function, argc, argv);
    if exc::pending() {
        let error = exc::pending_value();
        exc::clear();
        let exit = contextmanager_exit(manager, NONE, error, NONE);
        if exc::pending() {
            return NONE;
        }
        if value::truthy(exit) {
            return NONE;
        }
        return exc::raise_value(error);
    }
    let _ = contextmanager_exit(manager, NONE, NONE, NONE);
    if exc::pending() {
        return NONE;
    }
    result
}

/// The cached `_GeneratorContextManager` class returned by the
/// `contextmanager` decorator.
fn context_manager_class() -> i64 {
    const KEY: &str = "contextlib._GeneratorContextManager.class";
    if let Some(cached) = crate::core::globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_contextmanager_enter", 1);
    let exit = value::native_function_new("contextlib", "_contextmanager_exit", 4);
    let call = value::native_function_new("contextlib", "_contextmanager_decorate", 2);
    let init = value::native_function_new("contextlib", "_contextmanager_init", 4);
    let methods = vec![
        ("__init__".to_string(), init),
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
        ("__call__".to_string(), call),
    ];
    let method_roots = heap::root_values(&[init, enter, exit, call]);
    let class = value::class_new("_GeneratorContextManager".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// The generator bound to a `_GeneratorContextManager`, or a `TypeError` when
/// the decorated function returned something else.
fn contextmanager_generator(manager: i64) -> Result<i64, i64> {
    let generator = value::instance_attr(manager, "gen").unwrap_or(NONE);
    if crate::fiber::kind(generator) == Some(crate::fiber::FiberKind::Generator) {
        Ok(generator)
    } else {
        Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not a generator",
                value::type_name(generator)
            ),
        ))
    }
}

/// `_GeneratorContextManager.__enter__`: resume the generator once.
///
/// A generator that stops before yielding reports CPython's
/// `RuntimeError("generator didn't yield")`; an exception raised by the body
/// propagates unchanged.
fn contextmanager_enter(manager: i64) -> i64 {
    // CPython's `__enter__` deletes `args`, `kwds` and `func` before it
    // advances the generator: they are only needed to recreate the manager,
    // which entering makes impossible, and the deletion releases the call
    // operands the caller handed to the decorator. Doing it before the
    // generator check also covers a manager whose `gen` was replaced or is
    // not a generator.
    value::instance_remove_attr(manager, "args");
    value::instance_remove_attr(manager, "kwds");
    value::instance_remove_attr(manager, "func");
    let generator = match contextmanager_generator(manager) {
        Ok(generator) => generator,
        Err(err) => return err,
    };
    if crate::fiber::is_done(generator) {
        if crate::fiber::has_error(generator) {
            return crate::fiber::raise_error(generator);
        }
        return exc::raise_with_message(RUNTIME_ERROR, "generator didn't yield");
    }
    match crate::fiber::resume_value(generator) {
        Some(true) => {
            if crate::fiber::has_error(generator) {
                crate::fiber::raise_error(generator)
            } else {
                exc::raise_with_message(RUNTIME_ERROR, "generator didn't yield")
            }
        }
        Some(false) => crate::fiber::yielded_value(generator),
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not a generator",
                value::type_name(generator)
            ),
        ),
    }
}

/// `_GeneratorContextManager.__exit__(exc_type, exc, tb)`.
///
/// Without an exception, resume the generator once: finishing normally returns
/// `False` (no suppression) and a second yield reports
/// `RuntimeError("generator didn't stop")`. With an exception, throw it into
/// the generator: a generator that stops after handling it returns `True`
/// (suppress), one that lets the same exception escape returns `False`, and
/// one that yields again reports `RuntimeError("generator didn't stop after
/// throw()")`. A different escaping exception propagates unchanged. The
/// error paths close the generator so its `finally` blocks run.
///
/// The `traceback` argument is not propagated separately: Hydro records the
/// raise location inside the exception payload, and `__traceback__` is
/// materialised from it, so throwing the same object into the generator and
/// re-raising it preserves the original frame. The generated `with` lowering
/// passes `None` here, matching that model.
fn contextmanager_exit(manager: i64, exc_type: i64, exception: i64, traceback: i64) -> i64 {
    // `__exit__(ExcType, None, None)` still has to throw an instance of the
    // type into the generator (CPython test_contextlib calls this directly).
    let exception = if exception == NONE && exc_type != NONE {
        exc_type
    } else {
        exception
    };
    let generator = match contextmanager_generator(manager) {
        Ok(generator) => generator,
        Err(err) => return err,
    };
    if exception == NONE {
        if crate::fiber::is_done(generator) {
            if crate::fiber::has_error(generator) {
                return crate::fiber::raise_error(generator);
            }
            return FALSE;
        }
        return match crate::fiber::resume_value(generator) {
            Some(true) => {
                if crate::fiber::has_error(generator) {
                    crate::fiber::raise_error(generator);
                    NONE
                } else {
                    FALSE
                }
            }
            Some(false) => {
                contextmanager_close(generator);
                exc::raise_with_message(RUNTIME_ERROR, "generator didn't stop")
            }
            None => exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object is not a generator",
                    value::type_name(generator)
                ),
            ),
        };
    }
    // Throwing into a finished generator re-raises the exception in CPython,
    // which makes `__exit__` report it as unsuppressed.
    if crate::fiber::is_done(generator) {
        return FALSE;
    }
    let _ = crate::fiber::throw_value(generator, exception);
    if exc::pending() {
        let pending = exc::pending_value();
        if same_exception(pending, exception) {
            // CPython's `except BaseException as exc: if exc is value:
            // exc.__traceback__ = traceback; return False` hides the
            // generator frame that `throw()` added.
            exc::set_exception_traceback(exception, traceback);
            if pending != exception {
                exc::set_exception_traceback(pending, traceback);
            }
            let _ = exc::clear();
            return FALSE;
        }
        if exc::pending_tag() == STOP_ITERATION as i64 {
            // The generator handled the exception and returned.
            let _ = exc::clear();
            return TRUE;
        }
        // PEP 479: a StopIteration thrown into a generator that lets it
        // escape is wrapped in `RuntimeError(...)` with `__cause__` pointing
        // at the thrown value. CPython reports the original StopIteration as
        // unsuppressed instead of leaking the wrapper.
        let thrown_stop = value::exception_data(exception)
            .is_some_and(|data| exc::tag_is_subclass(data.tag, STOP_ITERATION));
        if thrown_stop && exc::pending_tag() == RUNTIME_ERROR as i64 {
            let cause = value::exception_data(pending).and_then(|data| data.cause);
            let caused_by_thrown = cause.is_some_and(|cause| {
                cause == exception || same_exception_payload(cause, exception)
            });
            if caused_by_thrown {
                // CPython's `_GeneratorContextManager.__exit__` restores the
                // thrown StopIteration's original traceback (hiding the
                // generator frame) and reports it as unsuppressed.
                exc::set_exception_traceback(exception, traceback);
                if pending != exception {
                    exc::set_exception_traceback(pending, traceback);
                }
                let _ = exc::clear();
                return FALSE;
            }
        }
        // A different exception escapes the generator; keep it pending.
        return NONE;
    }
    not_stopping_after_throw(generator)
}

/// Reports `RuntimeError("generator didn't stop after throw()")` for a
/// generator that yielded again after the thrown exception, closing it first
/// so its cleanup runs.
fn not_stopping_after_throw(generator: i64) -> i64 {
    contextmanager_close(generator);
    exc::raise_with_message(RUNTIME_ERROR, "generator didn't stop after throw()")
}

/// Closes a generator, discarding the `close()` outcome so the caller's own
/// error is the one reported.
fn contextmanager_close(generator: i64) {
    if crate::fiber::is_done(generator) {
        return;
    }
    let _ = crate::fiber::close_value(generator);
    if exc::pending() {
        let _ = exc::clear();
    }
}

/// Whether the exception a generator let escape is the one thrown into it.
///
/// Re-raising copies the payload, so pointer identity alone is not enough;
/// the payload comparison recovers the CPython `exc is value` decision for an
/// exception that propagated unchanged. `StopIteration` never compares equal
/// by payload, because that tag is how a handler that stops is reported.
fn same_exception(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    let (Some(left), Some(right)) = (value::exception_data(a), value::exception_data(b)) else {
        return false;
    };
    left.tag != STOP_ITERATION
        && left.tag == right.tag
        && left.msg == right.msg
        && left.args == right.args
        && left.arg_values == right.arg_values
}

/// Payload equality including `StopIteration`.
///
/// `same_exception` excludes `StopIteration` because a generator that handles
/// it and returns reports a *new* `StopIteration`; the PEP 479 cause check
/// needs the opposite, comparing the wrapper's cause with the thrown value
/// even after the runtime copied the payload.
fn same_exception_payload(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    let (Some(left), Some(right)) = (value::exception_data(a), value::exception_data(b)) else {
        return false;
    };
    left.tag == right.tag
        && left.msg == right.msg
        && left.args == right.args
        && left.arg_values == right.arg_values
}

// -------------------------------------------------------------------------
// `aclosing`, `chdir`
// -------------------------------------------------------------------------

/// Cached `contextlib.aclosing` class.
fn aclosing_class() -> i64 {
    const KEY: &str = "contextlib.aclosing.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_aclosing_enter", 1);
    let exit = value::native_function_new("contextlib", "_aclosing_exit", 4);
    let methods = vec![
        ("__aenter__".to_string(), enter),
        ("__aexit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
    let class = value::class_new("aclosing".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.aclosing(thing)`.
fn aclosing_new(thing: i64) -> i64 {
    let class = aclosing_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, thing]);
    value::instance_setattr(instance, "thing".to_string(), thing);
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(roots);
    instance
}

/// Entry of the coroutine returned by `aclosing.__aenter__`.
extern "C" fn aclosing_enter_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is the `[thing]` buffer created by `coroutine_new`.
    unsafe { *argv }
}

/// `aclosing.__aenter__`: hand back the wrapped object.
///
/// CPython defines `__aenter__` as an `async def`, so the call returns a
/// coroutine rather than the wrapped object itself. Returning the object
/// directly would make the `async with` lowering await a value that may be an
/// async generator (the `aclosing(async_gen)` case).
fn aclosing_enter(closer: i64) -> i64 {
    let Some(thing) = value::instance_attr(closer, "thing") else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'aclosing' object has no attribute 'thing'",
        );
    };
    let roots = heap::root_values(&[thing]);
    let coroutine = coroutine_new(aclosing_enter_entry, vec![thing]);
    heap::release_roots(roots);
    coroutine
}

/// `aclosing.__aexit__`: `await thing.aclose()` on both the normal and the
/// exceptional path, then report `False` so the block exception keeps
/// propagating.
fn aclosing_exit(closer: i64) -> i64 {
    let Some(thing) = value::instance_attr(closer, "thing") else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'aclosing' object has no attribute 'thing'",
        );
    };
    let roots = heap::root_values(&[thing]);
    // `await thing.aclose()`: resolve and call the method through the shared
    // method-call path. Looking the callable up as an attribute first would
    // materialise a bound method, which an async generator's native `aclose`
    // does not expose; the method path dispatches by receiver kind instead.
    let result = crate::core::methods::call(
        thing,
        b"aclose".as_ptr(),
        6,
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let result_roots = heap::root_values(&[result]);
    let _ = crate::fiber::await_value(result);
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    FALSE
}

/// Cached `contextlib.chdir` class. The manager keeps its own stack of
/// previous working directories in `_old_cwd`, which makes it re-entrant.
fn chdir_class() -> i64 {
    const KEY: &str = "contextlib.chdir.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_chdir_enter", 1);
    let exit = value::native_function_new("contextlib", "_chdir_exit", 4);
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
    let class = value::class_new("chdir".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.chdir(path)`.
fn chdir_new(path: i64) -> i64 {
    let class = chdir_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, path]);
    value::instance_setattr(instance, "path".to_string(), path);
    let old_cwd = value::list_new(Vec::new());
    let list_roots = heap::root_values(&[old_cwd]);
    value::instance_setattr(instance, "_old_cwd".to_string(), old_cwd);
    value::instance_setattr(instance, "__doc__".to_string(), NONE);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    instance
}

/// `os.getcwd()`/`os.chdir()` through the shared module dispatcher.
fn call_os(function: &str, args: &[i64]) -> i64 {
    let target = module_get_by_name("os", function);
    let roots = heap::root_values(&[target]);
    let result = crate::core::builtins::call(target, args.len(), args.as_ptr());
    heap::release_roots(roots);
    result
}

/// `chdir.__enter__`: record the current directory and change to `path`.
fn chdir_enter(manager: i64) -> i64 {
    let roots = heap::root_values(&[manager]);
    let current = call_os("getcwd", &[]);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let current_roots = heap::root_values(&[current]);
    if let Some(old_cwd) = value::instance_attr(manager, "_old_cwd") {
        let _ = container::list_append(old_cwd, current);
    }
    heap::release_roots(current_roots);
    let path = value::instance_attr(manager, "path").unwrap_or(NONE);
    let call_roots = heap::root_values(&[path]);
    let _ = call_os("chdir", &[path]);
    heap::release_roots(call_roots);
    heap::release_roots(roots);
    NONE
}

/// `chdir.__exit__`: restore the saved working directory.
fn chdir_exit(manager: i64) -> i64 {
    let previous = value::instance_attr(manager, "_old_cwd")
        .and_then(|old_cwd| {
            let mut items = value::list_items_mut(old_cwd)?;
            items.pop()
        })
        .unwrap_or(NONE);
    if previous == NONE {
        return NONE;
    }
    let roots = heap::root_values(&[previous]);
    let _ = call_os("chdir", &[previous]);
    heap::release_roots(roots);
    NONE
}

// -------------------------------------------------------------------------
// `asynccontextmanager` and `_AsyncGeneratorContextManager`
// -------------------------------------------------------------------------

/// Creates a coroutine whose body is `entry` with `args` as its captured
/// argument buffer. The entry runs on the first `await`/`send`.
fn coroutine_new(entry: extern "C" fn(*const i64) -> i64, args: Vec<i64>) -> i64 {
    let roots = heap::root_values(&args);
    let created = value::fiber_coroutine_new(entry as usize, "coroutine".to_string(), args);
    heap::release_roots(roots);
    match created {
        Some(coroutine) => coroutine,
        None => exc::raise_with_message(RUNTIME_ERROR, "cannot allocate a coroutine stack"),
    }
}

/// Cached `_AsyncGeneratorContextManager` class returned by
/// `asynccontextmanager`.
fn async_context_manager_class() -> i64 {
    const KEY: &str = "contextlib._AsyncGeneratorContextManager.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_async_contextmanager_enter", 1);
    let exit = value::native_function_new("contextlib", "_async_contextmanager_exit", 4);
    let call = value::native_function_new("contextlib", "_async_contextmanager_decorate", 2);
    let methods = vec![
        (
            "__aenter__".to_string(),
            enter,
            hydro_ir::MethodKind::Normal,
        ),
        ("__aexit__".to_string(), exit, hydro_ir::MethodKind::Normal),
        ("__call__".to_string(), call, hydro_ir::MethodKind::Normal),
    ];
    let method_roots = heap::root_values(&[enter, exit, call]);
    let attrs = vec![("__doc__".to_string(), NONE)];
    let class = value::class_new_full(
        "_AsyncGeneratorContextManager".to_string(),
        NONE,
        methods,
        attrs,
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Calls the decorated async generator function and wraps the resulting
/// async generator. A non-generator result is wrapped anyway; `__aenter__`
/// reports the `TypeError` at the point CPython does.
fn async_contextmanager_wrap(
    function: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let mut rooted: Vec<i64> = Vec::with_capacity(args.len() + keywords.len() + 1);
    rooted.push(function);
    rooted.extend_from_slice(args);
    rooted.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&rooted);
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, value) in keywords {
        pairs.push(value::str_alloc(name.clone()));
        pairs.push(*value);
    }
    let pair_roots = heap::root_values(&pairs);
    let generator = crate::core::builtins::call_kw(
        function,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    heap::release_roots(pair_roots);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let generator_roots = heap::root_values(&[generator]);
    let class = async_context_manager_class();
    let manager = value::instance_new(class);
    value::instance_setattr(manager, "gen".to_string(), generator);
    value::instance_setattr(manager, "func".to_string(), function);
    let args_tuple = value::tuple_new(args.to_vec());
    let args_roots = heap::root_values(&[args_tuple]);
    value::instance_setattr(manager, "args".to_string(), args_tuple);
    heap::release_roots(args_roots);
    let keyword_pairs: Vec<(i64, i64)> = keywords
        .iter()
        .map(|(name, value)| (value::str_alloc(name.clone()), *value))
        .collect();
    let keyword_dict = value::dict_new(keyword_pairs);
    let keyword_roots = heap::root_values(&[keyword_dict]);
    value::instance_setattr(manager, "kwds".to_string(), keyword_dict);
    heap::release_roots(keyword_roots);
    let mut doc = value::function_doc(function);
    if doc == NONE {
        doc = match value::class_own_lookup(class, "__doc__") {
            Some(value::ClassEntry::Attr(doc)) => doc,
            _ => NONE,
        };
    }
    value::instance_setattr(manager, "__doc__".to_string(), doc);
    heap::release_roots(generator_roots);
    heap::release_roots(roots);
    manager
}

/// Recreates an async manager used as a decorator.
fn async_manager_recreate(manager: i64) -> Option<i64> {
    let function = value::instance_attr(manager, "func")?;
    let args = value::instance_attr(manager, "args").and_then(value::as_tuple)?;
    let kwds = value::instance_attr(manager, "kwds").and_then(value::as_dict)?;
    let args: Vec<i64> = args.to_vec();
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwds.len());
    for (name, value) in kwds {
        keywords.push((value::as_str(*name)?.to_string(), *value));
    }
    let mut roots_source = args.clone();
    roots_source.push(function);
    roots_source.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&roots_source);
    let created = async_contextmanager_wrap(function, &args, &keywords);
    heap::release_roots(roots);
    Some(created)
}

/// The async generator bound to a `_AsyncGeneratorContextManager`, or a
/// `TypeError` when the decorated function returned something else.
fn async_manager_generator(manager: i64) -> Result<i64, i64> {
    let generator = value::instance_attr(manager, "gen").unwrap_or(NONE);
    if crate::fiber::kind(generator) == Some(crate::fiber::FiberKind::AsyncGenerator) {
        Ok(generator)
    } else {
        Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not an async generator",
                value::type_name(generator)
            ),
        ))
    }
}

/// `_AsyncGeneratorContextManager.__aenter__`: advance the async generator
/// once. A generator that stops before yielding reports CPython's
/// `RuntimeError("generator didn't yield")`.
fn async_manager_enter(manager: i64) -> i64 {
    value::instance_remove_attr(manager, "args");
    value::instance_remove_attr(manager, "kwds");
    value::instance_remove_attr(manager, "func");
    let generator = match async_manager_generator(manager) {
        Ok(generator) => generator,
        Err(error) => return error,
    };
    let roots = heap::root_values(&[generator]);
    let item = crate::fiber::async_generator_next(generator);
    if exc::pending() {
        heap::release_roots(roots);
        if exc::pending_tag() == exc::STOP_ASYNC_ITERATION as i64 {
            let _ = exc::clear();
            return exc::raise_with_message(RUNTIME_ERROR, "generator didn't yield");
        }
        return NONE;
    }
    heap::release_roots(roots);
    item
}

/// Closes an async generator, discarding any error the close reports so the
/// caller's own error is the one propagated.
fn async_manager_close(generator: i64) {
    if crate::fiber::is_done(generator) {
        return;
    }
    let _ = crate::fiber::await_value(crate::fiber::aclose_value(generator));
    if exc::pending() {
        let _ = exc::clear();
    }
}

/// Whether `value` is a `StopIteration`/`StopAsyncIteration` instance.
fn is_stop_iteration(value: i64) -> bool {
    value::exception_data(value).is_some_and(|data| {
        exc::tag_is_subclass(data.tag, exc::STOP_ITERATION)
            || exc::tag_is_subclass(data.tag, exc::STOP_ASYNC_ITERATION)
    })
}

/// `_AsyncGeneratorContextManager.__aexit__(exc_type, exc, tb)`: CPython's
/// async throw protocol, including the StopAsyncIteration and PEP 479
/// RuntimeError cases.
///
/// An exception the generator lets escape is a propagation, not a source-level
/// `raise` (`__aexit__`'s bare `raise` is a RERAISE), so it is published
/// unchanged: an explicit `__context__ = None` set inside the generator
/// survives even though `__aexit__` itself runs inside the caller's `except`
/// arm.
fn async_manager_exit(manager: i64, exc_type: i64, exception: i64, traceback: i64) -> i64 {
    let _ = traceback;
    let exception = if exception == NONE && exc_type != NONE {
        // `__aexit__(ExcType, None, None)` instantiates the type before
        // throwing it, like CPython's `value = typ()`.
        let roots = heap::root_values(&[exc_type]);
        let instance = crate::core::builtins::call(exc_type, 0, std::ptr::null());
        heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
        instance
    } else {
        exception
    };
    let generator = match async_manager_generator(manager) {
        Ok(generator) => generator,
        Err(error) => return error,
    };
    let roots = heap::root_values(&[generator, exception]);
    if exception == NONE {
        let _ = crate::fiber::async_generator_next(generator);
        if exc::pending() {
            heap::release_roots(roots);
            if exc::pending_tag() == exc::STOP_ASYNC_ITERATION as i64 {
                let _ = exc::clear();
                return FALSE;
            }
            return NONE;
        }
        async_manager_close(generator);
        heap::release_roots(roots);
        return exc::raise_with_message(RUNTIME_ERROR, "generator didn't stop");
    }
    let _ = crate::fiber::await_value(crate::fiber::athrow_value(generator, exception));
    if !exc::pending() {
        async_manager_close(generator);
        heap::release_roots(roots);
        return exc::raise_with_message(RUNTIME_ERROR, "generator didn't stop after athrow()");
    }
    let tag = exc::pending_tag();
    let pending = exc::pending_value();
    let _ = exc::clear();
    let pending_roots = heap::root_values(&[pending]);
    let result = if tag == exc::STOP_ASYNC_ITERATION as i64 {
        // Suppress the new StopAsyncIteration unless it is the object that
        // was thrown into the generator.
        value::bool_value(!same_exception(pending, exception))
    } else if tag == RUNTIME_ERROR as i64 {
        if same_exception(pending, exception) {
            FALSE
        } else {
            let caused_by_thrown = value::exception_data(pending)
                .and_then(|data| data.cause)
                .is_some_and(|cause| cause == exception || same_exception_payload(cause, exception));
            if is_stop_iteration(exception) && caused_by_thrown {
                FALSE
            } else {
                // CPython's bare `raise` reaches here (RERAISE): the escaping
                // object propagates with exactly the context it was raised
                // with, never re-chained to the caller's active handler.
                exc::raise_value_unchained(pending)
            }
        }
    } else if same_exception(pending, exception) {
        FALSE
    } else {
        exc::raise_value_unchained(pending)
    };
    heap::release_roots(pending_roots);
    heap::release_roots(roots);
    result
}

/// `_AsyncGeneratorContextManager.__call__(func)`: the async decorator
/// wrapper. Calling the returned value creates a coroutine that recreates the
/// manager, awaits the decorated function inside it, and runs `__aexit__`.
fn async_contextdecorator_call(args: &[i64]) -> i64 {
    let (Some(&manager), Some(&function)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "contextlib._AsyncGeneratorContextManager.__call__() missing the decorated function",
        );
    };
    let roots = heap::root_values(&[manager, function]);
    let wrapper = value::native_function_new(
        "contextlib",
        "_async_contextmanager_wrapper",
        usize::MAX,
    );
    let wrapper_roots = heap::root_values(&[wrapper]);
    let result = value::partial_new(wrapper, vec![manager, function]);
    contextlib_copy_function_metadata(function, result);
    heap::release_roots(wrapper_roots);
    heap::release_roots(roots);
    result
}

/// Body of the coroutine returned by the async decorator wrapper.
extern "C" fn async_contextdecorator_entry(argv: *const i64) -> i64 {
    // SAFETY: the buffer is `[manager, function, argc, args..., kwargc,
    // (name, value)...]` created by `async_contextdecorator_invoke`.
    let (manager, function) = unsafe { (*argv, *argv.add(1)) };
    let argc = unsafe { value::as_integer(*argv.add(2)) }
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0);
    let positional = unsafe { std::slice::from_raw_parts(argv.add(3), argc) };
    let keyword_count = unsafe { value::as_integer(*argv.add(3 + argc)) }
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0);
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(keyword_count);
    for index in 0..keyword_count {
        // SAFETY: the buffer stores `2 * kwargc` values after the count.
        let name = unsafe { *argv.add(3 + argc + 1 + index * 2) };
        let value = unsafe { *argv.add(3 + argc + 2 + index * 2) };
        if let Some(name) = value::as_str(name) {
            keywords.push((name.to_string(), value));
        }
    }
    let roots = heap::root_values(&[manager, function]);
    let fresh = match async_manager_recreate(manager) {
        Some(fresh) => fresh,
        None => {
            heap::release_roots(roots);
            return NONE;
        }
    };
    let fresh_roots = heap::root_values(&[fresh]);
    let _ = async_manager_enter(fresh);
    if exc::pending() {
        heap::release_roots(fresh_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, value) in &keywords {
        pairs.push(value::str_alloc(name.clone()));
        pairs.push(*value);
    }
    let pair_roots = heap::root_values(&pairs);
    let called = crate::core::builtins::call_kw(
        function,
        positional.len(),
        positional.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    heap::release_roots(pair_roots);
    if exc::pending() {
        let error = exc::pending_value();
        let _ = exc::clear();
        let error_roots = heap::root_values(&[error]);
        let outcome = async_manager_exit(fresh, NONE, error, NONE);
        if !exc::pending() && value::truthy(outcome) {
            heap::release_roots(error_roots);
            heap::release_roots(fresh_roots);
            heap::release_roots(roots);
            return NONE;
        }
        if exc::pending() {
            heap::release_roots(error_roots);
            heap::release_roots(fresh_roots);
            heap::release_roots(roots);
            return NONE;
        }
        let raised = exc::raise_value(error);
        heap::release_roots(error_roots);
        heap::release_roots(fresh_roots);
        heap::release_roots(roots);
        return raised;
    }
    let called_roots = heap::root_values(&[called]);
    let awaited = crate::fiber::await_value(called);
    heap::release_roots(called_roots);
    if exc::pending() {
        let error = exc::pending_value();
        let _ = exc::clear();
        let error_roots = heap::root_values(&[error]);
        let outcome = async_manager_exit(fresh, NONE, error, NONE);
        if !exc::pending() && value::truthy(outcome) {
            heap::release_roots(error_roots);
            heap::release_roots(fresh_roots);
            heap::release_roots(roots);
            return NONE;
        }
        if exc::pending() {
            heap::release_roots(error_roots);
            heap::release_roots(fresh_roots);
            heap::release_roots(roots);
            return NONE;
        }
        let raised = exc::raise_value(error);
        heap::release_roots(error_roots);
        heap::release_roots(fresh_roots);
        heap::release_roots(roots);
        return raised;
    }
    let awaited_roots = heap::root_values(&[awaited]);
    let _ = async_manager_exit(fresh, NONE, NONE, NONE);
    heap::release_roots(awaited_roots);
    heap::release_roots(fresh_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    awaited
}

/// `_async_contextmanager_wrapper(manager, function, *args, **kwargs)`:
/// captures the call operands in a coroutine object.
fn async_contextdecorator_invoke(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let (Some(&manager), Some(&function)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "contextlib._async_contextmanager_wrapper() missing the decorated function",
        );
    };
    let positional = args.get(2..).unwrap_or(&[]);
    let scope = heap::root_values(&[]);
    let mut payload: Vec<i64> = Vec::with_capacity(positional.len() + keywords.len() * 2 + 4);
    payload.push(manager);
    payload.push(function);
    payload.push(value::encode_int(positional.len() as i64).unwrap_or(NONE));
    payload.extend_from_slice(positional);
    payload.push(value::encode_int(keywords.len() as i64).unwrap_or(NONE));
    for (name, keyword) in keywords {
        let name = value::str_alloc(name.clone());
        heap::push_scoped_root(name);
        payload.push(name);
        payload.push(*keyword);
    }
    let coroutine = coroutine_new(async_contextdecorator_entry, payload);
    heap::release_roots(scope);
    coroutine
}

// -------------------------------------------------------------------------
// `AsyncExitStack`
// -------------------------------------------------------------------------

/// Cached `AsyncExitStack` class. It is a class value because tests and
/// libraries subclass it; instances get their callback list lazily (the
/// generic class call cannot run a native `__init__`).
fn async_exitstack_class() -> i64 {
    const KEY: &str = "contextlib.AsyncExitStack.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let enter = value::native_function_new("contextlib", "_async_exitstack_enter", 1);
    let exit = value::native_function_new("contextlib", "_async_exitstack_exit", 4);
    let aclose = value::native_function_new("contextlib", "_async_exitstack_aclose", 1);
    let enter_context =
        value::native_function_new("contextlib", "_async_exitstack_enter_context", 2);
    let push_exit = value::native_function_new("contextlib", "_async_exitstack_push_exit", 2);
    let push_callback =
        value::native_function_new("contextlib", "_async_exitstack_push_callback", usize::MAX);
    let getattr = value::native_function_new("contextlib", "_async_exitstack_getattr", 2);
    // The sync `_BaseExitStack` surface. CPython's `AsyncExitStack` inherits
    // it from `_BaseExitStack`, so instances expose (and run) `push`,
    // `callback`, `enter_context` and `pop_all` alongside the async methods.
    let push = value::native_function_new("contextlib", "_exitstack_push", 2);
    let callback = value::native_function_new("contextlib", "_exitstack_callback", usize::MAX);
    let sync_enter_context =
        value::native_function_new("contextlib", "_exitstack_enter_context", 2);
    let pop_all = value::native_function_new("contextlib", "_exitstack_pop_all", 1);
    let create_exit_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_exit_wrapper", 2);
    let create_cb_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_cb_wrapper", usize::MAX);
    let create_async_exit_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_exit_wrapper", 2);
    let create_async_cb_wrapper =
        value::native_function_new("contextlib", "_exitstack_create_cb_wrapper", usize::MAX);
    let push_cm_exit =
        value::native_function_new("contextlib", "_exitstack_push_cm_exit", 3);
    let push_async_cm_exit =
        value::native_function_new("contextlib", "_exitstack_push_async_cm_exit", 3);
    let push_exit_callback =
        value::native_function_new("contextlib", "_exitstack_push_exit_callback", 3);
    let methods = vec![
        (
            "__aenter__".to_string(),
            enter,
            hydro_ir::MethodKind::Normal,
        ),
        ("__aexit__".to_string(), exit, hydro_ir::MethodKind::Normal),
        ("aclose".to_string(), aclose, hydro_ir::MethodKind::Normal),
        (
            "enter_async_context".to_string(),
            enter_context,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "push_async_exit".to_string(),
            push_exit,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "push_async_callback".to_string(),
            push_callback,
            hydro_ir::MethodKind::Normal,
        ),
        ("push".to_string(), push, hydro_ir::MethodKind::Normal),
        (
            "callback".to_string(),
            callback,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "enter_context".to_string(),
            sync_enter_context,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "pop_all".to_string(),
            pop_all,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "_create_exit_wrapper".to_string(),
            create_exit_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_create_cb_wrapper".to_string(),
            create_cb_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_create_async_exit_wrapper".to_string(),
            create_async_exit_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_create_async_cb_wrapper".to_string(),
            create_async_cb_wrapper,
            hydro_ir::MethodKind::Staticmethod,
        ),
        (
            "_push_cm_exit".to_string(),
            push_cm_exit,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "_push_async_cm_exit".to_string(),
            push_async_cm_exit,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "_push_exit_callback".to_string(),
            push_exit_callback,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__getattr__".to_string(),
            getattr,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let method_roots = heap::root_values(&[
        enter,
        exit,
        aclose,
        enter_context,
        push_exit,
        push_callback,
        getattr,
        push,
        callback,
        sync_enter_context,
        pop_all,
        create_exit_wrapper,
        create_cb_wrapper,
        create_async_exit_wrapper,
        create_async_cb_wrapper,
        push_cm_exit,
        push_async_cm_exit,
        push_exit_callback,
    ]);
    let attrs = vec![("__doc__".to_string(), NONE)];
    let class = value::class_new_full("AsyncExitStack".to_string(), NONE, methods, attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `contextlib.AsyncExitStack()`.
fn async_exitstack_new() -> i64 {
    let class = async_exitstack_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let callbacks = value::list_new(Vec::new());
    let callback_roots = heap::root_values(&[callbacks]);
    value::instance_setattr(instance, "_exit_callbacks".to_string(), callbacks);
    heap::release_roots(callback_roots);
    heap::release_roots(roots);
    instance
}

/// `__getattr__` of both exit stacks: materialises `_exit_callbacks` for an
/// instance created through the generic class call. Every other name keeps
/// CPython's `AttributeError`.
fn exitstack_getattr_impl(stack: i64, name: i64) -> i64 {
    let name = value::as_str(name).unwrap_or("");
    if name == "_exit_callbacks" {
        return exitstack_callbacks(stack).unwrap_or(NONE);
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "'{}' object has no attribute '{}'",
            value::type_name(stack),
            name
        ),
    )
}

/// Entry of the coroutine returned by `AsyncExitStack.__aenter__`.
extern "C" fn async_exitstack_enter_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is the `[stack]` buffer created by `coroutine_new`.
    unsafe { *argv }
}

/// Entry of the coroutine returned by `AsyncExitStack.__aexit__`/`aclose`.
extern "C" fn async_exitstack_exit_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is `[stack, exc_type, exc, tb]`.
    let (stack, exc_type, exception, traceback) = unsafe {
        (
            *argv,
            *argv.add(1),
            *argv.add(2),
            *argv.add(3),
        )
    };
    exitstack_exit(stack, exc_type, exception, traceback)
}

/// Entry of the coroutine returned by `AsyncExitStack.aclose`.
extern "C" fn async_exitstack_aclose_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is `[stack]`.
    let stack = unsafe { *argv };
    let _ = exitstack_exit(stack, NONE, NONE, NONE);
    NONE
}

/// Entry of the coroutine returned by `AsyncExitStack.enter_async_context`.
extern "C" fn async_exitstack_enter_context_entry(argv: *const i64) -> i64 {
    // SAFETY: `argv` is `[stack, manager]`.
    let (stack, manager) = unsafe { (*argv, *argv.add(1)) };
    let Some((enter, _)) = protocol_method(manager, "__aenter__") else {
        if exc::pending() {
            return NONE;
        }
        return missing_context_protocol(manager, true);
    };
    let Some((exit, exposed)) = protocol_method(manager, "__aexit__") else {
        if exc::pending() {
            return NONE;
        }
        return missing_context_protocol(manager, true);
    };
    let roots = heap::root_values(&[manager, enter, exit, exposed]);
    let entered = crate::core::builtins::call(enter, 0, std::ptr::null());
    let result = crate::fiber::await_value(entered);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let result_roots = heap::root_values(&[result]);
    exitstack_push_entry(stack, exit, exposed, &[], &[], true, true);
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    result
}

/// `AsyncExitStack.__aenter__`.
fn async_exitstack_enter(stack: i64) -> i64 {
    coroutine_new(async_exitstack_enter_entry, vec![stack])
}

/// `AsyncExitStack.__aexit__(exc_type, exc, tb)`.
fn async_exitstack_exit(stack: i64, exc_type: i64, exception: i64, traceback: i64) -> i64 {
    coroutine_new(
        async_exitstack_exit_entry,
        vec![stack, exc_type, exception, traceback],
    )
}

/// `AsyncExitStack.aclose()`.
fn async_exitstack_aclose(stack: i64) -> i64 {
    coroutine_new(async_exitstack_aclose_entry, vec![stack])
}

/// `AsyncExitStack.enter_async_context(cm)`.
fn async_exitstack_enter_context(stack: i64, manager: i64) -> i64 {
    coroutine_new(async_exitstack_enter_context_entry, vec![stack, manager])
}

/// `AsyncExitStack.push_async_exit(exit)`.
fn async_exitstack_push_exit(stack: i64, exit: i64) -> i64 {
    if let Some((target, exposed)) = protocol_method(exit, "__aexit__") {
        exitstack_push_entry(stack, target, exposed, &[], &[], true, true);
        return exit;
    }
    if exc::pending() {
        return NONE;
    }
    exitstack_push_entry(stack, exit, exit, &[], &[], true, true);
    exit
}

/// `AsyncExitStack.push_async_callback(callback, *args, **kwargs)`.
fn async_exitstack_push_callback(
    stack: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let Some((&function, positional)) = args.split_first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "AsyncExitStack.push_async_callback() missing required argument 'callback'",
        );
    };
    exitstack_async_callback_entry(stack, function, positional, keywords, true);
    function
}

/// Entry point consumed by the shared dispatchers through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(contextlib_call),
    call_kw: Some(contextlib_call_kw),
    constant: Some(|name| contextlib_class_value("contextlib", name)),
    getattr: Some(|name| contextlib_class_value("contextlib", name)),
    function_spec: Some(specs::function_spec),
    // Public names the central spec does not model: `from contextlib import *`
    // copies every non-private `vars()` entry, and `dir()` lists them.
    names: Some(contextlib_names),
    ..ModuleDef::EMPTY
};

/// Extra `vars(contextlib)` names served by this directory.
fn contextlib_names() -> &'static [&'static str] {
    &[
        "asynccontextmanager",
        "aclosing",
        "chdir",
        "AsyncExitStack",
        "_AsyncGeneratorContextManager",
    ]
}

#[cfg(test)]
mod tests;

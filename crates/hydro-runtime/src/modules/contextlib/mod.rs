//! `contextlib`: native context managers and the `contextmanager` decorator.
//!
//! The module values are real classes (`suppress`, `nullcontext`, `closing`,
//! `ContextDecorator`, `redirect_stdout`/`redirect_stderr`, `ExitStack` and the
//! abstract manager bases) so `isinstance`/subclassing and attribute reads keep
//! working, while module calls construct the same instances.

use super::ModuleDef;
use super::*;

pub(crate) fn contextlib_class_value(module: &str, name: &str) -> Option<i64> {
    if module != "contextlib" {
        return None;
    }
    match name {
        "AbstractContextManager" => Some(abstract_manager_class(false)),
        "AbstractAsyncContextManager" => Some(abstract_manager_class(true)),
        // Real class returned by `contextmanager(func)`.
        "_GeneratorContextManager" => Some(context_manager_class()),
        // The remaining context managers are classes in CPython: the module
        // values support `isinstance`, subclassing and attribute reads, while
        // module calls dispatch through `contextlib_call` and construct the
        // same instances.
        "suppress" => Some(suppress_class()),
        "nullcontext" => Some(nullcontext_class()),
        "closing" => Some(closing_class()),
        "ContextDecorator" => Some(contextdecorator_class()),
        "redirect_stdout" => Some(redirect_class(true)),
        "redirect_stderr" => Some(redirect_class(false)),
        _ => None,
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
    // `__slots__ = ()`, as in CPython's definition.
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[base, enter, exit, hook, slots]);
    let methods = vec![
        (enter_name.to_string(), enter, hydro_ir::MethodKind::Normal),
        (exit_name.to_string(), exit, hydro_ir::MethodKind::Normal),
        (
            "__subclasshook__".to_string(),
            hook,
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
fn suppress_exit(manager: i64, exc_type: i64) -> i64 {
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
    value::bool_value(suppressed)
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
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
    ];
    let method_roots = heap::root_values(&[enter, exit]);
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
    heap::release_roots(roots);
    instance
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
        "_suppress_exit" => suppress_exit(args[0], args[1]),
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
        // Returning false keeps the exception raised by the block.
        "_nullcontext_exit" => value::bool_value(false),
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
        "ExitStack" => exitstack_new(),
        "_exitstack_enter" => exitstack_enter(args[0]),
        "_exitstack_exit" => exitstack_exit(args[0], args[1], args[2], args[3]),
        "_exitstack_close" => exitstack_close(args[0]),
        "_exitstack_enter_context" => exitstack_enter_context(args[0], args[1]),
        "_exitstack_push" => exitstack_push(args[0], args[1]),
        "_exitstack_callback" => match args.split_first() {
            Some((&stack, rest)) => exitstack_callback(stack, rest, &[]),
            None => missing_attribute("contextlib", function),
        },
        "_exitstack_pop_all" => exitstack_pop_all(args[0]),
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
    let methods = vec![
        ("__enter__".to_string(), enter),
        ("__exit__".to_string(), exit),
        ("enter_context".to_string(), enter_context),
        ("push".to_string(), push),
        ("callback".to_string(), callback),
        ("pop_all".to_string(), pop_all),
        ("close".to_string(), close),
    ];
    let method_roots =
        heap::root_values(&[enter, exit, enter_context, push, callback, pop_all, close]);
    let class = value::class_new("ExitStack".to_string(), NONE, methods);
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
    value::instance_attr(stack, "_exit_callbacks")
}

/// Pops the most recently registered callback entry.
fn exitstack_pop_entry(stack: i64) -> Option<(i64, i64, i64, bool)> {
    let callbacks = exitstack_callbacks(stack)?;
    let entry = {
        let mut items = value::list_items_mut(callbacks)?;
        items.pop()?
    };
    match value::as_tuple(entry)? {
        [function, args, keywords, kind] => Some((*function, *args, *keywords, *kind == TRUE)),
        _ => None,
    }
}

/// Registers `function` with its bound positional and keyword arguments.
///
/// The entry tuple keeps the callable, a tuple of bound positional arguments,
/// a dict of bound keyword arguments and whether a truthy result suppresses
/// the block exception (`push`/`enter_context` yes, `callback` no, matching
/// CPython's wrapper). `close`/`__exit__` reproduce the call later.
fn exitstack_push_callback(
    stack: i64,
    function: i64,
    positional: &[i64],
    keywords: &[(String, i64)],
    suppresses: bool,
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
    let kind = if suppresses { TRUE } else { FALSE };
    let entry = value::tuple_new(vec![function, args, kwargs, kind]);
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

/// `ExitStack.enter_context(cm)`: enter `cm`, register its `__exit__` and
/// return the entry value. The exit method is resolved before `__enter__`
/// runs, so an object whose `__enter__` fails is not registered.
fn exitstack_enter_context(stack: i64, manager: i64) -> i64 {
    let exit = crate::core::methods::getattr(manager, b"__exit__".as_ptr(), 8);
    if exc::pending() {
        return missing_context_protocol(manager);
    }
    let roots = heap::root_values(&[manager, exit]);
    let enter = crate::core::methods::getattr(manager, b"__enter__".as_ptr(), 9);
    if exc::pending() {
        heap::release_roots(roots);
        return missing_context_protocol(manager);
    }
    let enter_roots = heap::root_values(&[enter]);
    let result = crate::core::builtins::call(enter, 0, std::ptr::null());
    heap::release_roots(enter_roots);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let result_roots = heap::root_values(&[result]);
    exitstack_push_callback(stack, exit, &[], &[], true);
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    result
}

/// Reports CPython's `TypeError` when `enter_context` receives an object
/// without the context-manager protocol. A non-`AttributeError` failure (for
/// example a property getter raising) propagates unchanged.
fn missing_context_protocol(manager: i64) -> i64 {
    if exc::pending_tag() != ATTRIBUTE_ERROR as i64 {
        return NONE;
    }
    let _ = exc::clear();
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object does not support the context manager protocol",
            value::type_name(manager)
        ),
    )
}

/// `ExitStack.push(cm_or_callable)`: register `cm.__exit__`, or the callable
/// itself when it has no `__exit__` attribute, and return the registered
/// object so `push` also works as a decorator.
fn exitstack_push(stack: i64, exit: i64) -> i64 {
    let bound = crate::core::methods::getattr(exit, b"__exit__".as_ptr(), 8);
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            let _ = exc::clear();
            exitstack_push_callback(stack, exit, &[], &[], true);
            return exit;
        }
        return NONE;
    }
    exitstack_push_callback(stack, bound, &[], &[], true);
    exit
}

/// `ExitStack.callback(function, *args, **kwargs)`: register a plain callable
/// and return it. The callback runs with exactly the bound arguments.
fn exitstack_callback(stack: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some((&function, positional)) = args.split_first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "ExitStack.callback() missing required argument 'callback'",
        );
    };
    exitstack_push_callback(stack, function, positional, keywords, false);
    function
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
    let roots = heap::root_values(&[stack, callbacks]);
    let fresh = value::list_new(Vec::new());
    let fresh_roots = heap::root_values(&[fresh]);
    value::instance_setattr(stack, "_exit_callbacks".to_string(), fresh);
    let new_stack = exitstack_new();
    let new_roots = heap::root_values(&[new_stack]);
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

/// `ExitStack.__exit__(exc_type, exc, tb)`: unwind the registered callbacks
/// LIFO, passing the in-flight exception to each exit. A truthy exit result
/// suppresses the block exception (subsequent callbacks then see `None`);
/// plain `callback` entries never suppress, like CPython's wrapper. A failing
/// exit replaces the exception being unwound, and unwinding continues so every
/// manager still gets its cleanup. Returns `True` only when the block
/// exception was received and suppressed.
fn exitstack_exit(stack: i64, exc_type: i64, exception: i64, traceback: i64) -> i64 {
    let received = exception != NONE;
    let mut details = if received {
        // CPython derives the first argument from the exception itself, so a
        // caller that passes only the value still gives the exits a type.
        let roots = heap::root_values(&[exception]);
        let exception_type = if exc_type != NONE {
            exc_type
        } else {
            value::exception_data(exception)
                .map(|data| exc::exception_class(data.tag))
                .unwrap_or(NONE)
        };
        heap::release_roots(roots);
        [exception_type, exception, traceback]
    } else {
        [NONE, NONE, NONE]
    };
    let mut suppressed = false;
    let mut pending_raise: Option<i64> = None;
    // The exception being unwound stays out of the pending slot while the
    // remaining callbacks run, so root it explicitly.
    let pending_roots = heap::root_values(&[]);
    while let Some((function, args, keywords, suppresses)) = exitstack_pop_entry(stack) {
        let roots =
            heap::root_values(&[function, args, keywords, details[0], details[1], details[2]]);
        // Exit callbacks receive the exception details; plain callbacks keep
        // exactly the arguments they were registered with.
        let prefix: &[i64] = if suppresses { &details } else { &[] };
        let result = exitstack_invoke(function, args, keywords, prefix);
        heap::release_roots(roots);
        if exc::pending() {
            let tag = exc::pending_tag();
            let error = exc::pending_value();
            let _ = exc::clear();
            heap::push_scoped_root(error);
            pending_raise = Some(error);
            details = [exc::exception_class(tag as u32), error, NONE];
            continue;
        }
        if suppresses && value::truthy(result) {
            suppressed = true;
            pending_raise = None;
            details = [NONE, NONE, NONE];
        }
    }
    let result = match pending_raise {
        Some(error) => exc::raise_value(error),
        None => value::bool_value(received && suppressed),
    };
    heap::release_roots(pending_roots);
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
    let _ = traceback;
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
    left.tag == right.tag && left.msg == right.msg && left.args == right.args
}

/// Entry point consumed by the shared dispatchers through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(contextlib_call),
    call_kw: Some(contextlib_call_kw),
    constant: Some(|name| contextlib_class_value("contextlib", name)),
    getattr: Some(|name| contextlib_class_value("contextlib", name)),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

//! `_contextvars` / `contextvars`: context variables, contexts and tokens.
//!
//! This is the native implementation of Python's `_contextvars` extension
//! module. `ContextVar`, `Context` and `Token` are real native classes; the
//! module-level `ContextVar(name, default=...)` constructor is declared as a
//! function because Hydro's native class path only binds parameters declared
//! on module functions (see `hydro_ir::stdlib::CONTEXTVARS`), and returns an
//! instance of that class.
//!
//! ## Storage and collector safety
//!
//! * A `Context` instance owns a lazily created `_data` dict mapping
//!   `ContextVar` object (identity keys) to values. The dict is an ordinary
//!   instance attribute, so the precise/conservative collector traces every
//!   stored value; an empty context has no dict until first use.
//! * The thread's current context is kept in a thread-local record and is
//!   registered as a *persistent* heap root, so values reachable only through
//!   the active context survive collection. The record carries the heap
//!   generation: after `hydro_runtime_init` the old root slot is gone and a
//!   fresh empty context is created instead of touching a stale slot.
//! * Class values are cached per thread and invalidated by the heap generation,
//!   the same scheme `_weakref` uses. Every class, sentinel and method value is
//!   registered as a thread root before the next allocation.
//!
//! ## Threads and re-entrancy
//!
//! Each OS thread has its own current context, matching CPython (a new thread
//! starts in an empty context unless its bootstrap calls `Context.run`). A
//! module-level mutex serialises read-modify-write on `_data`, and a small
//! process-wide table tracks contexts currently entered by `Context.run`;
//! neither lock is held while user code runs.
//!
//! `Context` implements the mapping protocol (`__iter__` yields the variable
//! keys, `__eq__`/`__ne__` compare bindings) and, exactly like CPython's pure
//! Python `contextvars.py`, is registered as a virtual
//! `collections.abc.Mapping` subclass. `keys()`, `values()` and `items()`
//! return snapshots as lists. Fibers share their thread's current context:
//! `Context.run` restores the caller's context when its callback returns, so a
//! context around a suspending coroutine is not automatically re-entered per
//! task step.
//!
//! `threading.Thread(context=...)` support lives in [`bind_thread_context`],
//! which captures `context.run` and the thread target in a partial callable so
//! the worker's body executes inside the requested context.

use std::cell::RefCell;
use std::sync::{LazyLock, Mutex, MutexGuard};

use hydro_ir::stdlib::FunctionSpec;
use hydro_ir::{MethodKind, ParamKind, Type};

use super::ModuleDef;

use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, LOOKUP_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::gc::roots;
use crate::heap;
use crate::iter;
use crate::ops;
use crate::value::{self, FALSE, NONE, TRUE};

/// Instance attributes of a `ContextVar`.
const VAR_NAME: &str = "name";
const VAR_DEFAULT: &str = "_default";
const VAR_HAS_DEFAULT: &str = "_has_default";

/// Instance attributes of a `Context`.
const CTX_DATA: &str = "_data";

/// Instance attributes of a `Token`.
const TOKEN_VAR: &str = "var";
const TOKEN_OLD_VALUE: &str = "old_value";
const TOKEN_HAS_OLD: &str = "_has_old";
const TOKEN_USED: &str = "_used";
/// The `Context` a token was created in (`reset` refuses a foreign context).
const TOKEN_CONTEXT: &str = "_context";

/// Serialises check-then-act sequences on contexts. It is never held while
/// user code runs (`Context.run` releases it before invoking the callback).
static CONTEXT_LOCK: Mutex<()> = Mutex::new(());

fn context_lock() -> MutexGuard<'static, ()> {
    CONTEXT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Contexts currently executing a `Context.run` callback. `Context` is not
/// subclassable and instances carry no Python-level `__dict__` bookkeeping
/// for this state, so a small process-wide table tracks re-entry without
/// touching the instance attribute table. The lock is held only around the
/// check/push and remove operations, never while user code runs.
static ENTERED_CONTEXTS: Mutex<Vec<i64>> = Mutex::new(Vec::new());

fn entered_context_lock() -> MutexGuard<'static, Vec<i64>> {
    ENTERED_CONTEXTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Per-thread cache of native class values, invalidated by the heap
/// generation (a runtime reset frees every heap object).
///
/// Once the heap becomes shared (`_thread.start_new_thread`), every thread
/// must see the same `ContextVar`/`Context`/`Token` classes: `cached_class`
/// switches to [`SHARED_CLASS_CACHE`], and [`on_heap_shared`] publishes the
/// main thread's classes so identity survives the switch.
#[derive(Clone, Copy)]
struct ClassCache {
    generation: u64,
    var_class: i64,
    context_class: i64,
    token_class: i64,
    missing: i64,
}

const EMPTY_CLASS_CACHE: ClassCache = ClassCache {
    generation: u64::MAX,
    var_class: NO_CLASS,
    context_class: NO_CLASS,
    token_class: NO_CLASS,
    missing: NO_CLASS,
};

const NO_CLASS: i64 = NONE;

/// Supplemental native-function specs for the class bodies.
///
/// A class method stored as a native function is invoked through
/// `modules::call_native`, which validates the call against a
/// [`FunctionSpec`]. Some of the entries (notably `__eq__`, `__ne__`,
/// `__enter__`/`__exit__` and `__init_subclass__`) have no module-level
/// spelling in the central spec, so this module owns them, exactly like the
/// `DEF.function_spec` hook documents. They are consulted before the central
/// table, which also lets `ContextVar.get` accept its optional default.
static EXTRA_FUNCTIONS: [FunctionSpec; 11] = [
    extra_spec("_contextvars_var_init", 1, 3, Type::None),
    extra_spec("_contextvars_var_get", 1, 2, Type::Any),
    extra_spec("_contextvars_var_setattr", 3, 3, Type::None),
    extra_spec("_contextvars_ctx_iter", 1, 1, Type::Any),
    extra_spec("_contextvars_ctx_eq", 2, 2, Type::Any),
    extra_spec("_contextvars_ctx_ne", 2, 2, Type::Any),
    extra_spec("_contextvars_token_enter", 1, 1, Type::Any),
    extra_spec("_contextvars_token_exit", 4, 4, Type::None),
    extra_spec("_contextvars_no_subclass_var", 1, 1, Type::None),
    extra_spec("_contextvars_no_subclass_context", 1, 1, Type::None),
    extra_spec("_contextvars_no_subclass_token", 1, 1, Type::None),
];

const fn extra_spec(name: &'static str, min: usize, max: usize, ret: Type) -> FunctionSpec {
    FunctionSpec {
        name,
        min_args: min,
        max_args: max,
        ret,
        params: &[],
        dynamic_keywords: false,
    }
}

fn function_spec(name: &str) -> Option<&'static FunctionSpec> {
    EXTRA_FUNCTIONS.iter().find(|spec| spec.name == name)
}

thread_local! {
    static CLASS_CACHE: RefCell<ClassCache> = const { RefCell::new(EMPTY_CLASS_CACHE) };
}

/// Process-wide cache of the context classes after the heap becomes shared.
static SHARED_CLASS_CACHE: LazyLock<Mutex<ClassCache>> =
    LazyLock::new(|| Mutex::new(EMPTY_CLASS_CACHE));

fn lock_shared_class_cache() -> MutexGuard<'static, ClassCache> {
    SHARED_CLASS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Roots a class (or its `MISSING` instance) for the lifetime of the run.
fn root_class_value(value: i64) {
    if heap::is_shared() {
        heap::add_global_root(value);
    } else {
        heap::add_thread_root(value);
    }
}

/// Publishes the main thread's cached context classes when the heap switches
/// to shared mode (called from `heap::enable_shared`).
pub(crate) fn on_heap_shared() {
    let generation = heap::generation();
    let cached = CLASS_CACHE.with(|cell| *cell.borrow());
    let valid = cached.generation == generation
        && cached.var_class != NO_CLASS
        && cached.context_class != NO_CLASS
        && cached.token_class != NO_CLASS
        && cached.missing != NO_CLASS
        && heap::is_registered_class_named(cached.var_class, "ContextVar")
        && heap::is_registered_class_named(cached.context_class, "Context")
        && heap::is_registered_class_named(cached.token_class, "Token");
    if valid {
        let mut shared = lock_shared_class_cache();
        if shared.generation != generation {
            for value in [
                cached.var_class,
                cached.context_class,
                cached.token_class,
                cached.missing,
            ] {
                heap::add_global_root(value);
            }
            *shared = cached;
        }
    }
    CLASS_CACHE.with(|cell| *cell.borrow_mut() = EMPTY_CLASS_CACHE);
}

/// The active context of this thread.
#[derive(Clone, Copy)]
struct CurrentContext {
    /// Heap generation that owns `slot` and `context`.
    generation: u64,
    /// Persistent-root slot keeping `context` alive; `usize::MAX` outside the
    /// runtime (there is no collector then).
    slot: usize,
    context: i64,
}

thread_local! {
    static CURRENT: RefCell<Option<CurrentContext>> = const { RefCell::new(None) };
}

fn method(name: &str, function: &'static str, arity: usize) -> (String, i64, MethodKind) {
    (
        name.to_string(),
        value::native_function_new("_contextvars", function, arity),
        MethodKind::Normal,
    )
}

/// Builds a native method value and roots it before the next allocation.
fn rooted_method(name: &str, function: &'static str, arity: usize) -> (String, i64, MethodKind) {
    let entry = method(name, function, arity);
    heap::add_thread_root(entry.1);
    entry
}

/// `__init_subclass__` guard for a class CPython does not allow subclassing.
/// The hook receives the new class and refuses the class statement.
fn subclass_guard(function: &'static str) -> (String, i64, MethodKind) {
    let (name, function_value, _) = rooted_method("__init_subclass__", function, 1);
    (name, function_value, MethodKind::Classmethod)
}

/// A `self` parameter descriptor for native methods.
fn self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn vararg_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::VarArg,
        default: None,
    }
}

fn kwargs_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "kwargs".to_string(),
        kind: ParamKind::KwArg,
        default: Some(NONE),
    }
}

/// Builds a native method with a declared signature and a full-argv
/// trampoline.
///
/// Signature methods bind through the shared argument binder (attribute
/// dispatch, `==`, `with`, `__setattr__`), which validates arguments and
/// invokes the trampoline with `[self, args...]`. They therefore need no
/// entry in the central module spec and can take an optional or variadic
/// argument list.
fn signature_method(
    name: &str,
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    let function_value = value::native_function_new("_contextvars", function, usize::MAX);
    value::function_set_signature(function_value, signature);
    value::function_set_full_entry(function_value, entry as *const () as usize);
    heap::add_thread_root(function_value);
    (name.to_string(), function_value, MethodKind::Normal)
}

extern "C" fn var_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, *args]`; slot 1 is the vararg list.
    let (receiver, rest) = unsafe { (*argv, *argv.add(1)) };
    let mut args = Vec::with_capacity(2);
    args.push(receiver);
    if let Some(items) = value::as_list(rest) {
        args.extend_from_slice(items);
    }
    var_get(&args)
}

extern "C" fn var_setattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, name, value]`.
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    var_setattr(args)
}

extern "C" fn ctx_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    ctx_iter(args)
}

extern "C" fn ctx_eq_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, other]`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    ctx_compare(args, false)
}

extern "C" fn ctx_ne_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, other]`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    ctx_compare(args, true)
}

const RUN_CONTEXT0_FN_KEY: &str = "contextvars._contextvars.fn._hydro_run_context0";
const RUN_CONTEXT1_FN_KEY: &str = "contextvars._contextvars.fn._hydro_run_context1";
const RUN_CONTEXT_ARGS_FN_KEY: &str = "contextvars._contextvars.fn._hydro_run_context_args";

/// Materialises a private fast context-call helper as a native function with
/// a declared signature and a full-argv trampoline. The function value is
/// cached in the runtime registry (cleared with the globals store on a heap
/// reset) and rooted before publication.
fn cached_run_context_helper(
    key: &'static str,
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let function = value::native_function_new("_contextvars", name, signature.len());
    heap::add_thread_root(function);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    globals::registry_set(key, function);
    function
}

fn dynamic_context_run(context: i64, callable: i64, args: &[i64]) -> i64 {
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.push(callable);
    call_args.extend_from_slice(args);
    let roots = heap::root_values(&call_args);
    let result = crate::core::methods::call(
        context,
        b"run".as_ptr(),
        3,
        call_args.len(),
        call_args.as_ptr(),
    );
    heap::release_roots(roots);
    result
}

fn collect_call_arguments(args_value: i64) -> Option<Vec<i64>> {
    let container_buf = [args_value];
    let _container = roots::scope_push(container_buf.as_ptr(), 1);
    let iterator = iter::iter_new(args_value);
    if exc::pending() {
        return None;
    }
    let iterator_buf = [iterator];
    let _iterator = roots::scope_push(iterator_buf.as_ptr(), 1);
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return None;
        }
        if status == 0 {
            break;
        }
        items.push(item);
        heap::push_scoped_root(item);
    }
    Some(items)
}

extern "C" fn run_context0_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has exactly two positional slots.
    let (context, callable) = unsafe { (*argv, *argv.add(1)) };
    if !is_context_instance(context) {
        return dynamic_context_run(context, callable, &[]);
    }
    run_in_context(context, callable, &[])
}

extern "C" fn run_context1_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has exactly three positional slots.
    let (context, callable, arg) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    if !is_context_instance(context) {
        let args = [arg];
        return dynamic_context_run(context, callable, &args);
    }
    let args = [arg];
    run_in_context(context, callable, &args)
}

extern "C" fn run_context_args_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has exactly three positional slots.
    let (context, callable, args_value) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    if let Some(items) = value::as_list(args_value).or_else(|| value::as_tuple(args_value)) {
        // Keep the container (and therefore the Vec backing `items`) alive for
        // the duration of the call.
        let container = [args_value];
        let container_scope = roots::scope_push(container.as_ptr(), 1);
        let result = if is_context_instance(context) {
            run_in_context(context, callable, items)
        } else {
            dynamic_context_run(context, callable, items)
        };
        roots::scope_pop(container_scope);
        return result;
    }
    // `*args` accepts any iterable in `Handle._run`; the fast list/tuple
    // shape above covers normal scheduling, and unusual sequences fall back
    // to materialising their items.
    let mark = heap::root_values(&[context, callable]);
    let Some(items) = collect_call_arguments(args_value) else {
        heap::release_roots(mark);
        return NONE;
    };
    let result = if is_context_instance(context) {
        run_in_context(context, callable, &items)
    } else {
        dynamic_context_run(context, callable, &items)
    };
    heap::release_roots(mark);
    result
}

fn run_context0_helper() -> i64 {
    cached_run_context_helper(
        RUN_CONTEXT0_FN_KEY,
        "_hydro_run_context0",
        run_context0_entry,
        vec![positional_parameter("context"), positional_parameter("callable")],
    )
}

fn run_context1_helper() -> i64 {
    cached_run_context_helper(
        RUN_CONTEXT1_FN_KEY,
        "_hydro_run_context1",
        run_context1_entry,
        vec![
            positional_parameter("context"),
            positional_parameter("callable"),
            positional_parameter("arg"),
        ],
    )
}

fn run_context_args_helper() -> i64 {
    cached_run_context_helper(
        RUN_CONTEXT_ARGS_FN_KEY,
        "_hydro_run_context_args",
        run_context_args_entry,
        vec![
            positional_parameter("context"),
            positional_parameter("callable"),
            positional_parameter("args"),
        ],
    )
}

extern "C" fn token_enter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    unsafe { *argv }
}

extern "C" fn token_exit_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, type, value, traceback]`.
    let args = unsafe { std::slice::from_raw_parts(argv, 4) };
    token_exit(args)
}

fn build_classes(generation: u64) -> ClassCache {
    let var_class = value::class_new_full(
        "ContextVar".to_string(),
        NONE,
        vec![
            signature_method(
                "__init__",
                "_contextvars_var_init",
                var_init_entry,
                vec![
                    self_parameter(),
                    vararg_parameter("args"),
                    kwargs_parameter(),
                ],
            ),
            signature_method(
                "get",
                "_contextvars_var_get",
                var_get_entry,
                vec![self_parameter(), vararg_parameter("args")],
            ),
            rooted_method("set", "_contextvars_var_set", 2),
            rooted_method("reset", "_contextvars_var_reset", 2),
            rooted_method("__repr__", "_contextvars_var_repr", 1),
            // `name` is a read-only member in CPython; every Python-level
            // attribute assignment on a ContextVar is refused.
            signature_method(
                "__setattr__",
                "_contextvars_var_setattr",
                var_setattr_entry,
                vec![
                    self_parameter(),
                    positional_parameter("name"),
                    positional_parameter("value"),
                ],
            ),
            // `ContextVar` is not subclassable in CPython.
            subclass_guard("_contextvars_no_subclass_var"),
        ],
        Vec::new(),
    );
    root_class_value(var_class);

    let context_class = value::class_new_full(
        "Context".to_string(),
        NONE,
        vec![
            signature_method(
                "__init__",
                "_contextvars_ctx_init",
                ctx_init_entry,
                vec![
                    self_parameter(),
                    vararg_parameter("args"),
                    kwargs_parameter(),
                ],
            ),
            signature_method(
                "run",
                "_contextvars_ctx_run",
                ctx_run_entry,
                vec![
                    self_parameter(),
                    vararg_parameter("args"),
                    kwargs_parameter(),
                ],
            ),
            rooted_method("copy", "_contextvars_ctx_copy", 1),
            rooted_method("get", "_contextvars_ctx_get", 3),
            rooted_method("__getitem__", "_contextvars_ctx_getitem", 2),
            rooted_method("__setitem__", "_contextvars_ctx_setitem", 3),
            rooted_method("__delitem__", "_contextvars_ctx_delitem", 2),
            rooted_method("__contains__", "_contextvars_ctx_contains", 2),
            rooted_method("__len__", "_contextvars_ctx_len", 1),
            signature_method(
                "__iter__",
                "_contextvars_ctx_iter",
                ctx_iter_entry,
                vec![self_parameter()],
            ),
            signature_method(
                "__eq__",
                "_contextvars_ctx_eq",
                ctx_eq_entry,
                vec![self_parameter(), positional_parameter("other")],
            ),
            signature_method(
                "__ne__",
                "_contextvars_ctx_ne",
                ctx_ne_entry,
                vec![self_parameter(), positional_parameter("other")],
            ),
            rooted_method("keys", "_contextvars_ctx_keys", 1),
            rooted_method("values", "_contextvars_ctx_values", 1),
            rooted_method("items", "_contextvars_ctx_items", 1),
            rooted_method("__repr__", "_contextvars_ctx_repr", 1),
            // `Context` is not subclassable in CPython.
            subclass_guard("_contextvars_no_subclass_context"),
        ],
        Vec::new(),
    );
    root_class_value(context_class);
    // CPython's pure-Python `contextvars.py` ends with
    // `_collections_abc.Mapping.register(Context)`. Register the same
    // virtual-subclass edge so `isinstance(ctx, Mapping)` and
    // `issubclass(Context, Mapping)` hold.
    let mapping = crate::modules::collections_abc::constant("Mapping");
    if !exc::pending() && mapping != NONE {
        let roots = heap::root_values(&[mapping, context_class]);
        let _ = crate::modules::abc::register_from_method(&[mapping, context_class]);
        heap::release_roots(roots);
    }

    let missing_class = value::class_new_full(
        "MISSING".to_string(),
        NONE,
        vec![rooted_method("__repr__", "_contextvars_missing_repr", 1)],
        Vec::new(),
    );
    root_class_value(missing_class);
    let missing = value::instance_new(missing_class);
    root_class_value(missing);

    let token_class = value::class_new_full(
        "Token".to_string(),
        NONE,
        vec![
            rooted_method("__init__", "_contextvars_token_init", usize::MAX),
            rooted_method("__repr__", "_contextvars_token_repr", 1),
            // `with c.set(value): ...` restores the previous binding at exit.
            signature_method(
                "__enter__",
                "_contextvars_token_enter",
                token_enter_entry,
                vec![self_parameter()],
            ),
            signature_method(
                "__exit__",
                "_contextvars_token_exit",
                token_exit_entry,
                vec![
                    self_parameter(),
                    positional_parameter("type"),
                    positional_parameter("value"),
                    positional_parameter("traceback"),
                ],
            ),
            // `Token` is not subclassable in CPython.
            subclass_guard("_contextvars_no_subclass_token"),
        ],
        vec![("MISSING".to_string(), missing)],
    );
    root_class_value(token_class);

    ClassCache {
        generation,
        var_class,
        context_class,
        token_class,
        missing,
    }
}

/// Returns a cached class value, rebuilding the cache when the heap changed.
///
/// In shared-heap mode the classes are process-wide, so every thread must use
/// the same objects: build them under the shared cache lock and root them
/// globally. Before threads share the heap the original per-thread cache
/// remains (it isolates unrelated unit-test heaps).
fn cached_class(select: fn(&ClassCache) -> i64) -> i64 {
    let generation = heap::generation();
    if heap::is_shared() {
        let mut shared = lock_shared_class_cache();
        if shared.generation != generation || shared.var_class == NO_CLASS {
            *shared = build_classes(generation);
        }
        return select(&shared);
    }
    let cached = CLASS_CACHE.with(|cell| {
        let cache = cell.borrow();
        if cache.generation == generation {
            select(&cache)
        } else {
            NO_CLASS
        }
    });
    if cached != NO_CLASS {
        return cached;
    }
    let classes = build_classes(generation);
    let selected = select(&classes);
    CLASS_CACHE.with(|cell| *cell.borrow_mut() = classes);
    selected
}

fn var_class() -> i64 {
    cached_class(|cache| cache.var_class)
}

fn context_class() -> i64 {
    cached_class(|cache| cache.context_class)
}

fn token_class() -> i64 {
    cached_class(|cache| cache.token_class)
}

fn missing_sentinel() -> i64 {
    cached_class(|cache| cache.missing)
}

fn is_instance_of(value: i64, class_name: &str) -> bool {
    value::instance_class_name(value) == Some(class_name)
}

/// Materialises a module constant.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "Context" => context_class(),
        "Token" => token_class(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'contextvars' has no attribute '{name}'"),
        ),
    }
}

/// Dispatches a native `_contextvars`/`contextvars` call (public constructors,
/// `copy_context` and the native method bodies installed on the classes).
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "ContextVar" => new_var(args),
        "copy_context" => copy_context(),
        "_contextvars_var_get" => var_get(args),
        "_contextvars_var_init" => var_init(args),
        "_contextvars_var_set" => var_set(args),
        "_contextvars_var_reset" => var_reset(args),
        "_contextvars_var_repr" => var_repr(args),
        "_contextvars_var_setattr" => var_setattr(args),
        "_contextvars_token_init" => {
            exc::raise_with_message(RUNTIME_ERROR, "Tokens can only be created by ContextVars")
        }
        "_contextvars_token_repr" => token_repr(args),
        "_contextvars_token_enter" => args.first().copied().unwrap_or(NONE),
        "_contextvars_token_exit" => token_exit(args),
        "_contextvars_ctx_init" => ctx_init(args),
        "_contextvars_ctx_run" => ctx_run(args),
        "_contextvars_ctx_copy" => ctx_copy(args),
        "_contextvars_ctx_get" => ctx_get(args),
        "_contextvars_ctx_getitem" => ctx_getitem(args),
        "_contextvars_ctx_setitem" => ctx_setitem(args),
        "_contextvars_ctx_delitem" => ctx_delitem(args),
        "_contextvars_ctx_contains" => ctx_contains(args),
        "_contextvars_ctx_len" => ctx_len(args),
        "_contextvars_ctx_iter" => ctx_iter(args),
        "_contextvars_ctx_eq" => ctx_compare(args, false),
        "_contextvars_ctx_ne" => ctx_compare(args, true),
        "_contextvars_ctx_keys" => ctx_keys(args),
        "_contextvars_ctx_values" => ctx_values(args),
        "_contextvars_ctx_items" => ctx_items(args),
        "_contextvars_ctx_repr" => ctx_repr(args),
        "_contextvars_missing_repr" => value::str_alloc("MISSING".to_string()),
        "_contextvars_no_subclass_var" => exc::raise_with_message(
            TYPE_ERROR,
            "type 'contextvars.ContextVar' is not an acceptable base type",
        ),
        "_contextvars_no_subclass_context" => exc::raise_with_message(
            TYPE_ERROR,
            "type 'contextvars.Context' is not an acceptable base type",
        ),
        "_contextvars_no_subclass_token" => exc::raise_with_message(
            TYPE_ERROR,
            "type 'contextvars.Token' is not an acceptable base type",
        ),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'contextvars' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(|name| Some(constant(name))),
    // `contextvars.ContextVar` names the class at runtime (CPython's module
    // attribute is the type object). Direct `ContextVar(...)` calls lower
    // through the module spec and still reach `call("ContextVar")`, so this
    // hook only affects value use such as `class X(ContextVar)`.
    getattr: Some(|name| match name {
        "ContextVar" => Some(var_class()),
        "_hydro_run_context0" => Some(run_context0_helper()),
        "_hydro_run_context1" => Some(run_context1_helper()),
        "_hydro_run_context_args" => Some(run_context_args_helper()),
        _ => None,
    }),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// Allocates an empty `Context`; its `_data` dict is created lazily on the
/// first mutation or lookup that needs it.
fn fresh_context() -> i64 {
    value::instance_new(context_class())
}

/// The thread's current context, creating an empty one on first use.
fn current_state() -> CurrentContext {
    let generation = heap::generation();
    let cached = CURRENT.with(|cell| *cell.borrow());
    if let Some(state) = cached {
        if state.generation == generation {
            return state;
        }
    }
    let context = fresh_context();
    let slot = heap::add_persistent_root(context);
    let state = CurrentContext {
        generation,
        slot,
        context,
    };
    CURRENT.with(|cell| *cell.borrow_mut() = Some(state));
    state
}

fn current_context() -> i64 {
    current_state().context
}

/// Makes `context` current for this thread and returns the previous state.
fn enter_current(context: i64) -> CurrentContext {
    let previous = current_state();
    CURRENT.with(|cell| {
        *cell.borrow_mut() = Some(CurrentContext {
            generation: previous.generation,
            slot: previous.slot,
            context,
        })
    });
    previous
}

/// Restores the state [`enter_current`] replaced.
///
/// The persistent-root slot keeps the thread's idle context alive; a context
/// entered for the duration of a `Context.run` callback is rooted by that
/// callback's scoped root instead. This keeps the TLS swap lock-free.
fn leave_current(previous: CurrentContext) {
    if previous.generation != heap::generation() {
        // A runtime reset invalidated the slot; a later read creates a fresh
        // empty context for this thread.
        CURRENT.with(|cell| *cell.borrow_mut() = None);
        return;
    }
    CURRENT.with(|cell| *cell.borrow_mut() = Some(previous));
}

/// Returns the `Context` data dict, creating it for a bare class instance.
fn context_data(context: i64) -> Option<i64> {
    if !is_instance_of(context, "Context") {
        return None;
    }
    if let Some(data) = value::instance_attr(context, CTX_DATA) {
        if value::as_dict(data).is_some() {
            return Some(data);
        }
    }
    let data = value::dict_new(Vec::new());
    value::instance_setattr(context, CTX_DATA.to_string(), data);
    Some(data)
}

fn data_lookup(data: i64, var: i64) -> Option<i64> {
    value::as_dict(data)?
        .iter()
        .find(|(key, _)| container::equals(*key, var))
        .map(|(_, value)| *value)
}

fn data_store(data: i64, var: i64, value: i64) {
    container::dict_set(data, var, value);
}

fn data_remove(data: i64, var: i64) {
    if data_lookup(data, var).is_some() {
        container::delete_subscript(data, var);
    }
}

fn context_error() -> i64 {
    exc::raise_with_message(TYPE_ERROR, "argument must be a Context object")
}

fn var_error() -> i64 {
    exc::raise_with_message(TYPE_ERROR, "argument must be a ContextVar object")
}

/// Rejects a non-`ContextVar` subscript/`get` key, like CPython's
/// `context_check_key_type`. Returns `Some(raised)` when the key is invalid.
fn check_key(key: i64) -> Option<i64> {
    if is_instance_of(key, "ContextVar") {
        return None;
    }
    Some(exc::raise_with_message(
        TYPE_ERROR,
        &format!("a ContextVar key was expected, got {}", value::repr(key)),
    ))
}

/// Validates `ContextVar(name, default=...)` and returns the name plus the
/// optional default. Used by both the module-level constructor and the
/// `ContextVar.__init__` native body so `contextvars.ContextVar` can also be
/// constructed through the class value.
fn parse_var_args(args: &[i64]) -> Result<(i64, Option<i64>), i64> {
    if args.len() > 2 {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "ContextVar() takes at most 2 arguments ({} given)",
                args.len()
            ),
        ));
    }
    let Some(&name) = args.first() else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "ContextVar() takes exactly 1 positional argument (0 given)",
        ));
    };
    if value::as_str(name).is_none() {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "context variable name must be a str",
        ));
    }
    // CPython's type creation sets `__hash__ = None` on a class that defines
    // `__eq__` without its own `__hash__`, making such a `str` subclass
    // unhashable. The runtime's class path does not model that yet, so check
    // the namespace here before hashing the name (CPython hashes it while
    // validating the ContextVar).
    if let Some(class) = value::instance_class_value(name) {
        if value::class_own_lookup(class, "__eq__").is_some()
            && value::class_own_lookup(class, "__hash__").is_none()
        {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "unhashable type: '{}'",
                    value::class_display_name(class).unwrap_or("str")
                ),
            ));
        }
    }
    // CPython hashes the name while validating it, so an unhashable `str`
    // subclass (`__eq__` without `__hash__`) is rejected here with the
    // standard "unhashable type" error.
    let _ = crate::builtins::hash(name);
    if exc::pending() {
        return Err(NONE);
    }
    Ok((name, args.get(1).copied()))
}

fn apply_var(var: i64, name: i64, default: Option<i64>) {
    value::instance_setattr(var, VAR_NAME.to_string(), name);
    match default {
        Some(value) => {
            value::instance_setattr(var, VAR_DEFAULT.to_string(), value);
            value::instance_setattr(var, VAR_HAS_DEFAULT.to_string(), TRUE);
        }
        None => {
            value::instance_setattr(var, VAR_DEFAULT.to_string(), NONE);
            value::instance_setattr(var, VAR_HAS_DEFAULT.to_string(), FALSE);
        }
    }
}

/// `ContextVar(name, default=...)`: allocates the native variable object.
///
/// A one-argument call has no default and `get()` raises `LookupError` when the
/// variable is unset. The frontend pads keyword calls with `None`, so an
/// explicit `default=None` is distinguished from an omitted one by the
/// argument count.
fn new_var(args: &[i64]) -> i64 {
    let (name, default) = match parse_var_args(args) {
        Ok(fields) => fields,
        Err(raised) => return raised,
    };
    let var = value::instance_new(var_class());
    apply_var(var, name, default);
    var
}

fn var_init(args: &[i64]) -> i64 {
    let Some(&var) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "ContextVar.__init__() missing self");
    };
    let (name, default) = match parse_var_args(&args[1..]) {
        Ok(fields) => fields,
        Err(raised) => return raised,
    };
    apply_var(var, name, default);
    NONE
}

extern "C" fn var_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, args, kwargs]` for the variadic
    // signature.
    let (var, rest, keywords) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    let positional: Vec<i64> = value::as_list(rest)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    if positional.len() > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "ContextVar() takes at most 2 arguments ({} given)",
                positional.len()
            ),
        );
    }
    let mut slots: [Option<i64>; 2] = [None, None];
    for (index, &item) in positional.iter().enumerate() {
        slots[index] = Some(item);
    }
    if let Some(pairs) = value::as_dict(keywords) {
        for &(key, item) in pairs {
            let Some(name) = value::as_str(key) else {
                return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
            };
            let index = match name {
                "name" => 0,
                "default" => 1,
                other => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("ContextVar() got an unexpected keyword argument '{other}'"),
                    )
                }
            };
            if slots[index].is_some() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("ContextVar() got multiple values for argument '{name}'"),
                );
            }
            slots[index] = Some(item);
        }
    }
    let Some(name) = slots[0] else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "ContextVar() missing required argument 'name'",
        );
    };
    let mut call_args = vec![name];
    if let Some(default) = slots[1] {
        call_args.push(default);
    }
    let (name, default) = match parse_var_args(&call_args) {
        Ok(fields) => fields,
        Err(raised) => return raised,
    };
    apply_var(var, name, default);
    NONE
}

/// `ContextVar.get([default])`: the value in the current context or the
/// default. An explicit argument wins over the variable's own default when the
/// variable is unset, exactly like CPython.
fn var_get(args: &[i64]) -> i64 {
    let var = args.first().copied().unwrap_or(NONE);
    if !is_instance_of(var, "ContextVar") {
        return var_error();
    }
    if args.len() > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "get expected at most 1 argument, got {}",
                args.len() - 1
            ),
        );
    }
    let context = current_context();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    if let Some(found) = data_lookup(data, var) {
        return found;
    }
    if let Some(default) = args.get(1) {
        return *default;
    }
    if value::instance_attr(var, VAR_HAS_DEFAULT) == Some(TRUE) {
        return value::instance_attr(var, VAR_DEFAULT).unwrap_or(NONE);
    }
    // CPython raises `LookupError` with the variable itself as the value, so
    // `str(e)` is the variable's repr.
    exc::raise_with_message(LOOKUP_ERROR, &value::repr(var))
}

/// `ContextVar.set(value)`: stores the value in the current context and
/// returns a token that restores the previous binding.
fn var_set(args: &[i64]) -> i64 {
    let (var, new_value) = match (args.first().copied(), args.get(1).copied()) {
        (Some(var), Some(value)) => (var, value),
        _ => return exc::raise_with_message(TYPE_ERROR, "set() requires a value"),
    };
    if !is_instance_of(var, "ContextVar") {
        return var_error();
    }
    let context = current_context();
    let result = {
        let _guard = context_lock();
        let Some(data) = context_data(context) else {
            return context_error();
        };
        let previous = data_lookup(data, var);
        data_store(data, var, new_value);
        if exc::pending() {
            return NONE;
        }
        previous
    };
    let has_old = result.is_some();
    let token = value::instance_new(token_class());
    value::instance_setattr(token, TOKEN_VAR.to_string(), var);
    value::instance_setattr(
        token,
        TOKEN_OLD_VALUE.to_string(),
        result.unwrap_or_else(missing_sentinel),
    );
    value::instance_setattr(token, TOKEN_HAS_OLD.to_string(), value::bool_value(has_old));
    value::instance_setattr(token, TOKEN_USED.to_string(), FALSE);
    value::instance_setattr(token, TOKEN_CONTEXT.to_string(), context);
    token
}

/// `ContextVar.reset(token)`: restores the binding captured by `set`.
fn var_reset(args: &[i64]) -> i64 {
    let (var, token) = match (args.first().copied(), args.get(1).copied()) {
        (Some(var), Some(token)) => (var, token),
        _ => return exc::raise_with_message(TYPE_ERROR, "reset() requires a token"),
    };
    if !is_instance_of(var, "ContextVar") {
        return var_error();
    }
    if !is_instance_of(token, "Token") {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("expected an instance of Token, got {}", value::repr(token)),
        );
    }
    let context = current_context();
    if value::instance_attr(token, TOKEN_USED) == Some(TRUE) {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            &format!("{} has already been used once", token_repr_text(token)),
        );
    }
    if value::instance_attr(token, TOKEN_VAR) != Some(var) {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "{} was created by a different ContextVar",
                token_repr_text(token)
            ),
        );
    }
    if let Some(created_in) = value::instance_attr(token, TOKEN_CONTEXT) {
        if created_in != context {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "{} was created in a different Context",
                    token_repr_text(token)
                ),
            );
        }
    }
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    value::instance_setattr(token, TOKEN_USED.to_string(), TRUE);
    if value::instance_attr(token, TOKEN_HAS_OLD) == Some(TRUE) {
        let old = value::instance_attr(token, TOKEN_OLD_VALUE).unwrap_or(NONE);
        data_store(data, var, old);
    } else {
        data_remove(data, var);
    }
    NONE
}

fn var_repr_text(var: i64) -> String {
    let name = value::instance_attr(var, VAR_NAME).unwrap_or(NONE);
    let default = if value::instance_attr(var, VAR_HAS_DEFAULT) == Some(TRUE) {
        format!(
            " default={}",
            value::repr(value::instance_attr(var, VAR_DEFAULT).unwrap_or(NONE))
        )
    } else {
        String::new()
    };
    format!(
        "<ContextVar name={}{} at 0x{:x}>",
        value::repr(name),
        default,
        var as usize
    )
}

fn var_repr(args: &[i64]) -> i64 {
    let var = args.first().copied().unwrap_or(NONE);
    value::str_alloc(var_repr_text(var))
}

/// The token's repr embeds the variable's full repr (including a default),
/// matching CPython's `token_repr`.
fn token_repr_text(token: i64) -> String {
    let var = value::instance_attr(token, TOKEN_VAR).unwrap_or(NONE);
    let used = if value::instance_attr(token, TOKEN_USED) == Some(TRUE) {
        "used "
    } else {
        ""
    };
    format!(
        "<Token {}var={} at 0x{:x}>",
        used,
        var_repr_text(var),
        token as usize
    )
}

fn token_repr(args: &[i64]) -> i64 {
    let token = args.first().copied().unwrap_or(NONE);
    value::str_alloc(token_repr_text(token))
}

/// `Token.__exit__(type, value, traceback)`: restores the binding captured by
/// the `ContextVar.set()` that created the token.
///
/// Exceptions raised by the `with` body are never suppressed, so the return
/// value is always `False`.
fn token_exit(args: &[i64]) -> i64 {
    let token = args.first().copied().unwrap_or(NONE);
    if !is_instance_of(token, "Token") {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("expected an instance of Token, got {}", value::repr(token)),
        );
    }
    let var = value::instance_attr(token, TOKEN_VAR).unwrap_or(NONE);
    var_reset(&[var, token]);
    if exc::pending() {
        return NONE;
    }
    FALSE
}

/// `ContextVar.__setattr__`: the `name` member is read-only, and a native
/// `ContextVar` carries no other writable Python attribute.
fn var_setattr(args: &[i64]) -> i64 {
    let name = args.get(1).copied().unwrap_or(NONE);
    let name = value::as_str(name).unwrap_or("?");
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("attribute '{name}' of 'ContextVar' objects is not writable"),
    )
}

/// `Context()` accepts no arguments (the data dict is created lazily).
fn ctx_init(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return exc::raise_with_message(TYPE_ERROR, "Context() does not accept any arguments");
    }
    NONE
}

extern "C" fn ctx_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, args, kwargs]`.
    let (args, keywords) = unsafe { (*argv.add(1), *argv.add(2)) };
    let no_args = value::as_list(args).is_none_or(|items| items.is_empty());
    let no_keywords = value::as_dict(keywords).is_none_or(|pairs| pairs.is_empty());
    if !no_args || !no_keywords {
        return exc::raise_with_message(TYPE_ERROR, "Context() does not accept any arguments");
    }
    NONE
}

/// `Context.run(callable, /, *args, **kwargs)`: run `callable` with this
/// context active, forwarding the positional and keyword arguments.
fn ctx_run(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    if !is_instance_of(context, "Context") {
        return context_error();
    }
    let Some(callable) = args.get(1).copied() else {
        return missing_run_callable();
    };
    run_entered_context(context, callable, &args[2..], &[])
}

fn missing_run_callable() -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        "Context.run() missing 1 required positional argument: 'callable'",
    )
}

extern "C" fn ctx_run_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, args, kwargs]` because `run` declares
    // a variadic positional parameter (the callable is parsed out here so the
    // no-argument error keeps CPython's wording instead of the binder's).
    let (context, rest, keywords) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    let no_keywords = keywords == NONE
        || value::as_dict(keywords).is_some_and(|pairs| pairs.is_empty());
    if no_keywords {
        if let Some(items) = value::as_list(rest) {
            let Some((&callable, forwarded)) = items.split_first() else {
                return missing_run_callable();
            };
            let held = [context, rest, keywords];
            let scope = roots::scope_push(held.as_ptr(), held.len());
            let result = ctx_run_slots(context, callable, forwarded, &[]);
            roots::scope_pop(scope);
            return result;
        }
        if let Some(items) = value::as_tuple(rest) {
            let Some((&callable, forwarded)) = items.split_first() else {
                return missing_run_callable();
            };
            let held = [context, rest, keywords];
            let scope = roots::scope_push(held.as_ptr(), held.len());
            let result = ctx_run_slots(context, callable, forwarded, &[]);
            roots::scope_pop(scope);
            return result;
        }
    }
    let positional: Vec<i64> = value::as_list(rest)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let Some((&callable, forwarded)) = positional.split_first() else {
        return missing_run_callable();
    };
    let pairs: Vec<(String, i64)> = value::as_dict(keywords)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(name, item)| {
                    value::as_str(*name).map(|name| (name.to_string(), *item))
                })
                .collect()
        })
        .unwrap_or_default();
    // The argument lists live in Rust-owned buffers while the callback runs;
    // root every value so a collection inside it cannot free them.
    let mut owned = Vec::with_capacity(positional.len() + pairs.len() + 2);
    owned.push(rest);
    owned.push(keywords);
    owned.extend_from_slice(forwarded);
    owned.extend(pairs.iter().map(|(_, item)| *item));
    let scope = roots::scope_push(owned.as_ptr(), owned.len());
    let result = ctx_run_slots(context, callable, forwarded, &pairs);
    roots::scope_pop(scope);
    result
}

/// Validates `context` and runs `callable` with it active and `args`
/// forwarded. Native callers (asyncio task/handle dispatch) use this directly
/// with the same semantics as `Context.run`.
fn is_context_instance(context: i64) -> bool {
    value::as_instance(context).is_some_and(|state| state.class == context_class())
}

pub(crate) fn run_in_context(context: i64, callable: i64, args: &[i64]) -> i64 {
    if !is_context_instance(context) {
        return context_error();
    }
    run_entered_context(context, callable, args, &[])
}

/// Event-loop Handle dispatch: exact native `Context` uses the fast
/// enter/leave path; duck-typed context objects retain `context.run(...)`
/// semantics.
pub(crate) fn run_with_context(context: i64, callable: i64, args: &[i64]) -> i64 {
    if !is_context_instance(context) {
        return dynamic_context_run(context, callable, args);
    }
    run_entered_context(context, callable, args, &[])
}

/// Whether `value` is an exact native `Context` instance (fast-path guard for
/// callers that can invoke a Rust closure directly inside the entered context).
pub(crate) fn is_context(value: i64) -> bool {
    is_context_instance(value)
}

/// Runs a native closure inside `context`, with the same enter/leave and GC
/// rooting contract as [`Context.run`], without materialising a Python call.
pub(crate) fn run_in_context_direct<F: FnOnce() -> i64>(context: i64, call: F) -> i64 {
    if !is_context_instance(context) {
        return context_error();
    }
    let fixed = [context];
    let fixed_scope = roots::scope_push(fixed.as_ptr(), fixed.len());
    if let Err(raised) = enter_context(context) {
        roots::scope_pop(fixed_scope);
        return raised;
    }
    let previous = enter_current(context);
    let result = call();
    leave_current(previous);
    leave_context(context);
    roots::scope_pop(fixed_scope);
    result
}

/// Marks `context` entered, raising CPython's re-entry `RuntimeError` when it
/// is already running. The lock is released before any allocation.
fn enter_context(context: i64) -> Result<(), i64> {
    let mut entered = entered_context_lock();
    if entered.contains(&context) {
        drop(entered);
        return Err(exc::raise_with_message(
            RUNTIME_ERROR,
            "cannot enter context: Context is already entered",
        ));
    }
    entered.push(context);
    Ok(())
}

/// Clears the entered mark for `context` without holding the lock across
/// user code or allocating.
fn leave_context(context: i64) {
    let mut entered = entered_context_lock();
    if let Some(index) = entered.iter().rposition(|&item| item == context) {
        entered.swap_remove(index);
    }
}

/// Shared enter/call/restore body for an already validated `Context`.
fn run_entered_context(
    context: i64,
    callable: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    // The fixed pair and the forwarded arguments live in pointer ranges the
    // collector registers directly; no scoped-root vector entry is needed.
    let fixed = [context, callable];
    let fixed_scope = roots::scope_push(fixed.as_ptr(), fixed.len());
    let args_scope = if args.is_empty() {
        None
    } else {
        Some(roots::scope_push(args.as_ptr(), args.len()))
    };
    if let Err(raised) = enter_context(context) {
        if let Some(scope) = args_scope {
            roots::scope_pop(scope);
        }
        roots::scope_pop(fixed_scope);
        return raised;
    }
    let previous = enter_current(context);
    let result = if keywords.is_empty() {
        crate::builtins::call(callable, args.len(), args.as_ptr())
    } else {
        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
        for (name, item) in keywords {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*item);
        }
        let pair_roots = heap::root_values(&pairs);
        let result = crate::builtins::call_kw(
            callable,
            args.len(),
            args.as_ptr(),
            keywords.len(),
            pairs.as_ptr(),
        );
        heap::release_roots(pair_roots);
        result
    };
    if let Some(scope) = args_scope {
        roots::scope_pop(scope);
    }
    leave_current(previous);
    leave_context(context);
    roots::scope_pop(fixed_scope);
    result
}

/// Shared body of `Context.run`: validates the context, enters it, forwards
/// the arguments to `callable` and restores the previous context afterwards.
fn ctx_run_slots(context: i64, callable: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if keywords.is_empty() {
        return run_in_context(context, callable, args);
    }
    if !is_instance_of(context, "Context") {
        return context_error();
    }
    run_entered_context(context, callable, args, keywords)
}

/// Snapshots a context's bindings; a context without a materialised `_data`
/// dict is empty and stays untouched.
fn snapshot_pairs(context: i64) -> Option<Vec<(i64, i64)>> {
    if !is_instance_of(context, "Context") {
        return None;
    }
    match value::instance_attr(context, CTX_DATA) {
        Some(data) => Some(
            value::as_dict(data)
                .map(|pairs| pairs.to_vec())
                .unwrap_or_default(),
        ),
        None => Some(Vec::new()),
    }
}

/// Binds `context.run(target)` for `threading.Thread(context=...)`.
///
/// CPython's `Thread` stores the requested `contextvars.Context` and runs the
/// whole thread body inside `self._context.run(self.run)`. Hydro's native
/// `Thread` takes its target at construction, so this returns
/// `functools.partial(context.run, target)`: the thread's positional arguments
/// are appended after the bound target and `Context.run` therefore forwards
/// them exactly as CPython does. Resolving `run` through `getattr` keeps a
/// user-provided Context override working.
///
/// A non-`Context` value raises `TypeError` and returns `None`.
pub(crate) fn bind_thread_context(context: i64, target: i64) -> i64 {
    if !is_instance_of(context, "Context") {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Thread() argument 'context' must be a Context or None, not {}",
                value::type_name(context)
            ),
        );
    }
    let roots = heap::root_values(&[context, target]);
    let run = crate::core::methods::getattr(context, b"run".as_ptr(), 3);
    let result = if exc::pending() {
        NONE
    } else {
        // The bound `run` value is only reachable from this Rust frame until
        // the partial takes ownership of it.
        let run_roots = heap::root_values(&[run]);
        let bound = value::partial_new(run, vec![target]);
        heap::release_roots(run_roots);
        bound
    };
    heap::release_roots(roots);
    result
}

/// `copy_context()`: a new context holding the current bindings.
fn copy_context() -> i64 {
    copy_context_internal()
}

/// Native-reachable form of `copy_context()`: copies the calling thread's
/// current bindings into a fresh `Context`.
pub(crate) fn copy_context_internal() -> i64 {
    let context = current_context();
    let pairs = {
        let _guard = context_lock();
        match snapshot_pairs(context) {
            Some(pairs) => pairs,
            None => return context_error(),
        }
    };
    context_from_pairs(pairs)
}

fn context_from_pairs(pairs: Vec<(i64, i64)>) -> i64 {
    if pairs.is_empty() {
        return value::instance_new(context_class());
    }
    let data = value::dict_new(pairs);
    let roots = heap::root_values(&[data]);
    let context = value::instance_new(context_class());
    value::instance_setattr(context, CTX_DATA.to_string(), data);
    heap::release_roots(roots);
    context
}

fn ctx_copy(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let pairs = {
        let _guard = context_lock();
        match snapshot_pairs(context) {
            Some(pairs) => pairs,
            None => return context_error(),
        }
    };
    context_from_pairs(pairs)
}

fn ctx_get(args: &[i64]) -> i64 {
    let (context, var) = match (args.first().copied(), args.get(1).copied()) {
        (Some(context), Some(var)) => (context, var),
        _ => return exc::raise_with_message(TYPE_ERROR, "get() requires a ContextVar"),
    };
    if let Some(raised) = check_key(var) {
        return raised;
    }
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    if let Some(found) = data_lookup(data, var) {
        return found;
    }
    // `Context.get(key, default=None)` returns `None` when the key is absent
    // and no explicit default was supplied.
    if let Some(default) = args.get(2) {
        return *default;
    }
    NONE
}

fn ctx_getitem(args: &[i64]) -> i64 {
    let (context, var) = match (args.first().copied(), args.get(1).copied()) {
        (Some(context), Some(var)) => (context, var),
        _ => return exc::raise_with_message(TYPE_ERROR, "__getitem__ requires a ContextVar"),
    };
    if let Some(raised) = check_key(var) {
        return raised;
    }
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    match data_lookup(data, var) {
        Some(found) => found,
        None => exc::raise_with_message(
            exc::KEY_ERROR,
            &value::repr(value::instance_attr(var, VAR_NAME).unwrap_or(NONE)),
        ),
    }
}

fn ctx_setitem(args: &[i64]) -> i64 {
    let (context, var, new_value) = match (
        args.first().copied(),
        args.get(1).copied(),
        args.get(2).copied(),
    ) {
        (Some(context), Some(var), Some(value)) => (context, var, value),
        _ => {
            return exc::raise_with_message(
                TYPE_ERROR,
                "__setitem__ requires a ContextVar and a value",
            )
        }
    };
    if let Some(raised) = check_key(var) {
        return raised;
    }
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    data_store(data, var, new_value);
    NONE
}

fn ctx_delitem(args: &[i64]) -> i64 {
    let (context, var) = match (args.first().copied(), args.get(1).copied()) {
        (Some(context), Some(var)) => (context, var),
        _ => return exc::raise_with_message(TYPE_ERROR, "__delitem__ requires a ContextVar"),
    };
    if let Some(raised) = check_key(var) {
        return raised;
    }
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    if data_lookup(data, var).is_none() {
        return exc::raise_with_message(
            exc::KEY_ERROR,
            &value::repr(value::instance_attr(var, VAR_NAME).unwrap_or(NONE)),
        );
    }
    data_remove(data, var);
    NONE
}

fn ctx_contains(args: &[i64]) -> i64 {
    let (context, var) = match (args.first().copied(), args.get(1).copied()) {
        (Some(context), Some(var)) => (context, var),
        _ => return value::bool_value(false),
    };
    if let Some(raised) = check_key(var) {
        return raised;
    }
    let _guard = context_lock();
    let found = context_data(context)
        .and_then(|data| data_lookup(data, var))
        .is_some();
    value::bool_value(found)
}

fn ctx_len(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let _guard = context_lock();
    let Some(data) = context_data(context) else {
        return context_error();
    };
    ops::int_result(value::as_dict(data).map_or(0, |pairs| pairs.len()) as i64)
}

/// `iter(context)`: the context's `ContextVar` keys, in insertion order.
fn ctx_iter(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let pairs = {
        let _guard = context_lock();
        match snapshot_pairs(context) {
            Some(pairs) => pairs,
            None => return context_error(),
        }
    };
    let keys: Vec<i64> = pairs.into_iter().map(|(key, _)| key).collect();
    let list = value::list_new(keys);
    let roots = heap::root_values(&[list]);
    let iterator = iter::iter_new(list);
    heap::release_roots(roots);
    iterator
}

/// `context == other` / `context != other`: two contexts are equal when they
/// hold the same variable bindings. CPython returns `NotImplemented` when the
/// other operand is not a `Context`.
///
/// The comparison snapshots both data dicts under the context lock and drops
/// it before comparing values, so a user `__eq__` that re-enters a context
/// (and therefore the lock) cannot deadlock.
fn ctx_compare(args: &[i64], negated: bool) -> i64 {
    let (this, other) = match (args.first().copied(), args.get(1).copied()) {
        (Some(this), Some(other)) => (this, other),
        _ => return value::NOT_IMPLEMENTED,
    };
    if !is_instance_of(other, "Context") {
        return value::NOT_IMPLEMENTED;
    }
    let (left, right) = {
        let _guard = context_lock();
        match (snapshot_pairs(this), snapshot_pairs(other)) {
            (Some(left), Some(right)) => (left, right),
            _ => return value::NOT_IMPLEMENTED,
        }
    };
    let mut equal = left.len() == right.len();
    if equal {
        for (key, value) in left {
            match right.iter().find(|(candidate, _)| *candidate == key) {
                Some((_, other_value)) => {
                    if !container::equals(value, *other_value) {
                        equal = false;
                        break;
                    }
                }
                None => {
                    equal = false;
                    break;
                }
            }
        }
    }
    value::bool_value(if negated { !equal } else { equal })
}

fn ctx_keys(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let _guard = context_lock();
    let Some(pairs) = snapshot_pairs(context) else {
        return context_error();
    };
    value::list_new(pairs.into_iter().map(|(key, _)| key).collect())
}

fn ctx_values(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let _guard = context_lock();
    let Some(pairs) = snapshot_pairs(context) else {
        return context_error();
    };
    value::list_new(pairs.into_iter().map(|(_, value)| value).collect())
}

fn ctx_items(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    let _guard = context_lock();
    let Some(pairs) = snapshot_pairs(context) else {
        return context_error();
    };
    value::list_new(
        pairs
            .into_iter()
            .map(|(key, value)| value::tuple_new(vec![key, value]))
            .collect(),
    )
}

fn ctx_repr(args: &[i64]) -> i64 {
    let context = args.first().copied().unwrap_or(NONE);
    value::str_alloc(format!("<Context at 0x{:x}>", context as usize))
}

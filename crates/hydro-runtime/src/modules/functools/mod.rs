//! Pure-Python `functools` internals used by `inspect`, plus the real
//! `partialmethod` descriptor and `Placeholder` singleton.
//!
//! `update_wrapper`/`wraps` are implemented over the runtime's function
//! values: `update_wrapper(wrapper, wrapped)` copies the metadata slots
//! `wrapped` actually exposes (skipping absent ones, exactly like CPython),
//! updates the requested mapping attributes, and records
//! `wrapper.__wrapped__`. `wraps(wrapped)` returns the decorator that applies
//! it. Function values therefore carry the writable attribute surface CPython
//! gives them: `__name__`, `__qualname__`, `__doc__`, an assigned
//! `__module__`/`__annotations__` and a live `__dict__`.
//!
//! `inspect._has_code_flag` unwraps wrapper descriptors before reading
//! `__code__.co_flags`:
//!
//! ```python
//! f = functools._unwrap_partialmethod(f)
//! ...
//! f = functools._unwrap_partial(f)
//! ```
//!
//! This module implements those helpers over the runtime's real callable
//! values (`FunctionBody::Partial` chains and class-instance descriptors).
//! `_singledispatchmethod_get` is also a class value at runtime because
//! `inspect.isroutine` uses it as an `isinstance` target.
//!
//! `partialmethod` is a native class implementing CPython's descriptor
//! protocol: `__get__` binds the instance (or returns an unbound callable)
//! and merges stored arguments with the arguments of the call, filling
//! `Placeholder` holes exactly like `functools.partialmethod` does. The
//! `Placeholder` singleton is an instance of `_PlaceholderType`.
//!
//! `cached_property` is a native class too, and it caches for real: `__get__`
//! calls the wrapped getter once per instance and stores the result in the
//! instance's `__dict__` under the attribute name, so every later read is a
//! plain instance-attribute hit. The class namespace has no creation hook
//! (see [`cached_property_name`]), so the descriptor learns its attribute name
//! from a `__set_name__` call when one happens and otherwise recovers the same
//! name from the owner class namespace on the first access.
//!
//! `lru_cache`/`cache` build a real memoising `_lru_cache_wrapper`: a call is
//! keyed by its positional and keyword arguments (plus their type spellings
//! when `typed=True`), a positive `maxsize` evicts the least-recently-used
//! entries, `maxsize=0` never stores, and the wrapper exposes
//! `cache_info`/`cache_clear`/`cache_parameters` plus a `__get__` that binds
//! it as a method. Decorator and direct-decorator spellings are both accepted
//! (`@cache`, `@lru_cache`, `@lru_cache(maxsize=...)`).
//!
//! `singledispatch` builds a real dispatcher object: it keeps the default
//! implementation in a `registry` mapping, resolves the best implementation
//! from the argument's class linearization (and from the ABC virtual-subclass
//! registry), and forwards every call — positional and keyword — to it.
//! `register` accepts a class, a union of classes or a bare annotated
//! function, exactly like CPython. `singledispatchmethod` is a real
//! descriptor whose `__get__` returns the `_singledispatchmethod_get` wrapper;
//! the wrapper dispatches on the first call argument and re-binds the
//! implementation to the instance or class it was read from.
//!
//! `total_ordering` installs the missing comparison methods on a class. Each
//! generated method calls the class-level source operation
//! (`type(self).__lt__` & co.) and derives the requested result from it,
//! propagating `NotImplemented` unchanged.
//!
//! Limits, reported instead of fabricated:
//! - `functools.partial` objects do not fill `Placeholder` holes themselves
//!   (the partial call path lives in the value layer); `partialmethod`
//!   forwards its own placeholders through the merged argument list.
//! - `singledispatch` does not cache dispatch results: the ABC
//!   `get_cache_token()` never needs to invalidate anything, and every call
//!   walks the registry (`_clear_cache` is therefore a no-op).

use super::ModuleDef;
use super::*;

mod specs;

use hydro_ir::ParamKind;

use crate::core::value::{self, ClassEntry, FunctionBody, NONE};
use crate::exc::{self, ATTRIBUTE_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use hydro_ir::{Builtin, MethodKind};

/// CPython's `functools.WRAPPER_ASSIGNMENTS`.
const WRAPPER_ASSIGNMENTS: [&str; 5] = [
    "__module__",
    "__name__",
    "__qualname__",
    "__doc__",
    "__annotations__",
];

/// CPython's `functools.WRAPPER_UPDATES`.
const WRAPPER_UPDATES: [&str; 1] = ["__dict__"];

/// A `(name, ...)` tuple of freshly allocated strings, kept rooted while the
/// tuple allocation may trigger a collection.
fn string_tuple(names: &[&str]) -> i64 {
    let items: Vec<i64> = names
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let roots = heap::root_values(&items);
    let tuple = value::tuple_new(items);
    heap::release_roots(roots);
    tuple
}

/// `functools.WRAPPER_ASSIGNMENTS` as a value tuple.
pub(crate) fn default_assigned() -> i64 {
    string_tuple(&WRAPPER_ASSIGNMENTS)
}

/// `functools.WRAPPER_UPDATES` as a value tuple.
pub(crate) fn default_updated() -> i64 {
    string_tuple(&WRAPPER_UPDATES)
}

/// Resolves an optional `assigned`/`updated` argument.
///
/// Codegen pads an omitted keyword slot with `None` (`wraps(f, updated=())`
/// lowers to `wraps(f, None, ())`), so `None` stands for "use the default
/// list". An explicit `None` from source cannot be distinguished from the
/// padding and takes the same path, which is the convention every native
/// module function with optional parameters follows.
fn wrapper_argument(argument: Option<i64>, default: fn() -> i64) -> i64 {
    match argument {
        Some(item) if item != NONE => item,
        _ => default(),
    }
}

/// Outcome of reading one attribute for `update_wrapper`: a missing attribute
/// leaves the pending `AttributeError` in place so the caller can decide
/// whether CPython skips it (`assigned`) or propagates it (`updated`).
enum AttributeRead {
    Found(i64),
    Missing,
    Failed,
}

fn read_attribute(obj: i64, name: &str) -> AttributeRead {
    let result = crate::core::methods::getattr(obj, name.as_ptr(), name.len());
    if !exc::pending() {
        return AttributeRead::Found(result);
    }
    if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
        return AttributeRead::Missing;
    }
    AttributeRead::Failed
}

fn write_attribute(obj: i64, name: &str, item: i64) -> bool {
    crate::core::methods::setattr(obj, name.as_ptr(), name.len(), item);
    !exc::pending()
}

/// Materialises an `assigned`/`updated` argument as attribute names.
///
/// CPython iterates the argument; Hydro accepts the tuple/list forms the
/// standard library and ordinary call sites produce and reports a `TypeError`
/// for anything else instead of guessing.
fn attribute_names(items: i64, parameter: &str) -> Result<Vec<String>, ()> {
    let Some(entries) = value::as_tuple(items).or_else(|| value::as_list(items)) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "update_wrapper() argument '{parameter}' must be a sequence of attribute names, not '{}'",
                value::type_name(items)
            ),
        );
        return Err(());
    };
    let mut names = Vec::with_capacity(entries.len());
    for &entry in entries {
        match value::as_str(entry) {
            Some(name) => names.push(name.to_string()),
            None => {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "attribute name must be string, not '{}'",
                        value::type_name(entry)
                    ),
                );
                return Err(());
            }
        }
    }
    Ok(names)
}

/// `functools.update_wrapper(wrapper, wrapped, assigned=WRAPPER_ASSIGNMENTS,
/// updated=WRAPPER_UPDATES)`.
///
/// Follows CPython's algorithm exactly: assigned attributes that `wrapped`
/// exposes are copied onto `wrapper`, missing ones are skipped (an absent
/// `__dict__`/`__annotations__` therefore never fabricates a value), the
/// `updated` attributes are updated from `wrapped` (defaulting to an empty
/// mapping when absent), and `wrapper.__wrapped__` is set to `wrapped`.
fn update_wrapper(wrapper: i64, wrapped: i64, assigned: Option<i64>, updated: Option<i64>) -> i64 {
    let roots = heap::root_values(&[wrapper, wrapped]);
    let assigned = wrapper_argument(assigned, default_assigned);
    // The assigned default may allocate, and the updated default allocates
    // again; keep the first list rooted while the second is materialised.
    let assigned_roots = heap::root_values(&[assigned]);
    let updated = wrapper_argument(updated, default_updated);
    let inner = heap::root_values(&[assigned, updated]);
    heap::release_roots(assigned_roots);
    let result = apply_wrapper_metadata(wrapper, wrapped, assigned, updated);
    heap::release_roots(inner);
    heap::release_roots(roots);
    result
}

fn apply_wrapper_metadata(wrapper: i64, wrapped: i64, assigned: i64, updated: i64) -> i64 {
    let Ok(assigned_names) = attribute_names(assigned, "assigned") else {
        return NONE;
    };
    let Ok(updated_names) = attribute_names(updated, "updated") else {
        return NONE;
    };
    for name in assigned_names {
        match read_attribute(wrapped, &name) {
            AttributeRead::Found(item) => {
                // `getattr` may have allocated the value just read, so keep it
                // rooted while `setattr` allocates the wrapper's storage.
                let roots = heap::root_values(&[item]);
                let written = write_attribute(wrapper, &name, item);
                heap::release_roots(roots);
                if !written {
                    return NONE;
                }
            }
            // CPython ignores an assigned attribute `wrapped` does not have.
            AttributeRead::Missing => {
                exc::clear();
            }
            AttributeRead::Failed => return NONE,
        }
    }
    for name in updated_names {
        // `getattr(wrapper, attr)` is unguarded in CPython, so a wrapper
        // without the mapping propagates the AttributeError.
        let target = match read_attribute(wrapper, &name) {
            AttributeRead::Found(item) => item,
            AttributeRead::Missing | AttributeRead::Failed => return NONE,
        };
        let roots = heap::root_values(&[target]);
        let source = match read_attribute(wrapped, &name) {
            AttributeRead::Found(item) => item,
            AttributeRead::Missing => {
                exc::clear();
                value::dict_new(Vec::new())
            }
            AttributeRead::Failed => {
                heap::release_roots(roots);
                return NONE;
            }
        };
        let argv = [source];
        let edges = heap::root_values(&[source]);
        crate::core::methods::call(
            target,
            b"update".as_ptr(),
            "update".len(),
            argv.len(),
            argv.as_ptr(),
        );
        heap::release_roots(edges);
        heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
    }
    if !write_attribute(wrapper, "__wrapped__", wrapped) {
        return NONE;
    }
    wrapper
}

/// `functools.wraps(wrapped, assigned=WRAPPER_ASSIGNMENTS,
/// updated=WRAPPER_UPDATES)`: the decorator that applies `update_wrapper`
/// with the given (or default) assignment lists.
///
/// The decorator is a `functools.partial` of the internal `_wraps_apply`
/// helper. `functools.partial` prepends its bound arguments, so the helper
/// takes the decorator's single argument — the wrapper — last:
/// `_wraps_apply(wrapped, assigned, updated, wrapper)`. The partial therefore
/// binds `wrapped`, `assigned` and `updated` (the defaults when they were
/// omitted) and keeps every bound value as a traced GC edge.
pub(crate) fn wraps_decorator(wrapped: i64, assigned: Option<i64>, updated: Option<i64>) -> i64 {
    let apply = value::native_function_new("functools", "_wraps_apply", 4);
    let roots = heap::root_values(&[wrapped, apply]);
    let assigned = wrapper_argument(assigned, default_assigned);
    // Both lists must survive the allocations that follow; root each one as it
    // is produced so a collection cannot drop the first while the second is
    // being materialised.
    let assigned_roots = heap::root_values(&[assigned]);
    let updated = wrapper_argument(updated, default_updated);
    let bound = [wrapped, assigned, updated];
    let edges = heap::root_values(&bound);
    heap::release_roots(assigned_roots);
    let decorator = value::partial_new(apply, bound.to_vec());
    heap::release_roots(edges);
    heap::release_roots(roots);
    decorator
}

/// `functools._unwrap_partial(func)`: repeatedly replaces a
/// `functools.partial` with its `.func` target.
pub(crate) fn unwrap_partial(mut value: i64) -> i64 {
    loop {
        let Some(function) = value::as_function(value) else {
            return value;
        };
        match &function.body {
            FunctionBody::Partial { function, .. } => value = *function,
            _ => return value,
        }
    }
}

/// Reads an attribute from an instance dictionary or its class namespace.
///
/// Only plain data attributes are considered: invoking a descriptor here would
/// execute Python code during unwrapping, which `inspect` does not do either
/// (it reads `__partialmethod__`/`func` as data).
fn instance_attribute(obj: i64, name: &str) -> Option<i64> {
    let class = value::instance_class_value(obj)?;
    if let Some(attribute) = value::instance_attr(obj, name) {
        return Some(attribute);
    }
    match value::class_lookup(class, name) {
        Some(ClassEntry::Attr(attribute)) => Some(attribute),
        _ => None,
    }
}

/// A representable `partialmethod` descriptor: an instance of a class named
/// `partialmethod` with a stored `func` callable.
fn is_partialmethod_descriptor(obj: i64) -> bool {
    value::instance_class_name(obj) == Some("partialmethod")
        && instance_attribute(obj, "func").is_some()
}

/// `functools._unwrap_partialmethod(func)`.
///
/// Follows CPython's loop: unwrap `__partialmethod__` back-references, unwrap
/// the descriptor's `func`, then unwrap any `partial` chain. Value identity is
/// used as the termination condition, like the pure-Python implementation.
pub(crate) fn unwrap_partialmethod(mut value: i64) -> i64 {
    let mut previous = NONE;
    while value != previous {
        previous = value;
        while let Some(marker) = instance_attribute(value, "__partialmethod__") {
            if !is_partialmethod_descriptor(marker) || marker == value {
                break;
            }
            value = marker;
        }
        while is_partialmethod_descriptor(value) {
            let Some(target) = instance_attribute(value, "func") else {
                break;
            };
            if target == value {
                break;
            }
            value = target;
        }
        value = unwrap_partial(value);
    }
    value
}

/// The callable stored by a `singledispatchmethod`/`partialmethod` descriptor
/// (`descriptor.func`). Raises `AttributeError` when the attribute is absent.
fn descriptor_function(unbound: i64) -> i64 {
    if let Some(function) = instance_attribute(unbound, "func") {
        return function;
    }
    // A `partial` wrapper's target is the representable function behind it.
    if let Some(function) = value::as_function(unbound) {
        if matches!(&function.body, FunctionBody::Partial { .. }) {
            return unwrap_partial(unbound);
        }
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "'{}' object has no attribute 'func'",
            value::type_name(unbound)
        ),
    )
}

/// The cached `functools._singledispatchmethod_get` class.
///
/// `inspect.isroutine` reads it as an `isinstance` target, so every access
/// must return one class value.
pub(crate) fn singledispatchmethod_get_class() -> i64 {
    if let Some(cached) =
        crate::core::globals::registry_get("functools._singledispatchmethod_get.class")
    {
        return cached;
    }
    // The call form takes `(self, *args, **kwargs)`; the binder materialises
    // the variadic tail as a list and the keywords as a dict, so the
    // trampoline can forward both to the dispatched implementation.
    let call = method_entry(
        "functools",
        "_singledispatchmethod_get.__call__",
        get_call_entry,
        variadic_parameters(),
    );
    let name = method_entry(
        "functools",
        "_singledispatchmethod_get.__name__",
        get_name_entry,
        vec![self_parameter()],
    );
    let qualname = method_entry(
        "functools",
        "_singledispatchmethod_get.__qualname__",
        get_qualname_entry,
        vec![self_parameter()],
    );
    let wrapped = method_entry(
        "functools",
        "_singledispatchmethod_get.__wrapped__",
        get_wrapped_entry,
        vec![self_parameter()],
    );
    let methods: Vec<(String, i64, MethodKind)> = vec![
        (
            "__init__".to_string(),
            value::native_function_new(
                "functools",
                "_singledispatchmethod_get.__init__",
                usize::MAX,
            ),
            MethodKind::Normal,
        ),
        (
            "__repr__".to_string(),
            value::native_function_new("functools", "_singledispatchmethod_get.__repr__", 1),
            MethodKind::Normal,
        ),
        ("__call__".to_string(), call, MethodKind::Normal),
        // CPython exposes these lazily from the wrapped function; they are
        // data descriptors so `inspect` and `abc` can read them off the
        // wrapper without a `__getattr__` hook.
        ("__name__".to_string(), name, MethodKind::Property),
        ("__qualname__".to_string(), qualname, MethodKind::Property),
        ("__wrapped__".to_string(), wrapped, MethodKind::Property),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full(
        "_singledispatchmethod_get".to_string(),
        NONE,
        methods,
        Vec::new(),
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set("functools._singledispatchmethod_get.class", class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Stores the descriptor and receiver on a `_singledispatchmethod_get`
/// instance. Returns the instance, or a pending `None` on error.
fn init_get(instance: i64, unbound: i64, obj: i64, cls: i64) -> i64 {
    let function = descriptor_function(unbound);
    if exc::pending() {
        return NONE;
    }
    // `singledispatchmethod.__init__` stores its dispatcher on the descriptor;
    // resolving it here (instead of on every call) mirrors CPython's
    // `_dispatch = unbound.dispatcher.dispatch`.
    let dispatcher = instance_attribute(unbound, "dispatcher").unwrap_or(NONE);
    let roots = heap::root_values(&[unbound, obj, cls, function, dispatcher]);
    value::instance_setattr(instance, "_unbound".to_string(), unbound);
    value::instance_setattr(instance, "_obj".to_string(), obj);
    value::instance_setattr(instance, "_cls".to_string(), cls);
    value::instance_setattr(instance, "_func".to_string(), function);
    if dispatcher != NONE {
        value::instance_setattr(instance, "_dispatcher".to_string(), dispatcher);
    }
    heap::release_roots(roots);
    instance
}

/// Allocates a `_singledispatchmethod_get` wrapper for `(unbound, obj, cls)`.
fn new_get(unbound: i64, obj: i64, cls: i64) -> i64 {
    let class = singledispatchmethod_get_class();
    let roots = heap::root_values(&[unbound, obj, cls, class]);
    let instance = value::instance_new(class);
    let result = init_get(instance, unbound, obj, cls);
    heap::release_roots(roots);
    result
}

fn get_repr(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return value::str_alloc("<single dispatch method _singledispatchmethod_get>".to_string());
    };
    let name = value::instance_attr(instance, "_func")
        .and_then(|function| value::as_function(function).map(|f| f.name.clone()))
        .unwrap_or_else(|| "?".to_string());
    let obj = value::instance_attr(instance, "_obj").unwrap_or(NONE);
    if obj == NONE {
        value::str_alloc(format!("<single dispatch method {name}>"))
    } else {
        value::str_alloc(format!(
            "<bound single dispatch method {name} of {}>",
            value::repr(obj)
        ))
    }
}

/// Materialises the `functools` constants.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "Placeholder" => placeholder(),
        "_PlaceholderType" => placeholder_type_class(),
        // The default assignment lists `functools.update_wrapper` uses; both
        // are value tuples, so a caller can pass them back explicitly.
        "WRAPPER_ASSIGNMENTS" => default_assigned(),
        "WRAPPER_UPDATES" => default_updated(),
        "_CacheInfo" => cache_info_class(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'functools' has no attribute '{name}'"),
        ),
    }
}

/// Cached `functools._PlaceholderType` class. The class is the identity of
/// the `Placeholder` singleton, so every access must return the same value.
pub(crate) fn placeholder_type_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._PlaceholderType") {
        return cached;
    }
    let repr = method_entry(
        "functools",
        "_placeholder_repr",
        placeholder_repr_entry,
        vec![self_parameter()],
    );
    let class = value::class_new(
        "_PlaceholderType".to_string(),
        NONE,
        vec![("__repr__".to_string(), repr)],
    );
    crate::core::globals::registry_set("functools._PlaceholderType", class);
    class
}

/// The `functools.Placeholder` singleton.
pub(crate) fn placeholder() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools.Placeholder") {
        return cached;
    }
    let class = placeholder_type_class();
    let instance = value::instance_new(class);
    crate::core::globals::registry_set("functools.Placeholder", instance);
    instance
}

/// Whether `item` is any `_PlaceholderType` instance (the singleton or a
/// separately constructed one, which behaves the same way).
fn is_placeholder(item: i64) -> bool {
    value::instance_class_value(item) == Some(placeholder_type_class())
}

/// A `self` parameter descriptor for native methods.
fn self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

/// Builds a native method with a declared signature and full-argv trampoline.
///
/// These internal names have no entry in the central module spec: callers must
/// reach them through the shared signature binder (attribute dispatch, `super`,
/// `builtins::call_kw`), which runs the trampoline with the receiver bound.
/// A plain positional call instead resolves the body as a module function and
/// raises `AttributeError`.
fn method_entry(
    module: &'static str,
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> i64 {
    let function = value::native_function_new(module, name, usize::MAX);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

extern "C" fn placeholder_repr_entry(_argv: *const i64) -> i64 {
    value::str_alloc("Placeholder".to_string())
}

extern "C" fn partialmethod_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    partialmethod_repr(unsafe { *argv })
}

extern "C" fn partialmethod_isabstractmethod_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `self` first.
    partialmethod_isabstractmethod(unsafe { *argv })
}

/// The cached `functools._partialmethod_call` class: the callable produced by
/// `partialmethod.__get__` when the wrapped callable has no descriptor
/// protocol of its own. It stores the descriptor and, for instance access,
/// the bound receiver.
fn partialmethod_call_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._partialmethod_call") {
        return cached;
    }
    let signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let call = value::native_function_new("functools", "_partialmethod_call", usize::MAX);
    value::function_set_signature(call, signature);
    value::function_set_full_entry(call, partialmethod_call_entry as *const () as usize);
    let class = value::class_new(
        "_partialmethod_call".to_string(),
        NONE,
        vec![("__call__".to_string(), call)],
    );
    crate::core::globals::registry_set("functools._partialmethod_call", class);
    class
}

/// The cached `functools.partialmethod` class.
pub(crate) fn partialmethod_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools.partialmethod") {
        return cached;
    }
    let init_signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "func".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let init = value::native_function_new("functools", "_partialmethod_init", usize::MAX);
    value::function_set_signature(init, init_signature);
    value::function_set_full_entry(init, partialmethod_init_entry as *const () as usize);
    let repr = method_entry(
        "functools",
        "_partialmethod_repr",
        partialmethod_repr_entry,
        vec![self_parameter()],
    );
    let get = method_entry(
        "functools",
        "_partialmethod_get",
        partialmethod_get_entry,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "obj".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    let is_abstract_method = method_entry(
        "functools",
        "_partialmethod_isabstractmethod",
        partialmethod_isabstractmethod_entry,
        vec![self_parameter()],
    );
    let class = value::class_new_full(
        "partialmethod".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("__repr__".to_string(), repr, MethodKind::Normal),
            ("__get__".to_string(), get, MethodKind::Normal),
            (
                "__isabstractmethod__".to_string(),
                is_abstract_method,
                MethodKind::Property,
            ),
        ],
        Vec::new(),
    );
    crate::core::globals::registry_set("functools.partialmethod", class);
    class
}

/// `functools.partialmethod(func, /, *args, **keywords)` through the module
/// call path.
pub(crate) fn new_partialmethod(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(func) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "partialmethod() missing required argument 'func'",
        );
    };
    build_partialmethod(func, &args[1..], keywords)
}

/// `functools.partialmethod.__init__` through the class-call path. The binder
/// passes `(self, func, *args, **kwargs)`.
extern "C" fn partialmethod_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes one slot per declared parameter.
    let instance = unsafe { *argv };
    let func = unsafe { *argv.add(1) };
    let args_value = unsafe { *argv.add(2) };
    let kwargs_value = unsafe { *argv.add(3) };
    let args: Vec<i64> = value::as_list(args_value)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let keywords: Vec<(String, i64)> = value::as_dict(kwargs_value)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(key, item)| value::as_str(*key).map(|name| (name.to_string(), *item)))
                .collect()
        })
        .unwrap_or_default();
    let roots = heap::root_values(&[instance, func]);
    let result = initialize_partialmethod(instance, func, &args, &keywords);
    heap::release_roots(roots);
    result
}

/// Validates the arguments and stores CPython's `partialmethod` state.
fn build_partialmethod(func: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let class = partialmethod_class();
    let roots = heap::root_values(&[func, class]);
    let instance = value::instance_new(class);
    let instance_roots = heap::root_values(&[instance]);
    let result = initialize_partialmethod(instance, func, args, keywords);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// Stores `func`/`args`/`keywords` plus the placeholder bookkeeping on
/// `instance`, flattening a nested `partialmethod` like CPython's
/// `_partial_new`. Returns the instance, or `None` with a pending exception.
fn initialize_partialmethod(
    instance: i64,
    func: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let callable_or_descriptor =
        value::truthy(crate::core::builtins::callable(func)) || has_descriptor_get(func);
    if !callable_or_descriptor {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "the first argument {} must be a callable or a descriptor",
                value::repr(func)
            ),
        );
    }
    if let Some(last) = args.last() {
        if is_placeholder(*last) {
            return exc::raise_with_message(TYPE_ERROR, "trailing Placeholders are not allowed");
        }
    }
    for (_, item) in keywords {
        if is_placeholder(*item) {
            return exc::raise_with_message(
                TYPE_ERROR,
                "Placeholder cannot be passed as a keyword argument",
            );
        }
    }
    // Flatten a partialmethod of the same class, like CPython's `_partial_new`.
    let mut stored_func = func;
    let mut stored_args: Vec<i64> = args.to_vec();
    let mut stored_keywords: Vec<(String, i64)> = keywords.to_vec();
    if value::instance_class_value(func) == Some(partialmethod_class()) {
        let previous_args = attribute_tuple(func, "args").unwrap_or_default();
        let previous_keywords = attribute_pairs(func, "keywords").unwrap_or_default();
        let phcount = attribute_count(func, "_phcount");
        let mut merged = previous_args.clone();
        if !args.is_empty() {
            merged.extend_from_slice(args);
            if phcount > 0 {
                if args.len() < phcount {
                    for _ in 0..(phcount - args.len()) {
                        merged.push(placeholder());
                    }
                }
                let order = merger_order(&previous_args);
                merged = apply_order(&order, &merged);
                if args.len() > phcount {
                    merged.extend_from_slice(&args[phcount..]);
                }
            }
        }
        if merged.last().is_some_and(|item| is_placeholder(*item)) {
            return exc::raise_with_message(TYPE_ERROR, "trailing Placeholders are not allowed");
        }
        let mut combined = previous_keywords;
        for (name, item) in keywords {
            combined.retain(|(existing, _)| existing != name);
            combined.push((name.clone(), *item));
        }
        stored_func = attribute(func, "func").unwrap_or(NONE);
        stored_args = merged;
        stored_keywords = combined;
    }
    // Recompute the placeholder bookkeeping for the flattened argument list.
    let count = stored_args
        .iter()
        .filter(|item| is_placeholder(**item))
        .count();
    let merger = if count == 0 {
        NONE
    } else {
        let keys: Vec<i64> = merger_order(&stored_args)
            .iter()
            .map(|index| value::encode_int(*index as i64).unwrap_or(NONE))
            .collect();
        value::item_getter_new(keys)
    };
    let args_tuple = value::tuple_new(stored_args.clone());
    let keyword_dict = value::dict_new(
        stored_keywords
            .iter()
            .map(|(name, item)| (value::str_alloc(name.clone()), *item))
            .collect(),
    );
    let count_value = value::encode_int(count as i64).unwrap_or(NONE);
    let roots = heap::root_values(&[instance, stored_func, args_tuple, keyword_dict, merger]);
    for (name, item) in [
        ("func", stored_func),
        ("args", args_tuple),
        ("keywords", keyword_dict),
        ("_phcount", count_value),
        ("_merger", merger),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    heap::release_roots(roots);
    instance
}

/// The itemgetter key order `_partial_prepare_merger` computes: stored
/// placeholders consume the call arguments that follow the stored ones.
fn merger_order(stored: &[i64]) -> Vec<usize> {
    let mut order = Vec::with_capacity(stored.len());
    let mut next = stored.len();
    for (index, item) in stored.iter().enumerate() {
        if is_placeholder(*item) {
            order.push(next);
            next += 1;
        } else {
            order.push(index);
        }
    }
    order
}

fn apply_order(order: &[usize], values: &[i64]) -> Vec<i64> {
    let mut out = Vec::with_capacity(order.len());
    for index in order {
        match values.get(*index) {
            Some(item) => out.push(*item),
            None => return out,
        }
    }
    out
}

/// Reads a stored value attribute without invoking descriptors.
fn attribute(obj: i64, name: &str) -> Option<i64> {
    value::instance_attr(obj, name)
}

fn attribute_tuple(obj: i64, name: &str) -> Option<Vec<i64>> {
    match attribute(obj, name) {
        Some(value) => {
            let items = value::as_tuple(value)?;
            Some(items.to_vec())
        }
        None => None,
    }
}

fn attribute_pairs(obj: i64, name: &str) -> Option<Vec<(String, i64)>> {
    let value = attribute(obj, name)?;
    let pairs = value::as_dict(value)?;
    Some(
        pairs
            .iter()
            .filter_map(|(key, item)| value::as_str(*key).map(|name| (name.to_string(), *item)))
            .collect(),
    )
}

fn attribute_count(obj: i64, name: &str) -> usize {
    attribute(obj, name)
        .and_then(value::as_integer)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0)
}

/// Whether `obj` itself implements the descriptor protocol (`__get__`).
fn has_descriptor_get(obj: i64) -> bool {
    if value::as_descriptor(obj).is_some() {
        return true;
    }
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    value::class_lookup(class, "__get__").is_some()
}

/// `obj.__get__(instance, owner)` for objects with a descriptor protocol.
/// Returns `None` when `obj` has none.
fn descriptor_protocol_get(obj: i64, instance: i64, owner: i64) -> Option<i64> {
    if let Some(state) = value::as_descriptor(obj) {
        return Some(match state.kind {
            value::DescriptorKind::Classmethod => value::partial_new(state.target, vec![owner]),
            value::DescriptorKind::Staticmethod => state.target,
            value::DescriptorKind::Property => {
                if instance == NONE {
                    obj
                } else {
                    let mut call_args = vec![instance];
                    crate::core::builtins::call(state.target, 1, call_args.as_mut_ptr())
                }
            }
            // `type.__annotations__`: report the owner's own annotations.
            value::DescriptorKind::TypeAnnotations => {
                value::class_annotations(owner).unwrap_or(NONE)
            }
        });
    }
    let class = value::instance_class_value(obj)?;
    value::class_lookup(class, "__get__")?;
    let getter = value::bound_method_new(obj, "__get__".to_string());
    let args = [instance, owner];
    Some(crate::core::builtins::call(
        getter,
        args.len(),
        args.as_ptr(),
    ))
}

/// `partialmethod.__get__(self, obj, cls)`.
extern "C" fn partialmethod_get_entry(argv: *const i64) -> i64 {
    let this = unsafe { *argv };
    let obj = unsafe { *argv.add(1) };
    let cls = unsafe { *argv.add(2) };
    let Some(func) = attribute(this, "func") else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "partialmethod has no 'func'");
    };
    if let Some(new_func) = descriptor_protocol_get(func, obj, cls) {
        if new_func != func {
            let args = attribute_tuple(this, "args").unwrap_or_default();
            let keywords = attribute_pairs(this, "keywords").unwrap_or_default();
            return value::partial_new_with_keywords(new_func, args, keywords);
        }
    }
    // The wrapped callable is not a descriptor: build CPython's unbound
    // `_method` callable, bound to `obj` unless this is a class access.
    let class = partialmethod_call_class();
    let roots = heap::root_values(&[this, class]);
    let callable = value::instance_new(class);
    let bound = if obj == NONE { NONE } else { obj };
    value::instance_setattr(callable, "_descriptor".to_string(), this);
    value::instance_setattr(callable, "_bound".to_string(), bound);
    value::instance_setattr(callable, "__partialmethod__".to_string(), this);
    heap::release_roots(roots);
    value::bound_method_new(callable, "__call__".to_string())
}

/// `_partialmethod_call.__call__(self, *args, **kwargs)`: merges the stored
/// arguments (filling `Placeholder` holes) and calls the wrapped callable.
extern "C" fn partialmethod_call_entry(argv: *const i64) -> i64 {
    let this = unsafe { *argv };
    let call_args_value = unsafe { *argv.add(1) };
    let call_kwargs_value = unsafe { *argv.add(2) };
    let call_args: Vec<i64> = value::as_list(call_args_value)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let call_keywords: Vec<(String, i64)> = value::as_dict(call_kwargs_value)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(key, item)| value::as_str(*key).map(|name| (name.to_string(), *item)))
                .collect()
        })
        .unwrap_or_default();
    let Some(descriptor) = attribute(this, "_descriptor") else {
        return exc::raise_with_message(TYPE_ERROR, "partialmethod callable has no descriptor");
    };
    let Some(func) = attribute(descriptor, "func") else {
        return exc::raise_with_message(TYPE_ERROR, "partialmethod has no 'func'");
    };
    let stored = attribute_tuple(descriptor, "args").unwrap_or_default();
    let mut keywords = attribute_pairs(descriptor, "keywords").unwrap_or_default();
    for (name, item) in call_keywords {
        keywords.retain(|(existing, _)| existing != &name);
        keywords.push((name, item));
    }
    let bound = attribute(this, "_bound").unwrap_or(NONE);
    let (receiver, mut tail) = if bound == NONE {
        if call_args.is_empty() {
            return exc::raise_with_message(
                TYPE_ERROR,
                "partialmethod callable missing required argument 'cls_or_self'",
            );
        }
        (call_args[0], call_args[1..].to_vec())
    } else {
        (bound, call_args)
    };
    let (stored_args, remaining) = merge_placeholders(&stored, &tail);
    if exc::pending() {
        return NONE;
    }
    tail = remaining;
    let mut final_args = Vec::with_capacity(1 + stored_args.len() + tail.len());
    final_args.push(receiver);
    final_args.extend_from_slice(&stored_args);
    final_args.extend_from_slice(&tail);
    let roots = heap::root_values(&final_args);
    let result = call_with_keywords(func, &final_args, &keywords);
    heap::release_roots(roots);
    result
}

/// Fills the `Placeholder` holes of `stored` from `call_args`, returning the
/// merged stored arguments and the unconsumed call arguments.
fn merge_placeholders(stored: &[i64], call_args: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let phcount = stored.iter().filter(|item| is_placeholder(**item)).count();
    if phcount == 0 {
        return (stored.to_vec(), call_args.to_vec());
    }
    if call_args.len() < phcount {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "missing positional arguments in 'partialmethod' call; expected at least \
                 {phcount}, got {}",
                call_args.len()
            ),
        );
        return (Vec::new(), Vec::new());
    }
    let mut merged = Vec::with_capacity(stored.len());
    let mut next = 0usize;
    for item in stored {
        if is_placeholder(*item) {
            merged.push(call_args[next]);
            next += 1;
        } else {
            merged.push(*item);
        }
    }
    (merged, call_args[phcount..].to_vec())
}

/// Calls `target` with positional arguments and keyword pairs.
fn call_with_keywords(target: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if keywords.is_empty() {
        return crate::core::builtins::call(target, args.len(), args.as_ptr());
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, item) in keywords {
        pairs.push(value::str_alloc(name.clone()));
        pairs.push(*item);
    }
    crate::core::builtins::call_kw(
        target,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    )
}

/// `partialmethod.__repr__`.
fn partialmethod_repr(instance: i64) -> i64 {
    let func = attribute(instance, "func").unwrap_or(NONE);
    let args = attribute_tuple(instance, "args").unwrap_or_default();
    let keywords = attribute_pairs(instance, "keywords").unwrap_or_default();
    let mut rendered = String::from("functools.partialmethod(");
    rendered.push_str(&value::repr(func));
    for item in &args {
        rendered.push_str(", ");
        rendered.push_str(&value::repr(*item));
    }
    for (name, item) in &keywords {
        rendered.push_str(", ");
        rendered.push_str(name);
        rendered.push('=');
        rendered.push_str(&value::repr(*item));
    }
    rendered.push(')');
    value::str_alloc(rendered)
}

/// `partialmethod.__isabstractmethod__`: forwards the wrapped callable's flag.
fn partialmethod_isabstractmethod(instance: i64) -> i64 {
    let func = attribute(instance, "func").unwrap_or(NONE);
    if func == NONE {
        return value::FALSE;
    }
    let flag = crate::core::methods::getattr(
        func,
        b"__isabstractmethod__".as_ptr(),
        "__isabstractmethod__".len(),
    );
    if exc::pending() {
        exc::clear();
        return value::FALSE;
    }
    value::bool_value(value::truthy(flag))
}

// cached_property

/// The cached `functools.cached_property` class.
///
/// The state lives in instance attributes, exactly like the pure-Python
/// class: `func` is the wrapped getter, `attrname` the attribute name learned
/// from `__set_name__` (or recovered by [`cached_property_name`]), and
/// `__doc__`/`__module__`/`__name__` mirror the getter's metadata.
pub(crate) fn cached_property_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools.cached_property") {
        return cached;
    }
    let init = method_entry(
        "functools",
        "_cached_property_init",
        cached_property_init_entry,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "func".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    let get = method_entry(
        "functools",
        "_cached_property_get",
        cached_property_get_entry,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "instance".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "owner".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    let set_name = method_entry(
        "functools",
        "_cached_property_set_name",
        cached_property_set_name_entry,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "owner".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "name".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    let class = value::class_new_full(
        "cached_property".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("__get__".to_string(), get, MethodKind::Normal),
            ("__set_name__".to_string(), set_name, MethodKind::Normal),
        ],
        Vec::new(),
    );
    crate::core::globals::registry_set("functools.cached_property", class);
    class
}

/// `functools.cached_property(func)` through the module call path.
///
/// `CPython`'s `__init__(self, func)` also accepts `func` by keyword, so the
/// module entry binds the same name.
pub(crate) fn new_cached_property(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "cached_property.__init__() takes 2 positional arguments ({} given)",
                1 + args.len()
            ),
        );
    }
    let mut func = args.first().copied();
    for (name, item) in keywords {
        if name != "func" {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("cached_property.__init__() got an unexpected keyword argument '{name}'"),
            );
        }
        if func.is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                "cached_property.__init__() got multiple values for argument 'func'",
            );
        }
        func = Some(*item);
    }
    let Some(func) = func else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "cached_property.__init__() missing 1 required positional argument: 'func'",
        );
    };
    build_cached_property(func)
}

/// Allocates a `cached_property` descriptor for `func`.
fn build_cached_property(func: i64) -> i64 {
    let class = cached_property_class();
    let roots = heap::root_values(&[func, class]);
    let instance = value::instance_new(class);
    let instance_roots = heap::root_values(&[instance]);
    let result = initialize_cached_property(instance, func);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// Stores CPython's `cached_property` state on `instance`.
fn initialize_cached_property(instance: i64, func: i64) -> i64 {
    let roots = heap::root_values(&[instance, func]);
    value::instance_setattr(instance, "func".to_string(), func);
    // `None` until `__set_name__` (or the owner-namespace lookup) names it.
    value::instance_setattr(instance, "attrname".to_string(), NONE);
    for name in ["__doc__", "__module__", "__name__"] {
        let metadata = cached_property_metadata(func, name);
        value::instance_setattr(instance, name.to_string(), metadata);
    }
    heap::release_roots(roots);
    instance
}

/// The getter metadata CPython copies in `cached_property.__init__`.
///
/// Hydro function values keep `__name__`/`__doc__`/`__module__` in their
/// metadata slots; other callables carry none of them, so the attribute is
/// `None` instead of raising from `__init__`.
fn cached_property_metadata(func: i64, name: &str) -> i64 {
    if value::as_function(func).is_none() {
        return NONE;
    }
    match name {
        "__doc__" => value::function_doc(func),
        "__module__" => value::function_module(func).unwrap_or(NONE),
        _ => value::str_alloc(value::function_name(func)),
    }
}

/// `cached_property.__init__(self, func)` through the class-call path.
extern "C" fn cached_property_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes `(self, func)`.
    let instance = unsafe { *argv };
    let func = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[instance, func]);
    let result = initialize_cached_property(instance, func);
    heap::release_roots(roots);
    result
}

/// `cached_property.__get__(self, instance, owner=None)`.
extern "C" fn cached_property_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the descriptor binder passes `(self, instance, owner)`.
    let this = unsafe { *argv };
    let instance = unsafe { *argv.add(1) };
    let owner = unsafe { *argv.add(2) };
    cached_property_get(this, instance, owner)
}

fn cached_property_get(this: i64, instance: i64, owner: i64) -> i64 {
    // Class access returns the descriptor itself, exactly like CPython.
    if instance == NONE {
        return this;
    }
    let name = match cached_property_name(this, owner) {
        Ok(name) => name,
        Err(error) => return error,
    };
    let Some(class) = value::instance_class_value(instance) else {
        return cached_property_no_dict(instance, &name);
    };
    if !value::class_has_dict(class) {
        return cached_property_no_dict(instance, &name);
    }
    // The cache is the instance namespace: a hit is an ordinary instance
    // attribute, which is also why later reads never reach `__get__`.
    if let Some(cached) = value::instance_attr(instance, &name) {
        return cached;
    }
    let Some(func) = value::instance_attr(this, "func") else {
        return exc::raise_with_message(TYPE_ERROR, "cached_property instance has no 'func'");
    };
    let roots = heap::root_values(&[this, instance, func]);
    let computed = crate::core::builtins::call(func, 1, &instance);
    if !exc::pending() {
        let computed_roots = heap::root_values(&[computed]);
        value::instance_setattr(instance, name, computed);
        heap::release_roots(computed_roots);
    }
    heap::release_roots(roots);
    computed
}

/// CPython's error when the instance cannot hold the cache.
fn cached_property_no_dict(instance: i64, name: &str) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "No '__dict__' attribute on '{}' instance to cache '{}' property.",
            value::type_name_of(instance),
            name
        ),
    )
}

/// The attribute name of the descriptor on `owner`.
///
/// `__set_name__` records the name when it runs. Hydro's class namespace is
/// built and frozen by `class_new_*` without a creation hook, so the hook
/// never runs for a class statement; the first `__get__` therefore recovers
/// the name from the owner's frozen namespace: the entry whose value is this
/// very descriptor. That is the name `type.__new__` would have passed to
/// `__set_name__`, so the cache key and the double-assignment `TypeError` stay
/// CPython's. Only the namespace frozen at class creation is scanned —
/// assigning a descriptor to a class afterwards does not run `__set_name__` in
/// CPython either, and stays the "without calling __set_name__" `TypeError`
/// here. The resolved name is written back to `attrname`, so the scan happens
/// once per descriptor.
fn cached_property_name(this: i64, owner: i64) -> Result<String, i64> {
    if let Some(name) = value::instance_attr(this, "attrname").and_then(value::as_str) {
        return Ok(name.to_string());
    }
    let mut names: Vec<String> = Vec::new();
    for class in value::class_mro(owner) {
        let Some(state) = value::as_class(class) else {
            continue;
        };
        for (name, item) in &state.attrs {
            if *item == this && !names.iter().any(|existing| existing == name) {
                names.push(name.clone());
            }
        }
    }
    match names.len() {
        0 => Err(exc::raise_with_message(
            TYPE_ERROR,
            "Cannot use cached_property instance without calling __set_name__ on it.",
        )),
        1 => {
            let name = names.remove(0);
            let roots = heap::root_values(&[this]);
            value::instance_setattr(this, "attrname".to_string(), value::str_alloc(name.clone()));
            heap::release_roots(roots);
            Ok(name)
        }
        // CPython rejects the second `__set_name__` instead of guessing.
        _ => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Cannot assign the same cached_property to two different names ('{}' and '{}').",
                names[0], names[1]
            ),
        )),
    }
}

/// `cached_property.__set_name__(self, owner, name)`.
extern "C" fn cached_property_set_name_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, owner, name)`.
    let this = unsafe { *argv };
    let name = unsafe { *argv.add(2) };
    cached_property_set_name(this, name)
}

fn cached_property_set_name(this: i64, name: i64) -> i64 {
    let Some(name_text) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "cached_property attribute name must be a string, not {}",
                value::type_name(name)
            ),
        );
    };
    match value::instance_attr(this, "attrname").and_then(value::as_str) {
        None => {
            let roots = heap::root_values(&[this, name]);
            value::instance_setattr(this, "attrname".to_string(), name);
            heap::release_roots(roots);
            NONE
        }
        Some(existing) if existing == name_text => NONE,
        Some(existing) => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Cannot assign the same cached_property to two different names ('{existing}' and \
                 '{name_text}')."
            ),
        ),
    }
}

// -------------------------------------------------------------------------
// singledispatch / singledispatchmethod
// -------------------------------------------------------------------------

/// `self` plus the `(*args, **kwargs)` tail, as the native method binder lays
/// it out: the variadic positions arrive as a list and a dict.
fn variadic_parameters() -> Vec<value::ParamMeta> {
    vec![
        self_parameter(),
        value::ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: None,
        },
    ]
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

/// A positional parameter whose omitted value is `None`.
fn optional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: Some(NONE),
    }
}

/// The items of the list the binder materialised for a `*args` slot.
fn list_items(item: i64) -> Vec<i64> {
    value::as_list(item)
        .map(|items| items.to_vec())
        .unwrap_or_default()
}

/// The pairs of the dict the binder materialised for a `**kwargs` slot, in
/// insertion order.
fn dict_keywords(item: i64) -> Vec<(String, i64)> {
    value::as_dict(item)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(key, value)| {
                    value::as_str(*key).map(|name| (name.to_string(), *value))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `func.__name__`, or `fallback` when the callable does not expose one.
fn callable_name(func: i64, fallback: &str) -> String {
    let found = match read_attribute(func, "__name__") {
        AttributeRead::Found(item) => value::as_str(item).map(str::to_string),
        _ => {
            exc::clear();
            None
        }
    };
    found.unwrap_or_else(|| fallback.to_string())
}

/// The annotations a callable stores in `__annotations__`, in declaration
/// order. `None` covers both "no attribute" and an unusable payload.
fn function_annotations(function: i64) -> Option<Vec<(String, i64)>> {
    match read_attribute(function, "__annotations__") {
        AttributeRead::Found(annotations) => Some(
            value::as_dict(annotations)
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|(key, item)| {
                            value::as_str(*key).map(|name| (name.to_string(), *item))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        AttributeRead::Missing => {
            exc::clear();
            None
        }
        AttributeRead::Failed => None,
    }
}

/// The `registry` mapping of a dispatcher instance.
fn registry_of(dispatcher: i64) -> Option<i64> {
    let registry = value::instance_attr(dispatcher, "registry")?;
    value::as_dict(registry).map(|_| registry)
}

/// The class a registry key denotes: a class stays itself and a builtin type
/// spelling (`int`, `list`, …) resolves to the cached class `type()` reports.
fn dispatch_class(key: i64) -> i64 {
    value::normalize_class_base(key)
}

/// The registry keys a `register()` argument denotes: a class, a builtin type
/// spelling or a PEP 604 union of those.
///
/// The keys are kept exactly as supplied (CPython's registry is keyed by the
/// argument itself), so `registry[int]` still finds the entry even though the
/// runtime spells `int` as a builtin function value.
fn dispatch_keys(argument: i64) -> Result<Vec<i64>, ()> {
    if crate::modules::types::is_union(argument) {
        let Some(args) = value::instance_attr(argument, "__args__").and_then(value::as_tuple)
        else {
            return Err(());
        };
        let mut keys = Vec::with_capacity(args.len());
        for &member in args {
            if value::as_class(dispatch_class(member)).is_none() {
                return Err(());
            }
            keys.push(member);
        }
        return Ok(keys);
    }
    if argument == NONE || value::as_class(dispatch_class(argument)).is_none() {
        return Err(());
    }
    Ok(vec![argument])
}

/// Resolves a string annotation naming a builtin type.
fn builtin_type(name: &str) -> Option<i64> {
    match name {
        "object" => return Some(value::object_class()),
        "None" | "NoneType" => return Some(value::type_class(NONE)),
        _ => {}
    }
    let builtin = Builtin::from_name(name)?;
    let class = value::normalize_class_base(value::builtin_function_new(builtin));
    value::as_class(class).map(|_| class)
}

/// The registry keys a first-parameter annotation denotes. String annotations
/// are resolved through the builtin type names; every other annotation must
/// already be a class, a builtin type spelling or a union.
fn annotation_keys(annotation: i64) -> Option<Vec<i64>> {
    if let Some(name) = value::as_str(annotation) {
        return builtin_type(name).map(|class| vec![class]);
    }
    dispatch_keys(annotation).ok()
}

/// Inserts `function` under every key of `keys`, keeping the values reachable
/// while the registry may allocate.
fn register_keys(registry: i64, keys: &[i64], function: i64) -> i64 {
    let mut roots_source = Vec::with_capacity(keys.len() + 2);
    roots_source.push(registry);
    roots_source.push(function);
    roots_source.extend_from_slice(keys);
    let roots = heap::root_values(&roots_source);
    for &key in keys {
        crate::container::dict_set(registry, key, function);
    }
    heap::release_roots(roots);
    function
}

/// The decorator `register(cls)` returns: a partial of
/// [`register`]'s apply helper binding the dispatcher and the class.
fn register_decorator(dispatcher: i64, cls: i64) -> i64 {
    let apply = value::native_function_new("functools", "_singledispatch_register_apply", 3);
    let roots = heap::root_values(&[dispatcher, cls, apply]);
    let decorator = value::partial_new(apply, vec![dispatcher, cls]);
    heap::release_roots(roots);
    decorator
}

/// `register(cls, func=None)`: chooses between registration and the decorator
/// form, and falls back to the first-parameter annotation for a bare
/// `@register`.
fn register(dispatcher: i64, cls: i64, function: i64) -> i64 {
    match dispatch_keys(cls) {
        Ok(keys) => {
            if function == NONE {
                return register_decorator(dispatcher, cls);
            }
            let Some(registry) = registry_of(dispatcher) else {
                return exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    "'_singledispatch' object has no attribute 'registry'",
                );
            };
            register_keys(registry, &keys, function)
        }
        Err(()) => {
            if function != NONE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "Invalid first argument to `register()`. {} is not a class or union type.",
                        value::repr(cls)
                    ),
                );
            }
            register_annotated(dispatcher, cls)
        }
    }
}

/// The bare `@generic.register` form: the decorated function's first
/// annotation names the class to register it under.
fn register_annotated(dispatcher: i64, function: i64) -> i64 {
    let annotations = function_annotations(function);
    if exc::pending() {
        return NONE;
    }
    let Some((argument, annotation)) = annotations.and_then(|pairs| pairs.into_iter().next())
    else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Invalid first argument to `register()`: {}. Use either \
                 `@register(some_class)` or plain `@register` on an annotated function.",
                value::repr(function)
            ),
        );
    };
    let Some(keys) = annotation_keys(annotation) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Invalid annotation for '{}'. {} is not a class.",
                argument,
                value::repr(annotation)
            ),
        );
    };
    let Some(registry) = registry_of(dispatcher) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'_singledispatch' object has no attribute 'registry'",
        );
    };
    register_keys(registry, &keys, function)
}

/// Binds the single positional-or-keyword parameter of a module decorator
/// (`singledispatch(func)`, `total_ordering(cls)`) for the keyword-aware
/// module dispatcher. Returns `None` with a pending `TypeError` on any other
/// shape, so no argument is silently dropped.
pub(crate) fn single_argument(args: &[i64], keywords: &[(String, i64)], name: &str) -> Option<i64> {
    if args.len() > 1 {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("takes 1 argument ({} given)", args.len()),
        );
        return None;
    }
    let mut bound = args.first().copied();
    for (keyword, value) in keywords {
        if keyword != name {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("got an unexpected keyword argument '{keyword}'"),
            );
            return None;
        }
        if bound.is_some() {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("got multiple values for argument '{name}'"),
            );
            return None;
        }
        bound = Some(*value);
    }
    if bound.is_none() {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("missing 1 required positional argument: '{name}'"),
        );
    }
    bound
}

/// The cached `functools._singledispatch` dispatcher class.
///
/// The dispatcher is a plain object with a `__call__`, a `register`, a
/// `dispatch` and a `_clear_cache` method plus the `func`/`registry`
/// attributes CPython's decorator publishes.
fn singledispatch_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._singledispatch") {
        return cached;
    }
    let call = method_entry(
        "functools",
        "_singledispatch_call",
        singledispatch_call_entry,
        variadic_parameters(),
    );
    let register_method = method_entry(
        "functools",
        "_singledispatch_register",
        singledispatch_register_entry,
        vec![
            self_parameter(),
            positional_parameter("cls"),
            optional_parameter("func"),
        ],
    );
    let dispatch_method = method_entry(
        "functools",
        "_singledispatch_dispatch",
        singledispatch_dispatch_entry,
        vec![self_parameter(), positional_parameter("cls")],
    );
    let clear_cache = method_entry(
        "functools",
        "_singledispatch_clear_cache",
        singledispatch_clear_cache_entry,
        vec![self_parameter()],
    );
    let methods: Vec<(String, i64, MethodKind)> = vec![
        ("__call__".to_string(), call, MethodKind::Normal),
        ("register".to_string(), register_method, MethodKind::Normal),
        ("dispatch".to_string(), dispatch_method, MethodKind::Normal),
        ("_clear_cache".to_string(), clear_cache, MethodKind::Normal),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full("singledispatch".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set("functools._singledispatch", class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Copies the function metadata CPython's `update_wrapper` assigns onto the
/// dispatcher, and records the `__wrapped__` back-reference.
fn copy_callable_metadata(wrapper: i64, wrapped: i64) -> i64 {
    let roots = heap::root_values(&[wrapper, wrapped]);
    for name in [
        "__module__",
        "__name__",
        "__qualname__",
        "__doc__",
        "__annotations__",
    ] {
        match read_attribute(wrapped, name) {
            AttributeRead::Found(item) => {
                let item_roots = heap::root_values(&[item]);
                let written = write_attribute(wrapper, name, item);
                heap::release_roots(item_roots);
                if !written {
                    heap::release_roots(roots);
                    return NONE;
                }
            }
            // CPython skips an assigned attribute the wrapped callable does
            // not expose.
            AttributeRead::Missing => {
                exc::clear();
            }
            AttributeRead::Failed => {
                heap::release_roots(roots);
                return NONE;
            }
        }
    }
    let written = write_attribute(wrapper, "__wrapped__", wrapped);
    heap::release_roots(roots);
    if written {
        wrapper
    } else {
        NONE
    }
}

/// `functools.singledispatch(func)`: the decorator that turns `func` into the
/// default implementation of a generic function.
pub(crate) fn new_singledispatch(func: i64) -> i64 {
    let class = singledispatch_class();
    let roots = heap::root_values(&[func, class]);
    let instance = value::instance_new(class);
    let registry = value::dict_new(Vec::new());
    let inner = heap::root_values(&[instance, registry]);
    value::instance_setattr(instance, "func".to_string(), func);
    value::instance_setattr(instance, "registry".to_string(), registry);
    // CPython registers the decorated function for `object`, which is what
    // makes an unmatched argument fall back to it.
    crate::container::dict_set(registry, value::object_class(), func);
    let result = copy_callable_metadata(instance, func);
    heap::release_roots(inner);
    heap::release_roots(roots);
    result
}

/// The implementation `class` dispatches to (`registry.get(_find_impl(...))`).
///
/// The C3 linearization is consulted first; classes registered through
/// `ABCMeta.register` are not part of it, so `issubclass` semantics decide
/// those — with CPython's refusal to guess between two unrelated matches.
/// `instance` is the value being dispatched (used for the ABC check, which
/// accepts native type spellings); pass `NONE` when only the class is known.
fn dispatch_impl(class: i64, instance: i64, registry: i64) -> Option<i64> {
    let pairs: Vec<(i64, i64)> = value::as_dict(registry)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    for ancestor in value::class_mro(class) {
        if let Some((_, function)) = pairs
            .iter()
            .find(|(key, _)| dispatch_class(*key) == ancestor)
        {
            return Some(*function);
        }
    }
    let mut matched: Option<(i64, i64)> = None;
    for &(key, function) in &pairs {
        let candidate = dispatch_class(key);
        if value::as_class(candidate).is_none() || value::is_subclass_of(class, candidate) {
            continue;
        }
        let is_virtual = if instance != NONE {
            crate::modules::abc::is_virtual_instance(instance, key)
        } else {
            crate::modules::abc::is_virtual_subclass(class, candidate)
        };
        if !is_virtual {
            continue;
        }
        match matched {
            Some((matched_key, _)) => {
                if !value::is_subclass_of(matched_key, candidate)
                    && !value::is_subclass_of(candidate, matched_key)
                {
                    let message = format!(
                        "Ambiguous dispatch: {} or {}",
                        dispatch_type_text(matched_key),
                        dispatch_type_text(candidate)
                    );
                    exc::raise_with_message(RUNTIME_ERROR, &message);
                    return None;
                }
            }
            None => matched = Some((key, function)),
        }
    }
    if let Some((_, function)) = matched {
        return Some(function);
    }
    // Hydro's user classes do not list the native `object` class in their
    // linearization, whereas CPython's MRO always ends there. The default
    // implementation registered for `object` is therefore looked up directly.
    pairs
        .iter()
        .find(|(key, _)| dispatch_class(*key) == value::object_class())
        .map(|(_, function)| *function)
}

fn dispatch_type_text(class: i64) -> String {
    value::class_display_name(class)
        .map(str::to_string)
        .unwrap_or_else(|| value::repr(class))
}

/// `dispatcher(*args, **kwargs)`: dispatch on the first argument's class and
/// forward the whole call to the selected implementation.
fn dispatch_call(dispatcher: i64, args_value: i64, kwargs_value: i64) -> i64 {
    let roots = heap::root_values(&[dispatcher, args_value, kwargs_value]);
    let args = list_items(args_value);
    if args.is_empty() {
        let func = value::instance_attr(dispatcher, "func").unwrap_or(NONE);
        let name = callable_name(func, "singledispatch function");
        heap::release_roots(roots);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name} requires at least 1 positional argument"),
        );
    }
    let implementation = registry_of(dispatcher)
        .and_then(|registry| dispatch_impl(value::type_class(args[0]), args[0], registry));
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let Some(implementation) = implementation else {
        heap::release_roots(roots);
        return exc::raise_with_message(TYPE_ERROR, "'NoneType' object is not callable");
    };
    let keywords = dict_keywords(kwargs_value);
    let arg_roots = heap::root_values(&args);
    let result = call_with_keywords(implementation, &args, &keywords);
    heap::release_roots(arg_roots);
    heap::release_roots(roots);
    result
}

/// `dispatcher.dispatch(cls)`: the implementation `cls` would dispatch to.
fn dispatch_method(dispatcher: i64, cls: i64) -> i64 {
    let roots = heap::root_values(&[dispatcher, cls]);
    let Some(registry) = registry_of(dispatcher) else {
        heap::release_roots(roots);
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'_singledispatch' object has no attribute 'registry'",
        );
    };
    let class = dispatch_class(cls);
    if value::as_class(class).is_none() {
        heap::release_roots(roots);
        return exc::raise_with_message(TYPE_ERROR, "dispatch() argument must be a class");
    }
    let implementation = dispatch_impl(class, NONE, registry);
    let failure = match implementation {
        Some(_) => None,
        None if !exc::pending() => Some(format!(
            "Unable to resolve {}. Did you mean to call the register() method?",
            value::repr(class)
        )),
        None => None,
    };
    heap::release_roots(roots);
    match (implementation, failure) {
        (Some(implementation), _) => implementation,
        (None, Some(message)) => exc::raise_with_message(RUNTIME_ERROR, &message),
        (None, None) => NONE,
    }
}

extern "C" fn singledispatch_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, args_list, kwargs_dict)`.
    unsafe { dispatch_call(*argv, *argv.add(1), *argv.add(2)) }
}

extern "C" fn singledispatch_register_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, cls, func)`.
    unsafe { register(*argv, *argv.add(1), *argv.add(2)) }
}

extern "C" fn singledispatch_dispatch_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, cls)`.
    unsafe { dispatch_method(*argv, *argv.add(1)) }
}

extern "C" fn singledispatch_clear_cache_entry(_argv: *const i64) -> i64 {
    // Dispatch results are not cached, so there is nothing to invalidate.
    NONE
}

/// The cached `functools.singledispatchmethod` descriptor class.
pub(crate) fn singledispatchmethod_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools.singledispatchmethod") {
        return cached;
    }
    let init = method_entry(
        "functools",
        "_singledispatchmethod_init",
        singledispatchmethod_init_entry,
        vec![self_parameter(), positional_parameter("func")],
    );
    let register_method = method_entry(
        "functools",
        "_singledispatchmethod_register",
        singledispatchmethod_register_entry,
        vec![
            self_parameter(),
            positional_parameter("cls"),
            optional_parameter("method"),
        ],
    );
    let get = method_entry(
        "functools",
        "_singledispatchmethod_descriptor_get",
        singledispatchmethod_get_entry,
        vec![
            self_parameter(),
            positional_parameter("obj"),
            optional_parameter("cls"),
        ],
    );
    let is_abstract = method_entry(
        "functools",
        "_singledispatchmethod_isabstractmethod",
        singledispatchmethod_isabstractmethod_entry,
        vec![self_parameter()],
    );
    let repr = method_entry(
        "functools",
        "_singledispatchmethod_repr",
        singledispatchmethod_repr_entry,
        vec![self_parameter()],
    );
    let methods: Vec<(String, i64, MethodKind)> = vec![
        ("__init__".to_string(), init, MethodKind::Normal),
        ("register".to_string(), register_method, MethodKind::Normal),
        ("__get__".to_string(), get, MethodKind::Normal),
        (
            "__isabstractmethod__".to_string(),
            is_abstract,
            MethodKind::Property,
        ),
        ("__repr__".to_string(), repr, MethodKind::Normal),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full(
        "singledispatchmethod".to_string(),
        NONE,
        methods,
        Vec::new(),
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set("functools.singledispatchmethod", class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// CPython's `__init__` check: the wrapped object must be callable or a
/// descriptor.
fn is_callable_or_descriptor(item: i64) -> bool {
    if value::truthy(crate::core::builtins::callable(item)) {
        return true;
    }
    has_descriptor_get(item)
}

/// Stores `func` and its dispatcher on a `singledispatchmethod` descriptor.
fn initialize_singledispatchmethod(instance: i64, func: i64) -> i64 {
    if !is_callable_or_descriptor(func) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{} is not callable or a descriptor", value::repr(func)),
        );
    }
    let roots = heap::root_values(&[instance, func]);
    value::instance_setattr(instance, "func".to_string(), func);
    let dispatcher = new_singledispatch(func);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let inner = heap::root_values(&[dispatcher]);
    value::instance_setattr(instance, "dispatcher".to_string(), dispatcher);
    heap::release_roots(inner);
    heap::release_roots(roots);
    instance
}

/// `functools.singledispatchmethod(func)`.
pub(crate) fn new_singledispatchmethod(func: i64) -> i64 {
    let class = singledispatchmethod_class();
    let roots = heap::root_values(&[func, class]);
    let instance = value::instance_new(class);
    let result = initialize_singledispatchmethod(instance, func);
    heap::release_roots(roots);
    result
}

/// The dispatcher stored on a `singledispatchmethod` descriptor.
fn descriptor_dispatcher(descriptor: i64) -> Option<i64> {
    value::instance_attr(descriptor, "dispatcher")
}

/// `singledispatchmethod.register(cls, method=None)`.
fn singledispatchmethod_register(descriptor: i64, cls: i64, method: i64) -> i64 {
    let Some(dispatcher) = descriptor_dispatcher(descriptor) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'singledispatchmethod' object has no attribute 'dispatcher'",
        );
    };
    register(dispatcher, cls, method)
}

fn singledispatchmethod_name(func: i64) -> Option<String> {
    for name in ["__qualname__", "__name__"] {
        match read_attribute(func, name) {
            AttributeRead::Found(item) => {
                if let Some(text) = value::as_str(item) {
                    return Some(text.to_string());
                }
            }
            _ => {
                exc::clear();
            }
        }
    }
    None
}

fn singledispatchmethod_repr(descriptor: i64) -> i64 {
    let func = value::instance_attr(descriptor, "func").unwrap_or(NONE);
    let name = singledispatchmethod_name(func).unwrap_or_else(|| "?".to_string());
    value::str_alloc(format!("<single dispatch method descriptor {name}>"))
}

fn singledispatchmethod_isabstractmethod(descriptor: i64) -> i64 {
    let func = value::instance_attr(descriptor, "func").unwrap_or(NONE);
    if func == NONE {
        return value::FALSE;
    }
    match read_attribute(func, "__isabstractmethod__") {
        AttributeRead::Found(flag) => value::bool_value(value::truthy(flag)),
        _ => {
            exc::clear();
            value::FALSE
        }
    }
}

extern "C" fn singledispatchmethod_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, func)`.
    unsafe { initialize_singledispatchmethod(*argv, *argv.add(1)) }
}

extern "C" fn singledispatchmethod_register_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, cls, method)`.
    unsafe { singledispatchmethod_register(*argv, *argv.add(1), *argv.add(2)) }
}

extern "C" fn singledispatchmethod_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, obj, cls)`.
    unsafe { new_get(*argv, *argv.add(1), *argv.add(2)) }
}

extern "C" fn singledispatchmethod_isabstractmethod_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `self`.
    singledispatchmethod_isabstractmethod(unsafe { *argv })
}

extern "C" fn singledispatchmethod_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self`.
    singledispatchmethod_repr(unsafe { *argv })
}

// `_singledispatchmethod_get` call and metadata surface.

/// An attribute of the wrapped function, exposed by the wrapper (`__name__`,
/// `__qualname__`). A function without the attribute raises `AttributeError`,
/// like CPython's lazy `__getattr__`.
fn get_signature_attribute(wrapper: i64, name: &str) -> i64 {
    let function = value::instance_attr(wrapper, "_func").unwrap_or(NONE);
    if function != NONE {
        if let AttributeRead::Found(item) = read_attribute(function, name) {
            return item;
        }
        exc::clear();
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'_singledispatchmethod_get' object has no attribute '{name}'"),
    )
}

/// `_singledispatchmethod_get.__call__(self, *args, **kwargs)`: dispatch on
/// the first argument and bind the implementation to the receiver the
/// descriptor was read from.
fn get_call(wrapper: i64, args_value: i64, kwargs_value: i64) -> i64 {
    let roots = heap::root_values(&[wrapper, args_value, kwargs_value]);
    let args = list_items(args_value);
    if args.is_empty() {
        let func = value::instance_attr(wrapper, "_func").unwrap_or(NONE);
        let name = callable_name(func, "singledispatchmethod method");
        heap::release_roots(roots);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name} requires at least 1 positional argument"),
        );
    }
    let dispatcher = value::instance_attr(wrapper, "_dispatcher").unwrap_or(NONE);
    let dispatched = if dispatcher == NONE {
        None
    } else {
        registry_of(dispatcher)
            .and_then(|registry| dispatch_impl(value::type_class(args[0]), args[0], registry))
    };
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let implementation = match dispatched {
        Some(implementation) => implementation,
        // A wrapper built without a dispatcher (a bare descriptor) keeps
        // calling the stored function.
        None if dispatcher == NONE => value::instance_attr(wrapper, "_func").unwrap_or(NONE),
        None => {
            heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, "'NoneType' object is not callable");
        }
    };
    let receiver = value::instance_attr(wrapper, "_obj").unwrap_or(NONE);
    let keywords = dict_keywords(kwargs_value);
    let mut call_args: Vec<i64> = Vec::with_capacity(args.len() + 1);
    if receiver != NONE {
        call_args.push(receiver);
    }
    call_args.extend_from_slice(&args);
    let arg_roots = heap::root_values(&call_args);
    let result = call_with_keywords(implementation, &call_args, &keywords);
    heap::release_roots(arg_roots);
    heap::release_roots(roots);
    result
}

extern "C" fn get_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, args_list, kwargs_dict)`.
    unsafe { get_call(*argv, *argv.add(1), *argv.add(2)) }
}

extern "C" fn get_name_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `self`.
    get_signature_attribute(unsafe { *argv }, "__name__")
}

extern "C" fn get_qualname_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `self`.
    get_signature_attribute(unsafe { *argv }, "__qualname__")
}

extern "C" fn get_wrapped_entry(argv: *const i64) -> i64 {
    // SAFETY: the property binder passes `self`.
    value::instance_attr(unsafe { *argv }, "_func").unwrap_or(NONE)
}

// -------------------------------------------------------------------------
// total_ordering
// -------------------------------------------------------------------------

/// The comparison operations `total_ordering` recognises, most preferred
/// first. CPython picks `max(roots)`, and `"__lt__" > "__le__" > "__gt__" >
/// "__ge__"` as strings, so the preference is exactly this order.
const ORDERING_ROOTS: [&str; 4] = ["__lt__", "__le__", "__gt__", "__ge__"];

/// The methods `total_ordering` installs for one source operation, in
/// CPython's `_convert` table order.
fn ordering_conversions(root: &str) -> &'static [&'static str] {
    match root {
        "__lt__" => &["__gt__", "__le__", "__ge__"],
        "__le__" => &["__ge__", "__lt__", "__gt__"],
        "__gt__" => &["__lt__", "__ge__", "__le__"],
        "__ge__" => &["__le__", "__gt__", "__lt__"],
        _ => &[],
    }
}

/// Builds one conversion method: a partial of the internal
/// [`ordered_comparison`] trampoline binding the source operation and the
/// name the method is installed under. The call supplies `(self, other)`.
fn ordering_function(root: &str, target: &str) -> i64 {
    let compare = value::native_function_new("functools", "_total_ordering_compare", 4);
    let root_value = value::str_alloc(root.to_string());
    let target_value = value::str_alloc(target.to_string());
    let roots = heap::root_values(&[compare, root_value, target_value]);
    let function = value::partial_new(compare, vec![root_value, target_value]);
    heap::release_roots(roots);
    function
}

/// `_total_ordering_compare(root, target, self, other)`: the trampoline every
/// generated method calls after the partial supplied `root`/`target`.
fn ordering_compare(root: &str, target: &str, this: i64, other: i64) -> i64 {
    ordered_comparison(root, target, this, other)
}

/// `type(self).<root>(self, other)`: the conversion helpers call the
/// class-level operation explicitly, so an instance attribute cannot shadow
/// it.
fn class_comparison(this: i64, root: &str, other: i64) -> i64 {
    let class = value::instance_class_value(this).unwrap_or_else(|| value::type_class(this));
    match value::class_lookup(class, root) {
        Some(value::ClassEntry::Method(MethodKind::Property, _)) => {
            exc::raise_with_message(TYPE_ERROR, "'property' object is not callable")
        }
        Some(value::ClassEntry::Method(kind, function)) => {
            call_class_function(class, kind, function, root, this, other)
        }
        Some(value::ClassEntry::Attr(entry)) if value::as_function(entry).is_some() => {
            call_class_function(class, MethodKind::Normal, entry, root, this, other)
        }
        // A descriptor stored in the class namespace resolves through
        // `__get__(None, class)`, exactly like class attribute access.
        Some(value::ClassEntry::Attr(entry)) => {
            let callable = descriptor_protocol_get(entry, NONE, class).unwrap_or(entry);
            let args = [this, other];
            crate::core::builtins::call(callable, args.len(), args.as_ptr())
        }
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not callable",
                value::class_display_name(class).unwrap_or("object")
            ),
        ),
    }
}

/// Calls a comparison method resolved on `class` with `self`/`other` passed
/// explicitly, honouring the binding kind the way the attribute binder does.
fn call_class_function(
    class: i64,
    kind: MethodKind,
    function: i64,
    method: &str,
    this: i64,
    other: i64,
) -> i64 {
    if !value::function_signature(function).is_empty() && value::function_full_entry(function) != 0
    {
        let receiver = match kind {
            MethodKind::Classmethod => class,
            _ => this,
        };
        let normal = [other];
        let frame = [this, other];
        let args: &[i64] = match kind {
            MethodKind::Normal | MethodKind::Property => &normal,
            MethodKind::Classmethod | MethodKind::Staticmethod => &frame,
        };
        return crate::core::methods::call_user_method(
            receiver,
            class,
            kind,
            function,
            method,
            args,
            &[],
        );
    }
    let normal = [this, other];
    let bound = [class, this, other];
    let args = match kind {
        MethodKind::Classmethod => &bound[..],
        _ => &normal[..],
    };
    crate::core::builtins::call(function, args.len(), args.as_ptr())
}

/// `self == other` (`negated == false`) or `self != other` through the full
/// rich-comparison protocol.
fn ordering_equality(this: i64, other: i64, negated: bool) -> i64 {
    let result = crate::core::ops::binop(crate::core::ops::OP_EQ, this, other);
    if exc::pending() {
        return NONE;
    }
    let equal = value::truthy(result);
    value::bool_value(equal != negated)
}

/// One `_convert` helper: derives `target` from the source operation's
/// already-evaluated result.
fn ordered_comparison(root: &str, target: &str, this: i64, other: i64) -> i64 {
    let op_result = class_comparison(this, root, other);
    if exc::pending() {
        return NONE;
    }
    if op_result == value::NOT_IMPLEMENTED {
        return op_result;
    }
    let truth = value::truthy(op_result);
    match (root, target) {
        // `a > b` from `a < b`: `not (a < b) and a != b`.
        ("__lt__", "__gt__") | ("__gt__", "__lt__") => {
            if truth {
                return value::FALSE;
            }
            ordering_equality(this, other, true)
        }
        // `a < b` from `a <= b`: `(a <= b) and a != b`.
        ("__le__", "__lt__") | ("__ge__", "__gt__") => {
            if !truth {
                return op_result;
            }
            ordering_equality(this, other, true)
        }
        // `a <= b` from `a < b`: `(a < b) or a == b`.
        ("__lt__", "__le__") | ("__gt__", "__ge__") => {
            if truth {
                return op_result;
            }
            ordering_equality(this, other, false)
        }
        // `a >= b` from `a <= b`: `not (a <= b) or a == b`.
        ("__le__", "__ge__") | ("__ge__", "__le__") => {
            if !truth {
                return value::TRUE;
            }
            ordering_equality(this, other, false)
        }
        // The remaining conversions are `not (source)`: `a >= b` from
        // `a < b`, `a > b` from `a <= b`, `a <= b` from `a > b` and
        // `a < b` from `a >= b`.
        _ => value::bool_value(!truth),
    }
}

/// `functools.total_ordering(cls)`: installs the ordering methods `cls` does
/// not define, deriving them from the most preferred one it does.
pub(crate) fn total_ordering(class: i64) -> i64 {
    if value::as_class(class).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "total_ordering() argument must be a class, not '{}'",
                value::type_name(class)
            ),
        );
    }
    let mut defined: Vec<&'static str> = Vec::with_capacity(ORDERING_ROOTS.len());
    for op in ORDERING_ROOTS {
        // CPython compares the class attribute with `object`'s: the inherited
        // default slots do not count as "defined", or every class would look
        // fully ordered and no derived method would be installed.
        if value::class_lookup_owner(class, op).is_some_and(|owner| !value::is_object_class(owner))
        {
            defined.push(op);
        }
    }
    let Some(&root) = defined.first() else {
        return exc::raise_with_message(
            VALUE_ERROR,
            "must define at least one ordering operation: < > <= >=",
        );
    };
    let roots = heap::root_values(&[class]);
    for &target in ordering_conversions(root) {
        if defined.contains(&target) {
            continue;
        }
        let function = ordering_function(root, target);
        let function_roots = heap::root_values(&[function]);
        let written = value::class_set_attr(class, target.to_string(), function);
        heap::release_roots(function_roots);
        if !written {
            let message = format!(
                "cannot set '{}' attribute of '{}'",
                target,
                value::type_name(class)
            );
            heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, &message);
        }
    }
    heap::release_roots(roots);
    class
}

// -------------------------------------------------------------------------
// lru_cache / cache
// -------------------------------------------------------------------------

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};

/// Hidden instance attribute holding a wrapper's native cache state. The
/// leading NUL keeps the name out of every identifier a program can write.
const LRU_STATE_ATTR: &str = "\u{0}lru_cache_state";
/// Sentinel for "no node" in the intrusive LRU list.
const LRU_EMPTY: usize = usize::MAX;
/// Packed dict values hold a 28-bit cache generation above a 32-bit node id,
/// so an entry recovered from a pre-`cache_clear` dict cannot alias a node
/// reused by the new cache generation. The packed value stays inside the
/// tagged immediate integer range.
const LRU_GEN_MASK: u64 = (1 << 28) - 1;

fn lru_node_value(generation: u32, index: usize) -> i64 {
    let packed = (((generation as u64) & LRU_GEN_MASK) << 32)
        | ((index as u64 + 1) & 0xFFFF_FFFF);
    crate::core::ops::int_result(packed as i64)
}

fn lru_node_index(stored_value: i64, generation: u32) -> Option<usize> {
    let packed = u64::try_from(value::as_integer(stored_value)?).ok()?;
    if (packed >> 32) & LRU_GEN_MASK != (generation as u64) & LRU_GEN_MASK {
        return None;
    }
    let id = (packed & 0xFFFF_FFFF) as usize;
    if id == 0 {
        None
    } else {
        Some(id - 1)
    }
}

/// Fast cached `functools._lru_cache_wrapper` class pointer, keyed by heap
/// generation (the same invalidation scheme as `collections.deque`).
static LRU_CLASS_GEN: AtomicU64 = AtomicU64::new(u64::MAX);
static LRU_CLASS_PTR: AtomicI64 = AtomicI64::new(0);

/// One entry in the cache's intrusive LRU list. The key/value edges are
/// traced by the collector and cleared when the node is evicted or the cache
/// is cleared.
pub(crate) struct LruNode {
    pub(crate) key: i64,
    pub(crate) value: i64,
    /// Key hash computed once by the wrapper invocation that inserted the
    /// node; reused for dict lookup and eviction deletion.
    pub(crate) hash: u64,
    pub(crate) prev: usize,
    pub(crate) next: usize,
    pub(crate) live: bool,
    /// Private hash under which the node was entered in the side index.
    pub(crate) index_hash: u64,
}

/// Private side index over the LRU nodes for the exact fast-type argument
/// shapes (`int`/`str`, no kwargs, untyped): an open-addressing table that is
/// at most half full and stops growing at `LRU_INDEX_MAX` slots. Slots store
/// only the private key hash and a node id; nodes remain the authoritative
/// key/value store (and are the only GC-traced key edges).
const LRU_INDEX_MIN: usize = 64;
const LRU_INDEX_MAX: usize = 1 << 20;
const LRU_FAST_MAX_ARGS: usize = 4;
const LRU_INDEX_EMPTY: u32 = u32::MAX;
const LRU_INDEX_TOMBSTONE: u32 = u32::MAX - 1;

#[derive(Clone, Copy)]
pub(crate) struct LruIndexSlot {
    hash: u64,
    node: u32,
}

const LRU_INDEX_EMPTY_SLOT: LruIndexSlot = LruIndexSlot {
    hash: 0,
    node: LRU_INDEX_EMPTY,
};

/// Native payload of a `_lru_cache_wrapper`. The Hydro dict maps each cache
/// key to a 1-based node id (a tagged integer); nodes hold the cached value
/// and the O(1) doubly linked LRU order. Keeping the hash lookup in a Hydro
/// dict preserves Python `__hash__`/`__eq__` semantics while the linked list
/// removes the old O(n) touch-order scan. The side index is a private
/// cache over the fast-type key shapes: every hit is validated against the
/// live node's key before returning its value.
pub(crate) struct LruCacheState {
    pub(crate) cache: i64,
    pub(crate) wrapped: i64,
    pub(crate) maxsize: Option<i64>,
    pub(crate) typed: bool,
    pub(crate) hits: i64,
    pub(crate) misses: i64,
    pub(crate) head: usize,
    pub(crate) tail: usize,
    pub(crate) nodes: Vec<LruNode>,
    pub(crate) free: Vec<usize>,
    pub(crate) live_len: usize,
    /// Bumped by `cache_clear`; packed node ids carry it so stale entries in
    /// a dict being replaced cannot hit nodes of the new generation.
    pub(crate) generation: u32,
    /// Untagged heap address of the owning wrapper instance, used to validate
    /// thread-local wrapper -> state handle caches across reuse.
    pub(crate) owner: usize,
    /// Side index; empty until the first insertion, else a power of two long.
    pub(crate) index: Vec<LruIndexSlot>,
    /// Index slots that are not empty, removed entries included.
    pub(crate) index_used: usize,
}

pub(crate) fn clear_lru_cache() {
    LRU_CLASS_PTR.store(0, AtomicOrdering::Relaxed);
    LRU_CLASS_GEN.store(u64::MAX, AtomicOrdering::Release);
}

/// Thread-local direct-mapped cache from wrapper instance handle to its
/// hidden state handle. Only consulted in local (single-threaded) heap mode;
/// shared mode keeps the attribute lookup so no unrooted raw handle crosses
/// threads. Each validation call still checks the state object and its
/// owner identity, so a freed or reused entry can never be trusted.
const LRU_TLS_WAYS: usize = 16;

#[derive(Clone, Copy)]
struct LruTlsEntry {
    generation: u64,
    instance: i64,
    state: i64,
}

struct LruTlsCache {
    entries: [LruTlsEntry; LRU_TLS_WAYS],
}

thread_local! {
    static LRU_TLS_CACHE: std::cell::RefCell<LruTlsCache> = const {
        std::cell::RefCell::new(LruTlsCache {
            entries: [LruTlsEntry {
                generation: u64::MAX,
                instance: 0,
                state: 0,
            }; LRU_TLS_WAYS],
        })
    };
}

#[inline]
fn lru_tls_slot(instance: i64) -> usize {
    let raw = (instance & !value::TAG_MASK) as u64;
    let mixed = raw.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 32) as usize) & (LRU_TLS_WAYS - 1)
}

#[inline]
fn lru_tls_get(instance: i64) -> Option<i64> {
    let generation = heap::generation();
    let slot = lru_tls_slot(instance);
    LRU_TLS_CACHE.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.entries[slot];
        (entry.state != 0 && entry.generation == generation && entry.instance == instance)
            .then_some(entry.state)
    })
}

#[inline]
fn lru_tls_put(instance: i64, state: i64) {
    let generation = heap::generation();
    let slot = lru_tls_slot(instance);
    LRU_TLS_CACHE.with(|cache| {
        cache.borrow_mut().entries[slot] = LruTlsEntry {
            generation,
            instance,
            state,
        };
    });
}

/// Resolves and validates a wrapper's state handle. Local mode tries the
/// thread-local handle cache first and validates the state object and its
/// owner identity under the state guard; a stale or foreign entry falls back
/// to the hidden attribute and refreshes the cache.
#[inline]
fn lru_state_guard(instance: i64) -> Option<(i64, value::ContainerGuard<LruCacheState>)> {
    let local = !crate::heap::shared_mode();
    let owner = (instance & !value::TAG_MASK) as usize;
    if local {
        if let Some(handle) = lru_tls_get(instance) {
            if let Some(state) = value::lru_cache_state_mut(handle) {
                if state.owner == owner {
                    return Some((handle, state));
                }
            }
        }
    }
    let handle = value::instance_attr(instance, LRU_STATE_ATTR)?;
    let state = value::lru_cache_state_mut(handle)?;
    if state.owner != owner {
        return None;
    }
    if local {
        lru_tls_put(instance, handle);
    }
    Some((handle, state))
}

/// Private hash for the side index. It need not match Python's hash: every
/// side-index candidate is re-validated against the live node's key, and
/// misses still use the authoritative cache dict.
#[inline]
fn lru_fast_int_hash(value: i64) -> u64 {
    ((value as u64) ^ 0x51ed_270b_9e37_79b9).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[inline]
fn lru_fast_mix(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

fn lru_fast_str_hash(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        h ^= u64::from_le_bytes(*chunk);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    for &byte in remainder {
        h ^= byte as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    lru_fast_mix(h)
}

#[inline]
fn lru_fast_arg_hash(arg: i64) -> Option<u64> {
    if value::is_int(arg) {
        return Some(lru_fast_int_hash(arg));
    }
    value::plain_str_data(arg).map(|text| lru_fast_str_hash(text.as_str()))
}

#[inline]
fn lru_fast_args_hash(args: &[i64]) -> Option<u64> {
    if args.is_empty() || args.len() > LRU_FAST_MAX_ARGS {
        return None;
    }
    let mut h: u64 = 0x243f_6a88_85a3_08d3 ^ (args.len() as u64);
    for &arg in args {
        let item = lru_fast_arg_hash(arg)?;
        h ^= item;
        h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    Some(lru_fast_mix(h))
}

#[inline]
fn lru_fast_arg_eq(node_arg: i64, arg: i64) -> bool {
    if node_arg == arg {
        return true;
    }
    if value::is_int(arg) {
        return value::is_int(node_arg);
    }
    if let Some(arg_text) = value::plain_str_data(arg) {
        return value::plain_str_data(node_arg)
            .is_some_and(|node_text| arg_text.as_str() == node_text.as_str());
    }
    false
}

/// Whether `key` has exactly the untyped, keyword-free argument layout for
/// all-fast-type `args`: a direct key for one argument, or a tuple of the
/// arguments for several. Elements must be exact `int`/`str` values, so the
/// comparison equals Python tuple equality without user `__eq__`.
#[inline]
fn lru_fast_node_matches(key: i64, args: &[i64]) -> bool {
    if args.len() == 1 {
        return lru_fast_arg_eq(key, args[0]);
    }
    value::as_tuple(key).is_some_and(|items| {
        items.len() == args.len()
            && items
                .iter()
                .zip(args.iter())
                .all(|(&node_arg, &arg)| lru_fast_arg_eq(node_arg, arg))
    })
}

/// First slot probed for `hash` in a side index of `mask + 1` slots.
#[inline]
fn lru_index_slot(hash: u64, mask: usize) -> usize {
    (hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & mask
}

#[inline]
fn lru_index_lookup(state: &LruCacheState, hash: u64, args: &[i64]) -> Option<usize> {
    let mask = state.index.len().checked_sub(1)?;
    let mut slot = lru_index_slot(hash, mask);
    loop {
        let entry = state.index[slot];
        if entry.node == LRU_INDEX_EMPTY {
            return None;
        }
        if entry.node != LRU_INDEX_TOMBSTONE && entry.hash == hash {
            let index = entry.node as usize;
            if let Some(node) = state.nodes.get(index) {
                if node.live && lru_fast_node_matches(node.key, args) {
                    return Some(index);
                }
            }
        }
        slot = (slot + 1) & mask;
    }
}

/// Enters the live node `node_index` for `args`; a node that the index already
/// holds stays where it is.
fn lru_index_insert(state: &mut LruCacheState, hash: u64, node_index: usize, args: &[i64]) {
    if node_index >= LRU_INDEX_TOMBSTONE as usize
        || !state
            .nodes
            .get(node_index)
            .is_some_and(|node| node.live && lru_fast_node_matches(node.key, args))
    {
        return;
    }
    if (state.index_used + 1) * 2 > state.index.len() && !lru_index_rebuild(state) {
        return;
    }
    let mask = state.index.len() - 1;
    let mut slot = lru_index_slot(hash, mask);
    loop {
        let entry = state.index[slot];
        if entry.node == LRU_INDEX_EMPTY {
            state.index[slot] = LruIndexSlot {
                hash,
                node: node_index as u32,
            };
            state.index_used += 1;
            state.nodes[node_index].index_hash = hash;
            return;
        }
        if entry.node as usize == node_index {
            return;
        }
        slot = (slot + 1) & mask;
    }
}

/// Drops the removed entries and leaves the index at most a quarter full.
/// Returns `false` when it would outgrow [`LRU_INDEX_MAX`]; the cache dict
/// still answers for every node that is not in the index.
fn lru_index_rebuild(state: &mut LruCacheState) -> bool {
    let entries: Vec<LruIndexSlot> = state
        .index
        .iter()
        .copied()
        .filter(|entry| entry.node < LRU_INDEX_TOMBSTONE)
        .collect();
    let size = ((entries.len() + 1) * 4)
        .next_power_of_two()
        .max(LRU_INDEX_MIN);
    if size > LRU_INDEX_MAX {
        return false;
    }
    state.index.clear();
    state.index.resize(size, LRU_INDEX_EMPTY_SLOT);
    state.index_used = entries.len();
    for entry in entries {
        let mut slot = lru_index_slot(entry.hash, size - 1);
        while state.index[slot].node != LRU_INDEX_EMPTY {
            slot = (slot + 1) & (size - 1);
        }
        state.index[slot] = entry;
    }
    true
}

/// Removes `node_index` from the index if it is there.
fn lru_index_remove(state: &mut LruCacheState, node_index: usize) {
    let (Some(mask), Some(node)) = (
        state.index.len().checked_sub(1),
        state.nodes.get(node_index),
    ) else {
        return;
    };
    let mut slot = lru_index_slot(node.index_hash, mask);
    while state.index[slot].node != LRU_INDEX_EMPTY {
        if state.index[slot].node as usize == node_index {
            state.index[slot].node = LRU_INDEX_TOMBSTONE;
            return;
        }
        slot = (slot + 1) & mask;
    }
}

fn lru_index_clear(state: &mut LruCacheState) {
    state.index.fill(LRU_INDEX_EMPTY_SLOT);
    state.index_used = 0;
}

fn lru_cached_class() -> Option<i64> {
    let generation = heap::generation();
    if LRU_CLASS_GEN.load(AtomicOrdering::Acquire) == generation {
        let class = LRU_CLASS_PTR.load(AtomicOrdering::Acquire);
        return (class != 0).then_some(class);
    }
    // Once per generation, probe the registry. `lru_wrapper_class` publishes
    // a newly materialized class directly, so an absent cache entry here does
    // not stay negative for the rest of the generation.
    let class =
        crate::core::globals::registry_get("functools._lru_cache_wrapper").unwrap_or(0);
    LRU_CLASS_PTR.store(class, AtomicOrdering::Relaxed);
    LRU_CLASS_GEN.store(heap::generation(), AtomicOrdering::Release);
    (class != 0).then_some(class)
}

fn lru_exact_class(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    lru_cached_class().is_some_and(|cached| class == cached)
}

/// Fast dispatch for `_lru_cache_wrapper` calls from `builtins::call`.
pub(crate) fn lru_try_call(obj: i64, argc: usize, argv: *const i64) -> Option<i64> {
    if !lru_exact_class(obj) {
        return None;
    }
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return None;
    }
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: caller contract; the buffer was validated above.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    Some(lru_call_impl(obj, args, &[]))
}

/// Keyword-aware fast dispatch for `_lru_cache_wrapper` calls from
/// `builtins::call_kw`.
pub(crate) fn lru_try_call_kw(
    obj: i64,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> Option<i64> {
    if !lru_exact_class(obj) {
        return None;
    }
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return None;
    }
    if kwargc > 0
        && (kw_argv.is_null()
            || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>()))
    {
        return None;
    }
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: caller contract; the buffer was validated above.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let mut keywords: Vec<LruKeyword> = Vec::with_capacity(kwargc);
    if kwargc > 0 {
        // SAFETY: validated above; each keyword occupies two tagged values.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        for pair in pairs.as_chunks::<2>().0 {
            value::as_str(pair[0])?;
            keywords.push(LruKeyword {
                name_value: pair[0],
                value: pair[1],
            });
        }
    }
    Some(lru_call_impl(obj, args, &keywords))
}

/// A keyword pair whose name is already a Hydro `str` value, so key building
/// and forwarding never allocate replacement names on the hit path.
struct LruKeyword {
    name_value: i64,
    value: i64,
}

/// The stable marker separating positional arguments from keyword pairs in a
/// cache key, like CPython's module-level `_kwd_mark` object.
fn lru_kwd_mark() -> i64 {
    let key = "functools._lru_kwd_mark";
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    let mark = value::instance_new(value::object_class());
    heap::push_scoped_root(mark);
    crate::core::globals::registry_set(key, mark);
    mark
}

/// CPython's `_make_key` fast-type test: exact `int` or exact `str`.
fn lru_direct_key(v: i64) -> bool {
    value::is_int(v) || value::is_bigint(v) || value::plain_str_data(v).is_some()
}

/// Builds the general (non-single-fasttype) tuple key exactly like CPython:
/// positional arguments, keyword marker plus name/value pairs, then typed
/// markers for the arguments followed by the keyword values.
fn lru_key_general(typed: bool, args: &[i64], keywords: &[LruKeyword]) -> i64 {
    let root_mark = heap::root_values(&[]);
    let capacity = args.len()
        + if keywords.is_empty() {
            0
        } else {
            1 + keywords.len() * 2
        }
        + if typed {
            args.len() + keywords.len()
        } else {
            0
        };
    let mut items: Vec<i64> = Vec::with_capacity(capacity);
    items.extend_from_slice(args);
    if !keywords.is_empty() {
        let mark = lru_kwd_mark();
        heap::push_scoped_root(mark);
        items.push(mark);
        for keyword in keywords {
            items.push(keyword.name_value);
            items.push(keyword.value);
        }
    }
    if typed {
        for &item in args {
            let marker = value::type_class(item);
            heap::push_scoped_root(marker);
            items.push(marker);
        }
        if !keywords.is_empty() {
            for keyword in keywords {
                let marker = value::type_class(keyword.value);
                heap::push_scoped_root(marker);
                items.push(marker);
            }
        }
    }
    let key = value::tuple_new(items);
    heap::release_roots(root_mark);
    key
}

fn lru_unlink(state: &mut LruCacheState, index: usize) {
    let (prev, next) = {
        let node = &state.nodes[index];
        (node.prev, node.next)
    };
    if prev == LRU_EMPTY {
        state.head = next;
    } else {
        state.nodes[prev].next = next;
    }
    if next == LRU_EMPTY {
        state.tail = prev;
    } else {
        state.nodes[next].prev = prev;
    }
    let node = &mut state.nodes[index];
    node.prev = LRU_EMPTY;
    node.next = LRU_EMPTY;
}

fn lru_push_front(state: &mut LruCacheState, index: usize) {
    let old_head = state.head;
    let node = &mut state.nodes[index];
    node.prev = LRU_EMPTY;
    node.next = old_head;
    if old_head == LRU_EMPTY {
        state.tail = index;
    } else {
        state.nodes[old_head].prev = index;
    }
    state.head = index;
}

fn lru_touch(state: &mut LruCacheState, index: usize) {
    if state.head == index {
        return;
    }
    lru_unlink(state, index);
    lru_push_front(state, index);
}

/// Undoes a reserved node after a failed dictionary publish, unless a
/// reentrant `cache_clear` already reset the cache generation.
fn lru_rollback_node(handle: i64, index: usize, generation: u32) {
    let Some(mut state) = value::lru_cache_state_mut(handle) else {
        return;
    };
    if state.generation != generation || index >= state.nodes.len() || !state.nodes[index].live {
        return;
    }
    lru_unlink(&mut state, index);
    let node = &mut state.nodes[index];
    node.key = NONE;
    node.value = NONE;
    node.hash = 0;
    node.prev = LRU_EMPTY;
    node.next = LRU_EMPTY;
    node.live = false;
    state.free.push(index);
    state.live_len = state.live_len.saturating_sub(1);
    lru_index_remove(&mut state, index);
}

fn call_wrapped_lru(wrapped: i64, args: &[i64], keywords: &[LruKeyword]) -> i64 {
    if keywords.is_empty() {
        return crate::core::builtins::call(wrapped, args.len(), args.as_ptr());
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for keyword in keywords {
        pairs.push(keyword.name_value);
        pairs.push(keyword.value);
    }
    crate::core::builtins::call_kw(
        wrapped,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    )
}

fn lru_call_impl(instance: i64, args: &[i64], keywords: &[LruKeyword]) -> i64 {
    let Some((handle, mut state_guard)) = lru_state_guard(instance) else {
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no wrapped function");
    };
    let (wrapped, cache, typed, maxsize) = {
        let state = &*state_guard;
        (state.wrapped, state.cache, state.typed, state.maxsize)
    };
    if wrapped == NONE {
        drop(state_guard);
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no wrapped function");
    }
    // `maxsize=0` never builds a key, hashes, or touches the cache: it is
    // CPython's pure pass-through wrapper plus a miss counter. Unhashable
    // arguments are accepted and user `__hash__` is never called. Count the
    // miss under the guard we already hold, then root everything before the
    // wrapped call can allocate or run user code.
    if maxsize == Some(0) {
        state_guard.misses = state_guard.misses.wrapping_add(1);
        drop(state_guard);
        let root_mark = heap::root_values(&[instance, wrapped, cache]);
        for &argument in args {
            heap::push_scoped_root(argument);
        }
        for keyword in keywords {
            heap::push_scoped_root(keyword.name_value);
            heap::push_scoped_root(keyword.value);
        }
        let result = call_wrapped_lru(wrapped, args, keywords);
        heap::release_roots(root_mark);
        return if exc::pending() { NONE } else { result };
    }
    // Fast path: exact `int`/`str` argument layouts without kwargs or typed
    // markers. A side hit performs no allocation, no root push, no Python
    // hash/eq and no dict probe; every candidate is validated against the
    // live node's key under the state guard.
    let fast_hash = if !typed && keywords.is_empty() {
        lru_fast_args_hash(args)
    } else {
        None
    };
    if let Some(hash) = fast_hash {
        if let Some(index) = lru_index_lookup(&state_guard, hash, args) {
            let value = state_guard.nodes[index].value;
            state_guard.hits = state_guard.hits.wrapping_add(1);
            if maxsize.is_some() {
                lru_touch(&mut state_guard, index);
            }
            drop(state_guard);
            return value;
        }
    }
    // Slow path: release the guard before any allocation/user code, then root
    // every temporary that outlives a Python call.
    drop(state_guard);
    let root_mark = heap::root_values(&[instance, wrapped, cache]);
    for &argument in args {
        heap::push_scoped_root(argument);
    }
    for keyword in keywords {
        heap::push_scoped_root(keyword.name_value);
        heap::push_scoped_root(keyword.value);
    }
    let direct_key = !typed && keywords.is_empty() && args.len() == 1 && lru_direct_key(args[0]);
    let key = if direct_key {
        args[0]
    } else {
        lru_key_general(typed, args, keywords)
    };
    heap::push_scoped_root(key);
    if let Some(name) = crate::container::unhashable_name(key) {
        let message = crate::container::unhashable_message(name);
        let raised = exc::raise_with_message(TYPE_ERROR, &message);
        heap::release_roots(root_mark);
        return raised;
    }
    // Hash once per wrapper invocation, like CPython's `_lru_cache_wrapper`
    // known-hash paths: lookup, insertion and eviction all reuse this value.
    let key_hash = crate::container::key_hash(key);
    if exc::pending() {
        heap::release_roots(root_mark);
        return NONE;
    }
    // Lookup outside every guard: dictionary equality may run user code.
    // Read the raw indexed payload: `DictData::find_hashed_key` skips
    // tombstones through its table, so a hit never triggers the reader-side
    // compaction. The dict entry maps key to the current packed node id.
    let found = match value::dict_data(cache) {
        Some(data) => data
            .find_hashed_key(key_hash, key)
            .and_then(|position| data.entries().get(position).copied()),
        None => None,
    };
    if exc::pending() {
        heap::release_roots(root_mark);
        return NONE;
    }
    if let Some((_stored_key, stored_value)) = found {
        let hit = value::lru_cache_state_mut(handle).and_then(|mut state| {
            let index = lru_node_index(stored_value, state.generation)?;
            if index >= state.nodes.len() || !state.nodes[index].live {
                return None;
            }
            let value = state.nodes[index].value;
            state.hits = state.hits.wrapping_add(1);
            if maxsize.is_some() {
                lru_touch(&mut state, index);
            }
            Some(value)
        });
        if let Some(value) = hit {
            heap::release_roots(root_mark);
            return value;
        }
    }
    // Miss: bump the miss counter, then call the wrapped callable outside
    // every state guard so it may re-enter the wrapper freely.
    {
        let Some(mut state) = value::lru_cache_state_mut(handle) else {
            heap::release_roots(root_mark);
            return exc::raise_with_message(
                RUNTIME_ERROR,
                "lru_cache wrapper has no wrapped function",
            );
        };
        state.misses = state.misses.wrapping_add(1);
    }
    let result = call_wrapped_lru(wrapped, args, keywords);
    if exc::pending() {
        heap::release_roots(root_mark);
        return NONE;
    }
    heap::push_scoped_root(result);
    // Re-check the live cache before reserving a node: a recursive call made
    // while the wrapped function ran may already have inserted this key. An
    // existing live node is updated in place (no second node, no size bump).
    let current_cache = match value::lru_cache_state_mut(handle) {
        Some(state) => state.cache,
        None => {
            heap::release_roots(root_mark);
            return result;
        }
    };
    heap::push_scoped_root(current_cache);
    let existing = match value::dict_data(current_cache) {
        Some(data) => data
            .find_hashed_key(key_hash, key)
            .and_then(|position| data.entries().get(position).copied()),
        None => None,
    };
    if exc::pending() {
        heap::release_roots(root_mark);
        return NONE;
    }
    if let Some((_stored_key, stored_value)) = existing {
        let updated = value::lru_cache_state_mut(handle).is_some_and(|mut state| {
            let Some(index) = lru_node_index(stored_value, state.generation) else {
                return false;
            };
            if index >= state.nodes.len() || !state.nodes[index].live {
                return false;
            }
            state.nodes[index].value = result;
            state.nodes[index].hash = key_hash;
            heap::write_barrier_edge(handle, result);
            if maxsize.is_some() {
                lru_touch(&mut state, index);
            }
            if let Some(hash) = fast_hash {
                lru_index_insert(&mut state, hash, index, args);
            }
            true
        });
        if updated {
            heap::release_roots(root_mark);
            return result;
        }
    }
    // Reserve and link the node (publishing its key/value edges) BEFORE the
    // dict entry becomes visible; a concurrent reader that sees the old or
    // absent entry either misses or validates the node under the state guard.
    let (node_index, generation, insert_cache) = {
        let Some(mut state) = value::lru_cache_state_mut(handle) else {
            heap::release_roots(root_mark);
            return result;
        };
        let generation = state.generation;
        // Re-read the live cache dict: a reentrant `cache_clear` during the
        // re-check's equality probes may have swapped in a new dict.
        let insert_cache = state.cache;
        let index = match state.free.pop() {
            Some(index) if index < state.nodes.len() => {
                let node = &mut state.nodes[index];
                node.key = key;
                node.value = result;
                node.hash = key_hash;
                node.prev = LRU_EMPTY;
                node.next = LRU_EMPTY;
                node.live = true;
                index
            }
            _ => {
                let index = state.nodes.len();
                state.nodes.push(LruNode {
                    key,
                    value: result,
                    hash: key_hash,
                    prev: LRU_EMPTY,
                    next: LRU_EMPTY,
                    live: true,
                    index_hash: 0,
                });
                index
            }
        };
        lru_push_front(&mut state, index);
        state.live_len += 1;
        heap::write_barrier_edge(handle, key);
        heap::write_barrier_edge(handle, result);
        (index, generation, insert_cache)
    };
    heap::push_scoped_root(insert_cache);
    let node_value = lru_node_value(generation, node_index);
    heap::push_scoped_root(node_value);
    let mut published = false;
    if let Some(mut pairs) = value::dict_pairs_mut(insert_cache) {
        let is_new = pairs.set_hashed(key_hash, key, node_value);
        if !exc::pending() {
            if is_new {
                heap::write_barrier_edge(insert_cache, key);
            }
            heap::write_barrier_edge(insert_cache, node_value);
            published = true;
        }
    }
    if exc::pending() {
        lru_rollback_node(handle, node_index, generation);
        heap::release_roots(root_mark);
        return NONE;
    }
    if !published {
        lru_rollback_node(handle, node_index, generation);
        let raised = exc::raise_with_message(RUNTIME_ERROR, "lru_cache cache is not a dict");
        heap::release_roots(root_mark);
        return raised;
    }
    let mut evicted: Vec<(i64, u64)> = Vec::new();
    {
        let Some(mut state) = value::lru_cache_state_mut(handle) else {
            heap::release_roots(root_mark);
            return result;
        };
        // A reentrant `cache_clear` during the dict publish reset the state;
        // the old dict entry is unreachable from the swapped cache.
        if state.generation != generation
            || node_index >= state.nodes.len()
            || !state.nodes[node_index].live
        {
            heap::release_roots(root_mark);
            return result;
        }
        if let Some(limit) = maxsize {
            while state.live_len as i64 > limit {
                let tail = state.tail;
                if tail == LRU_EMPTY {
                    break;
                }
                let old_key = state.nodes[tail].key;
                let old_hash = state.nodes[tail].hash;
                lru_unlink(&mut state, tail);
                let node = &mut state.nodes[tail];
                node.key = NONE;
                node.value = NONE;
                node.hash = 0;
                node.live = false;
                state.free.push(tail);
                state.live_len -= 1;
                lru_index_remove(&mut state, tail);
                evicted.push((old_key, old_hash));
            }
        }
        if let Some(hash) = fast_hash {
            lru_index_insert(&mut state, hash, node_index, args);
        }
    }
    // Nodes are unlinked and marked dead before their dict keys are removed,
    // so a reader racing the deletion sees an entry whose node no longer
    // validates and treats it as a miss. Deletion reuses the stored hash.
    for (old_key, old_hash) in evicted {
        if let Some(mut pairs) = value::dict_pairs_mut(insert_cache) {
            pairs.remove_hashed(old_hash, old_key);
        }
        if exc::pending() {
            heap::release_roots(root_mark);
            return NONE;
        }
    }
    heap::release_roots(root_mark);
    result
}

/// `_lru_cache_wrapper.__call__(*args, **kwargs)`.
extern "C" fn lru_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, args, kwargs]`.
    let instance = unsafe { *argv };
    let args_value = unsafe { *argv.add(1) };
    let kwargs_value = unsafe { *argv.add(2) };
    let roots = heap::root_values(&[args_value, kwargs_value]);
    let args = value::as_list(args_value).unwrap_or(&[]);
    let mut keywords: Vec<LruKeyword> = Vec::new();
    if let Some(pairs) = value::as_dict(kwargs_value) {
        for &(name, item) in pairs {
            if value::as_str(name).is_some() {
                keywords.push(LruKeyword {
                    name_value: name,
                    value: item,
                });
            }
        }
    }
    let result = lru_call_impl(instance, args, &keywords);
    heap::release_roots(roots);
    result
}

/// The cached `functools._CacheInfo` class: hits, misses, maxsize and
/// currsize, readable by attribute and by tuple unpacking.
fn cache_info_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._CacheInfo") {
        return cached;
    }
    let iter = method_entry(
        "functools",
        "_cache_info_iter",
        cache_info_iter_entry,
        vec![self_parameter()],
    );
    let len = method_entry(
        "functools",
        "_cache_info_len",
        cache_info_len_entry,
        vec![self_parameter()],
    );
    let getitem = method_entry(
        "functools",
        "_cache_info_getitem",
        cache_info_getitem_entry,
        vec![self_parameter(), positional_parameter("index")],
    );
    let repr = method_entry(
        "functools",
        "_cache_info_repr",
        cache_info_repr_entry,
        vec![self_parameter()],
    );
    let methods: Vec<(String, i64, MethodKind)> = vec![
        ("__iter__".to_string(), iter, MethodKind::Normal),
        ("__len__".to_string(), len, MethodKind::Normal),
        ("__getitem__".to_string(), getitem, MethodKind::Normal),
        ("__repr__".to_string(), repr, MethodKind::Normal),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&values);
    let class = value::class_new_full("_CacheInfo".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set("functools._CacheInfo", class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

fn cache_info_fields(instance: i64) -> Vec<i64> {
    vec![
        instance_attribute(instance, "hits").unwrap_or(NONE),
        instance_attribute(instance, "misses").unwrap_or(NONE),
        instance_attribute(instance, "maxsize").unwrap_or(NONE),
        instance_attribute(instance, "currsize").unwrap_or(NONE),
    ]
}

extern "C" fn cache_info_iter_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let fields = cache_info_fields(instance);
    let roots = heap::root_values(&fields);
    let list = value::list_new(fields);
    let list_roots = heap::root_values(&[list]);
    let iterator = crate::iter::iter_new(list);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    iterator
}

extern "C" fn cache_info_len_entry(_argv: *const i64) -> i64 {
    crate::core::ops::int_result(4)
}

extern "C" fn cache_info_getitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, index]`.
    let (instance, index) = unsafe { (*argv, *argv.add(1)) };
    let fields = cache_info_fields(instance);
    let position = match value::as_integer(index) {
        Some(n) if n >= 0 && (n as usize) < fields.len() => n as usize,
        _ => return exc::raise_with_message(exc::INDEX_ERROR, "_CacheInfo index out of range"),
    };
    fields[position]
}

extern "C" fn cache_info_repr_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let fields = cache_info_fields(instance);
    value::str_alloc(format!(
        "CacheInfo(hits={}, misses={}, maxsize={}, currsize={})",
        value::repr(fields[0]),
        value::repr(fields[1]),
        value::repr(fields[2]),
        value::repr(fields[3])
    ))
}

/// `_lru_cache_wrapper.cache_info()`.
extern "C" fn lru_cache_info_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let Some(handle) = value::instance_attr(instance, LRU_STATE_ATTR) else {
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state");
    };
    let (hits, misses, maxsize, currsize) = match value::lru_cache_state_mut(handle) {
        Some(state) => (state.hits, state.misses, state.maxsize, state.live_len as i64),
        None => return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state"),
    };
    let hits = crate::core::ops::int_result(hits);
    let misses = crate::core::ops::int_result(misses);
    let maxsize = match maxsize {
        Some(limit) => crate::core::ops::int_result(limit),
        None => NONE,
    };
    let currsize = crate::core::ops::int_result(currsize);
    let roots = heap::root_values(&[instance]);
    let class = cache_info_class();
    let values = heap::root_values(&[class, hits, misses, maxsize, currsize]);
    let info = value::instance_new(class);
    let info_roots = heap::root_values(&[info]);
    value::instance_setattr(info, "hits".to_string(), hits);
    value::instance_setattr(info, "misses".to_string(), misses);
    value::instance_setattr(info, "maxsize".to_string(), maxsize);
    value::instance_setattr(info, "currsize".to_string(), currsize);
    heap::release_roots(info_roots);
    heap::release_roots(values);
    heap::release_roots(roots);
    info
}

/// `_lru_cache_wrapper.cache_clear()`.
extern "C" fn lru_cache_clear_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let Some(handle) = value::instance_attr(instance, LRU_STATE_ATTR) else {
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state");
    };
    let roots = heap::root_values(&[instance, handle]);
    let new_cache = value::dict_new(Vec::new());
    heap::push_scoped_root(new_cache);
    // Swap in a fresh dict instead of clearing the old DictData in place: a
    // lookup may be probing that payload through a user `__eq__`/`__hash__`
    // when this runs reentrantly, and the old dict stays rooted by the caller.
    let cleared = match value::lru_cache_state_mut(handle) {
        Some(mut state) => {
            state.cache = new_cache;
            heap::write_barrier_edge(handle, new_cache);
            for node in &mut state.nodes {
                node.key = NONE;
                node.value = NONE;
                node.hash = 0;
                node.prev = LRU_EMPTY;
                node.next = LRU_EMPTY;
                node.live = false;
            }
            let count = state.nodes.len();
            state.free.clear();
            state.free.extend(0..count);
            state.head = LRU_EMPTY;
            state.tail = LRU_EMPTY;
            state.live_len = 0;
            state.hits = 0;
            state.misses = 0;
            lru_index_clear(&mut state);
            state.generation = state.generation.wrapping_add(1) & (LRU_GEN_MASK as u32);
            true
        }
        None => false,
    };
    if !cleared {
        heap::release_roots(roots);
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state");
    }
    heap::release_roots(roots);
    NONE
}

/// `_lru_cache_wrapper.cache_parameters()`.
extern "C" fn lru_cache_parameters_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let Some(handle) = value::instance_attr(instance, LRU_STATE_ATTR) else {
        return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state");
    };
    let (maxsize, typed) = match value::lru_cache_state_mut(handle) {
        Some(state) => (state.maxsize, state.typed),
        None => return exc::raise_with_message(RUNTIME_ERROR, "lru_cache wrapper has no state"),
    };
    let maxsize = match maxsize {
        Some(limit) => crate::core::ops::int_result(limit),
        None => NONE,
    };
    let typed = value::bool_value(typed);
    let roots = heap::root_values(&[maxsize, typed]);
    let maxsize_key = value::str_alloc("maxsize".to_string());
    heap::push_scoped_root(maxsize_key);
    let typed_key = value::str_alloc("typed".to_string());
    heap::push_scoped_root(typed_key);
    let pairs = vec![(maxsize_key, maxsize), (typed_key, typed)];
    let dict = value::dict_new(pairs);
    heap::release_roots(roots);
    dict
}

/// `_lru_cache_wrapper.__reduce__()`: pickles by qualified name, like CPython.
extern "C" fn lru_reduce_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    match instance_attribute(instance, "__qualname__") {
        Some(name) => name,
        None => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "_lru_cache_wrapper has no __qualname__",
        ),
    }
}

/// `_lru_cache_wrapper.__get__(obj, cls)`: binds the wrapper as a method by
/// prepending the receiver; class access returns the wrapper itself.
extern "C" fn lru_get_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, obj, cls]`.
    let (instance, obj) = unsafe { (*argv, *argv.add(1)) };
    if obj == NONE {
        return instance;
    }
    let roots = heap::root_values(&[instance, obj]);
    let bound = value::partial_new(instance, vec![obj]);
    heap::release_roots(roots);
    bound
}

/// The cached `functools._lru_cache_wrapper` class.
fn lru_wrapper_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._lru_cache_wrapper") {
        return cached;
    }
    let call = method_entry(
        "functools",
        "_lru_cache_call",
        lru_call_entry,
        variadic_parameters(),
    );
    let cache_info = method_entry(
        "functools",
        "_lru_cache_cache_info",
        lru_cache_info_entry,
        vec![self_parameter()],
    );
    let cache_clear = method_entry(
        "functools",
        "_lru_cache_cache_clear",
        lru_cache_clear_entry,
        vec![self_parameter()],
    );
    let cache_parameters = method_entry(
        "functools",
        "_lru_cache_cache_parameters",
        lru_cache_parameters_entry,
        vec![self_parameter()],
    );
    let get = method_entry(
        "functools",
        "_lru_cache_get",
        lru_get_entry,
        vec![
            self_parameter(),
            positional_parameter("obj"),
            optional_parameter("cls"),
        ],
    );
    let reduce = method_entry(
        "functools",
        "_lru_cache_reduce",
        lru_reduce_entry,
        vec![self_parameter()],
    );
    let methods: Vec<(String, i64, MethodKind)> = vec![
        ("__call__".to_string(), call, MethodKind::Normal),
        ("cache_info".to_string(), cache_info, MethodKind::Normal),
        ("cache_clear".to_string(), cache_clear, MethodKind::Normal),
        (
            "cache_parameters".to_string(),
            cache_parameters,
            MethodKind::Normal,
        ),
        ("__get__".to_string(), get, MethodKind::Normal),
        ("__reduce__".to_string(), reduce, MethodKind::Normal),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&values);
    let class = value::class_new_full("_lru_cache_wrapper".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set("functools._lru_cache_wrapper", class);
    LRU_CLASS_PTR.store(class, AtomicOrdering::Relaxed);
    LRU_CLASS_GEN.store(heap::generation(), AtomicOrdering::Release);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Wraps `user_function` in a real `_lru_cache_wrapper`.
pub(crate) fn new_lru_cache(user_function: i64, maxsize: Option<i64>, typed: bool) -> i64 {
    // CPython clamps negative `maxsize` to 0 (no caching) instead of raising.
    let maxsize = maxsize.map(|limit| limit.max(0));
    let class = lru_wrapper_class();
    let roots = heap::root_values(&[class, user_function]);
    let instance = value::instance_new(class);
    let inner = heap::root_values(&[instance]);
    let maxsize_value = match maxsize {
        Some(limit) => crate::core::ops::int_result(limit),
        None => NONE,
    };
    heap::push_scoped_root(maxsize_value);
    let cache = value::dict_new(Vec::new());
    let fields = heap::root_values(&[cache]);
    let owner = (instance & !value::TAG_MASK) as usize;
    let state = value::lru_cache_state_new(LruCacheState {
        cache,
        wrapped: user_function,
        maxsize,
        typed,
        hits: 0,
        misses: 0,
        head: LRU_EMPTY,
        tail: LRU_EMPTY,
        nodes: Vec::new(),
        free: Vec::new(),
        live_len: 0,
        generation: 0,
        owner,
        index: Vec::new(),
        index_used: 0,
    });
    heap::push_scoped_root(state);
    value::instance_setattr(instance, "maxsize".to_string(), maxsize_value);
    value::instance_setattr(instance, "typed".to_string(), value::bool_value(typed));
    value::instance_setattr_str(instance, LRU_STATE_ATTR, state);
    let result = copy_callable_metadata(instance, user_function);
    heap::release_roots(fields);
    heap::release_roots(inner);
    heap::release_roots(roots);
    if result == NONE && exc::pending() {
        return NONE;
    }
    instance
}

/// `_lru_cache_decorator(func)`: the object `lru_cache(...)` returns when its
/// first argument was a size rather than the decorated function.
extern "C" fn lru_decorator_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, func]`.
    let (instance, func) = unsafe { (*argv, *argv.add(1)) };
    let maxsize = instance_attribute(instance, "maxsize").and_then(value::as_integer);
    let typed = instance_attribute(instance, "typed") == Some(value::TRUE);
    new_lru_cache(func, maxsize, typed)
}

fn lru_decorator_class() -> i64 {
    if let Some(cached) = crate::core::globals::registry_get("functools._lru_cache_decorator") {
        return cached;
    }
    let call = method_entry(
        "functools",
        "_lru_cache_decorator_call",
        lru_decorator_call_entry,
        vec![self_parameter(), positional_parameter("func")],
    );
    let methods: Vec<(String, i64, MethodKind)> =
        vec![("__call__".to_string(), call, MethodKind::Normal)];
    let class = value::class_new_full(
        "_lru_cache_decorator".to_string(),
        NONE,
        methods,
        Vec::new(),
    );
    crate::core::globals::registry_set("functools._lru_cache_decorator", class);
    class
}

fn new_lru_decorator(maxsize: Option<i64>, typed: bool) -> i64 {
    let maxsize = maxsize.map(|limit| limit.max(0));
    let class = lru_decorator_class();
    let roots = heap::root_values(&[class]);
    let instance = value::instance_new(class);
    let inner = heap::root_values(&[instance]);
    let maxsize_value = match maxsize {
        Some(limit) => crate::core::ops::int_result(limit),
        None => NONE,
    };
    heap::push_scoped_root(maxsize_value);
    value::instance_setattr(instance, "maxsize".to_string(), maxsize_value);
    value::instance_setattr(instance, "typed".to_string(), value::bool_value(typed));
    heap::release_roots(inner);
    heap::release_roots(roots);
    instance
}

/// `functools.lru_cache(maxsize=128, typed=False)` with the CPython shorthand
/// that a callable first argument means the decorator is applied directly.
fn lru_cache_new(args: &[i64]) -> i64 {
    let first = args.first().copied();
    let typed = args.get(1).is_some_and(|item| value::truthy(*item));
    if let Some(candidate) = first {
        if value::as_integer(candidate).is_none()
            && candidate != NONE
            && is_callable_or_descriptor(candidate)
        {
            return new_lru_cache(candidate, Some(128), typed);
        }
    }
    let maxsize = match first {
        None => Some(128),
        Some(item) if item == NONE => None,
        Some(item) => match value::as_integer(item) {
            // CPython clamps a negative `maxsize` to 0 instead of raising.
            Some(limit) => Some(limit.max(0)),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "Expected first argument to be an integer, a callable, or None",
                )
            }
        },
    };
    new_lru_decorator(maxsize, typed)
}

/// Binds `lru_cache(maxsize=128, typed=False)` keywords for the
/// keyword-aware dispatcher, including the bare `lru_cache(func)` decorator
/// spelling. Unknown names and names that repeat a positional argument raise
/// the CPython messages.
fn lru_cache_keyword_args(args: &[i64], keywords: &[(String, i64)]) -> Option<Vec<i64>> {
    if args.len() > 2 {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "lru_cache() takes from 0 to 2 positional arguments but {} were given",
                args.len()
            ),
        );
        return None;
    }
    let mut bound: [Option<i64>; 2] = [None, None];
    for (index, argument) in args.iter().enumerate() {
        bound[index] = Some(*argument);
    }
    for (name, value) in keywords {
        let index = match name.as_str() {
            "maxsize" => 0,
            "typed" => 1,
            _ => {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("lru_cache() got an unexpected keyword argument '{name}'"),
                );
                return None;
            }
        };
        if bound[index].is_some() {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("lru_cache() got multiple values for argument '{name}'"),
            );
            return None;
        }
        bound[index] = Some(*value);
    }
    Some(vec![
        bound[0].unwrap_or_else(|| encode_int(128)),
        bound[1].unwrap_or(value::FALSE),
    ])
}

/// Dispatches the `functools` internals, the `partialmethod` class methods and
/// the native methods of `_singledispatchmethod_get`. Returns `None` for every
/// other function.
pub(crate) fn call(function: &str, args: &[i64]) -> Option<i64> {
    if let Some(method) = function.strip_prefix("_singledispatchmethod_get.") {
        return Some(match method {
            "__init__" => match args {
                [instance, unbound, obj, cls] => init_get(*instance, *unbound, *obj, *cls),
                _ => exc::raise_with_message(
                    TYPE_ERROR,
                    "_singledispatchmethod_get.__init__() takes 4 arguments",
                ),
            },
            "__repr__" => get_repr(args),
            _ => exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("'_singledispatchmethod_get' object has no attribute '{method}'"),
            ),
        });
    }
    Some(match function {
        "update_wrapper" => match args {
            [wrapper, wrapped] => update_wrapper(*wrapper, *wrapped, None, None),
            [wrapper, wrapped, assigned] => {
                update_wrapper(*wrapper, *wrapped, Some(*assigned), None)
            }
            [wrapper, wrapped, assigned, updated] => {
                update_wrapper(*wrapper, *wrapped, Some(*assigned), Some(*updated))
            }
            _ => exc::raise_with_message(TYPE_ERROR, "update_wrapper() takes 2 to 4 arguments"),
        },
        // `functools.wraps(...)` returns a partial of this helper that binds
        // `wrapped`, `assigned` and `updated`; the decorator's own argument —
        // the wrapper — is appended by the partial call, so it arrives last.
        "_wraps_apply" => match args {
            [wrapped, assigned, updated, wrapper] => {
                update_wrapper(*wrapper, *wrapped, Some(*assigned), Some(*updated))
            }
            _ => exc::raise_with_message(TYPE_ERROR, "_wraps_apply() takes 4 arguments"),
        },
        "_unwrap_partial" => unwrap_partial(args[0]),
        "_unwrap_partialmethod" => unwrap_partialmethod(args[0]),
        // Real memoising wrappers: positional and keyword calls share one
        // cache keyed by the arguments (plus the argument types when `typed`).
        "lru_cache" => lru_cache_new(args),
        // `cache(user_function, /)`: the positional-only shorthand for
        // `lru_cache(maxsize=None)`.
        "cache" => match args {
            [user_function] => new_lru_cache(*user_function, None, false),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "cache() missing 1 required positional argument: 'user_function'",
            ),
        },
        "_singledispatchmethod_get" => match args {
            [unbound, obj, cls] => new_get(*unbound, *obj, *cls),
            // `inspect` only needs the class value for `isinstance`; a direct
            // one-argument call resolves the underlying function, which is the
            // descriptor's `func`.
            [unbound] => descriptor_function(*unbound),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_singledispatchmethod_get() takes 1 or 3 arguments",
            ),
        },
        "partialmethod" => new_partialmethod(args, &[]),
        "_partialmethod_init" => match args {
            [instance, func, args_value, kwargs_value] => {
                let rest: Vec<i64> = value::as_list(*args_value)
                    .map(|items| items.to_vec())
                    .unwrap_or_default();
                let keywords: Vec<(String, i64)> = value::as_dict(*kwargs_value)
                    .map(|pairs| {
                        pairs
                            .iter()
                            .filter_map(|(key, item)| {
                                value::as_str(*key).map(|name| (name.to_string(), *item))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                initialize_partialmethod(*instance, *func, &rest, &keywords)
            }
            _ => exc::raise_with_message(TYPE_ERROR, "_partialmethod_init() takes 4 arguments"),
        },
        "_partialmethod_repr" => partialmethod_repr(args[0]),
        "_partialmethod_get" => match args {
            [this, obj, cls] => {
                let slot_args = [*this, *obj, *cls];
                partialmethod_get_entry(slot_args.as_ptr())
            }
            _ => exc::raise_with_message(TYPE_ERROR, "__get__() takes 3 arguments"),
        },
        "_partialmethod_isabstractmethod" => partialmethod_isabstractmethod(args[0]),
        "_placeholder_repr" => value::str_alloc("Placeholder".to_string()),
        "cached_property" => new_cached_property(args, &[]),
        "_cached_property_init" => match args {
            [instance, func] => initialize_cached_property(*instance, *func),
            _ => exc::raise_with_message(TYPE_ERROR, "_cached_property_init() takes 2 arguments"),
        },
        "_cached_property_get" => match args {
            [this, obj, cls] => cached_property_get(*this, *obj, *cls),
            _ => exc::raise_with_message(TYPE_ERROR, "__get__() takes 3 arguments"),
        },
        "_cached_property_set_name" => match args {
            [this, _owner, name] => cached_property_set_name(*this, *name),
            _ => exc::raise_with_message(TYPE_ERROR, "__set_name__() takes 3 arguments"),
        },
        "singledispatch" => match args {
            [func] => new_singledispatch(*func),
            _ => exc::raise_with_message(TYPE_ERROR, "singledispatch() takes 1 argument"),
        },
        "singledispatchmethod" => match args {
            [func] => new_singledispatchmethod(*func),
            _ => exc::raise_with_message(TYPE_ERROR, "singledispatchmethod() takes 1 argument"),
        },
        // Target of the decorator `register(cls)` returns; the partial binds
        // the dispatcher and the class, so the decorated function arrives
        // last.
        "_singledispatch_register_apply" => match args {
            [dispatcher, cls, func] => register(*dispatcher, *cls, *func),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_singledispatch_register_apply() takes 3 arguments",
            ),
        },
        "_singledispatchmethod_init" => match args {
            [instance, func] => initialize_singledispatchmethod(*instance, *func),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_singledispatchmethod_init() takes 2 arguments",
            ),
        },
        "_singledispatchmethod_register" => match args {
            [instance, cls, method] => singledispatchmethod_register(*instance, *cls, *method),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_singledispatchmethod_register() takes 3 arguments",
            ),
        },
        "_singledispatchmethod_descriptor_get" => match args {
            [descriptor, obj, cls] => new_get(*descriptor, *obj, *cls),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                "_singledispatchmethod_descriptor_get() takes 3 arguments",
            ),
        },
        "_singledispatchmethod_isabstractmethod" => singledispatchmethod_isabstractmethod(args[0]),
        "_singledispatchmethod_repr" => singledispatchmethod_repr(args[0]),
        // Target of the partial every `total_ordering`-generated comparison
        // installs; the partial supplies `(root, target)`.
        "_total_ordering_compare" => match args {
            [root, target, this, other] => match (value::as_str(*root), value::as_str(*target)) {
                (Some(root), Some(target)) => ordering_compare(root, target, *this, *other),
                _ => exc::raise_with_message(
                    TYPE_ERROR,
                    "_total_ordering_compare() expects operation names as strings",
                ),
            },
            _ => exc::raise_with_message(TYPE_ERROR, "_total_ordering_compare() takes 4 arguments"),
        },
        "total_ordering" => match args {
            [class] => total_ordering(*class),
            _ => exc::raise_with_message(TYPE_ERROR, "total_ordering() takes 1 argument"),
        },
        _ => return None,
    })
}

/// Dispatches a native `functools` function.
///
/// `cache`/`lru_cache` build real memoising `_lru_cache_wrapper` values in
/// [`call`]. `wraps(wrapped)` returns the decorator that applies
/// `update_wrapper` (see [`wraps_decorator`]), so the wrapper gets
/// the wrapped function's metadata and its `__wrapped__` back-reference.
///
/// `partial(f, *args, **kwargs)` stores the keyword values by name; applying
/// them happens when the partial is called (see
/// `value::partial_new_with_keywords`).
///
/// `cached_property(func)` builds the real descriptor defined in
/// [`cached_property_class`]; the module form and the class value
/// (`module_get` returns the class) construct the same state.
fn functools_call(function: &str, args: &[i64]) -> i64 {
    if let Some(result) = call(function, args) {
        return result;
    }
    match function {
        "reduce" => reduce(args),
        "wraps" => wraps_decorator(args[0], args.get(1).copied(), args.get(2).copied()),
        "partial" => {
            if !value::truthy(crate::core::builtins::callable(args[0])) {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "the first argument must be callable",
                );
            }
            value::partial_new(args[0], args[1..].to_vec())
        }
        "cmp_to_key" => functools_cmp_to_key(args[0]),
        // Native `KeyWrapper` methods (values carry these dotted names).
        "_cmp_key_call" => cmp_key_call(args),
        "_cmp_key_lt" => cmp_key_lt(args),
        "_cmp_key_gt" => cmp_key_gt(args),
        "_cmp_key_le" => cmp_key_le(args),
        "_cmp_key_ge" => cmp_key_ge(args),
        "_cmp_key_eq" => cmp_key_eq(args),
        _ => missing_attribute("functools", function),
    }
}

/// Cached `functools.KeyWrapper` class used by `cmp_to_key`.
///
/// A wrapper instance stores the comparison callable in `cmp`; calling it with
/// a value produces a key instance that also carries `obj`. Every comparison
/// operator calls the comparator with the two keys' `obj` values and tests the
/// result against zero, exactly like CPython's old-style key class.
fn cmp_key_class() -> i64 {
    if let Some(cached) = globals::registry_get("functools.KeyWrapper") {
        return cached;
    }
    let methods = [
        ("__call__", "_cmp_key_call"),
        ("__lt__", "_cmp_key_lt"),
        ("__gt__", "_cmp_key_gt"),
        ("__le__", "_cmp_key_le"),
        ("__ge__", "_cmp_key_ge"),
        ("__eq__", "_cmp_key_eq"),
    ];
    let mut entries = Vec::with_capacity(methods.len());
    let mut values = Vec::with_capacity(methods.len());
    for (name, native) in methods {
        let function = value::native_function_new("functools", native, 2);
        values.push(function);
        entries.push((name.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new("KeyWrapper".to_string(), NONE, entries);
    let class_roots = heap::root_values(&[class]);
    globals::registry_set("functools.KeyWrapper", class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// `functools.cmp_to_key(mycmp)`: returns a callable wrapper for the
/// comparison function.
fn functools_cmp_to_key(comparator: i64) -> i64 {
    let wrapper = value::instance_new(cmp_key_class());
    let roots = heap::root_values(&[wrapper]);
    value::instance_setattr(wrapper, "cmp".to_string(), comparator);
    value::instance_setattr(wrapper, "obj".to_string(), NONE);
    value::instance_setattr(wrapper, "is_key".to_string(), FALSE);
    heap::release_roots(roots);
    wrapper
}

/// `KeyWrapper.__call__(obj)`: builds a comparison key carrying `obj`.
fn cmp_key_call(args: &[i64]) -> i64 {
    let Some(&wrapper) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "KeyWrapper.__call__() requires self");
    };
    let Some(&obj) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "KeyWrapper.__call__() requires an argument");
    };
    let Some(comparator) = value::instance_attr(wrapper, "cmp") else {
        return exc::raise_with_message(TYPE_ERROR, "KeyWrapper has no comparator");
    };
    // Use the wrapper's own class: a concurrent `globals::reset` may publish a
    // fresh cached class, and keys must keep the methods their wrapper has.
    let class = value::instance_class_value(wrapper).unwrap_or_else(cmp_key_class);
    let key = value::instance_new(class);
    let roots = heap::root_values(&[key, comparator, obj]);
    value::instance_setattr(key, "cmp".to_string(), comparator);
    value::instance_setattr(key, "obj".to_string(), obj);
    value::instance_setattr(key, "is_key".to_string(), TRUE);
    heap::release_roots(roots);
    key
}

/// Shared body of the key comparison operators.
///
/// Any instance carrying `obj` (and using this path) compares through the
/// left key's comparator, so a class rebuilt by a cache reset cannot turn the
/// operation into `NotImplemented`.
fn cmp_key_compare(args: &[i64], compare: u32) -> i64 {
    let Some(&left) = args.first() else {
        return value::NOT_IMPLEMENTED;
    };
    let other = args.get(1).copied().unwrap_or(NONE);
    let (Some(left_obj), Some(comparator)) = (
        value::instance_attr(left, "obj"),
        value::instance_attr(left, "cmp"),
    ) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(right_obj) = value::instance_attr(other, "obj") else {
        return value::NOT_IMPLEMENTED;
    };
    let call_args = [left_obj, right_obj];
    let result = crate::builtins::call(comparator, 2, call_args.as_ptr());
    if exc::pending() {
        return NONE;
    }
    let outcome = ops::binop(compare, result, encode_int(0));
    if exc::pending() {
        return NONE;
    }
    // The six operators must always produce a real bool (`True`/`False`).
    value::bool_value(value::truthy(outcome))
}

fn cmp_key_lt(args: &[i64]) -> i64 {
    cmp_key_compare(args, ops::OP_LT)
}

fn cmp_key_gt(args: &[i64]) -> i64 {
    cmp_key_compare(args, ops::OP_GT)
}

fn cmp_key_le(args: &[i64]) -> i64 {
    cmp_key_compare(args, ops::OP_LE)
}

fn cmp_key_ge(args: &[i64]) -> i64 {
    cmp_key_compare(args, ops::OP_GE)
}

fn cmp_key_eq(args: &[i64]) -> i64 {
    cmp_key_compare(args, ops::OP_EQ)
}

/// Keyword-aware `functools` dispatch: `partial` forwards names,
/// `partialmethod` stores them and `cached_property` binds `func`.
fn functools_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    match function {
        // `@lru_cache(maxsize=..., typed=...)`: the keyword names bind to the
        // two positional parameters, and a lone callable positional argument
        // still means the decorator is applied directly.
        "lru_cache" => {
            let mut maxsize = args.first().copied();
            let mut typed = args.get(1).copied();
            for (name, item) in &keywords {
                let slot = match name.as_str() {
                    "maxsize" => &mut maxsize,
                    "typed" => &mut typed,
                    _ => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("lru_cache() got an unexpected keyword argument '{name}'"),
                        )
                    }
                };
                if slot.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("lru_cache() got multiple values for argument '{name}'"),
                    );
                }
                *slot = Some(*item);
            }
            let mut bound = Vec::new();
            match (maxsize, typed) {
                (Some(maxsize), Some(typed)) => {
                    bound.push(maxsize);
                    bound.push(typed);
                }
                (Some(maxsize), None) => bound.push(maxsize),
                (None, Some(typed)) => {
                    bound.push(ops::int_result(128));
                    bound.push(typed);
                }
                (None, None) => {}
            }
            lru_cache_new(&bound)
        }
        // `wraps(wrapped, assigned=..., updated=...)` and
        // `update_wrapper(wrapper, wrapped, assigned=..., updated=...)`: bind
        // the named optional lists into their positional slots. A missing list
        // keeps the CPython default.
        "wraps" | "update_wrapper" => {
            let names: &[&str] = if function == "wraps" {
                &["wrapped", "assigned", "updated"]
            } else {
                &["wrapper", "wrapped", "assigned", "updated"]
            };
            let mut slots = args.to_vec();
            for (name, item) in keywords {
                let Some(index) = names.iter().position(|candidate| *candidate == name) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("{function}() got an unexpected keyword argument '{name}'"),
                    );
                };
                if index < slots.len() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("{function}() got multiple values for argument '{name}'"),
                    );
                }
                while slots.len() < index {
                    slots.push(NONE);
                }
                slots.push(item);
            }
            if function == "wraps" {
                let Some(&wrapped) = slots.first() else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "wraps() missing required argument 'wrapped'",
                    );
                };
                wraps_decorator(wrapped, slots.get(1).copied(), slots.get(2).copied())
            } else {
                match slots.as_slice() {
                    [wrapper, wrapped] => update_wrapper(*wrapper, *wrapped, None, None),
                    [wrapper, wrapped, assigned] => {
                        update_wrapper(*wrapper, *wrapped, Some(*assigned), None)
                    }
                    [wrapper, wrapped, assigned, updated] => {
                        update_wrapper(*wrapper, *wrapped, Some(*assigned), Some(*updated))
                    }
                    _ => exc::raise_with_message(
                        TYPE_ERROR,
                        "update_wrapper() takes 2 to 4 arguments",
                    ),
                }
            }
        }
        "partial" => value::partial_new_with_keywords(args[0], args[1..].to_vec(), keywords),
        "partialmethod" => new_partialmethod(args, &keywords),
        "cached_property" => new_cached_property(args, &keywords),
        // The single-argument decorators accept their parameter by name, like
        // CPython's `def singledispatch(func)`.
        "singledispatch" => match single_argument(args, &keywords, "func") {
            Some(func) => new_singledispatch(func),
            None => NONE,
        },
        "singledispatchmethod" => match single_argument(args, &keywords, "func") {
            Some(func) => new_singledispatchmethod(func),
            None => NONE,
        },
        "total_ordering" => match single_argument(args, &keywords, "cls") {
            Some(class) => total_ordering(class),
            None => NONE,
        },
        // `cache(user_function, /)`: CPython makes the parameter
        // positional-only, so a keyword call reports the positional-only
        // error rather than binding it.
        "cache" => {
            if let Some((name, _)) = keywords.first() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "cache() got some positional-only arguments passed as keyword arguments: '{name}'"
                    ),
                );
            }
            match args {
                [user_function] => new_lru_cache(*user_function, None, false),
                _ => exc::raise_with_message(
                    TYPE_ERROR,
                    "cache() missing 1 required positional argument: 'user_function'",
                ),
            }
        }
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("functools.{function}() does not accept keyword arguments"),
        ),
    }
}

/// `functools.reduce(function, iterable[, initial])`.
fn reduce(args: &[i64]) -> i64 {
    let function = args[0];
    if value::as_function(function).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "reduce() arg 1 must be a function");
    }
    let iterator = iter::iter_new(args[1]);
    if failed() {
        return NONE;
    }
    // A native `operator` binary function (`reduce(add, ...)`) is a pure
    // `ops::binop` call; resolve it once instead of re-entering the module
    // dispatcher and vectorcall checks for every element. Profiling hooks and
    // testcapi overrides keep the full call path so their events still fire.
    let direct_op = if crate::core::trace::hooks_active()
        || crate::modules::testcapi::vectorcall_overrides_active()
    {
        None
    } else {
        crate::modules::operator::function_binary_op(function)
    };

    let mut accumulator;
    if args.len() == 3 {
        accumulator = args[2];
    } else {
        let mut first = NONE;
        let status = iter::iter_next(iterator, &mut first);
        if failed() {
            return NONE;
        }
        if status == 0 {
            return exc::raise_with_message(
                TYPE_ERROR,
                "reduce() of empty iterable with no initial value",
            );
        }
        accumulator = first;
    }

    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if failed() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let next = if let Some(op) = direct_op {
            crate::core::ops::binop(op, accumulator, item)
        } else {
            let call_args = [accumulator, item];
            crate::builtins::call(function, 2, call_args.as_ptr())
        };
        if failed() {
            return NONE;
        }
        accumulator = next;
    }
    accumulator
}

/// Positional module dispatch: the legacy `functools_call` arm.
fn call_adapter(function: &str, args: &[i64]) -> i64 {
    functools_call(function, args)
}

/// Keyword dispatch: the legacy `functools_call_kw` arm.
fn call_kw_adapter(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    functools_call_kw(function, args, keywords.to_vec())
}

/// Runtime function specs that refine the central table.
///
/// `lru_cache` keeps its keyword names instead of having the binder move them
/// into positional slots (filling an omitted `maxsize` with `None` would
/// change its default from `128`). The runtime binds `maxsize`/`typed` in
/// [`lru_cache_keyword_args`], which can also tell an explicit
/// `maxsize=None` from an omitted one.
fn function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    static LRU_CACHE: hydro_ir::stdlib::FunctionSpec = hydro_ir::stdlib::FunctionSpec {
        name: "lru_cache",
        min_args: 0,
        max_args: 2,
        ret: hydro_ir::Type::Any,
        params: &[],
        dynamic_keywords: true,
    };
    if name == "lru_cache" {
        return Some(&LRU_CACHE);
    }
    specs::function_spec(name)
}

/// Attribute values the central spec resolves to native classes.
fn module_attribute(name: &str) -> Option<i64> {
    Some(match name {
        "_singledispatchmethod_get" => singledispatchmethod_get_class(),
        "partial" => value::partial_class(),
        "partialmethod" => partialmethod_class(),
        "cached_property" => cached_property_class(),
        "singledispatchmethod" => singledispatchmethod_class(),
        _ => return None,
    })
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call_adapter),
    call_kw: Some(call_kw_adapter),
    constant: Some(|name| Some(constant(name))),
    getattr: Some(module_attribute),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

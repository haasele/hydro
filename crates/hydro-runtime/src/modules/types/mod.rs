//! `types`: native placeholder classes plus `SimpleNamespace`.
//!
//! Rich imports `FrameType`, `ModuleType`, `TracebackType`, `MappingProxyType`
//! and friends almost exclusively for annotations, `isinstance` checks and
//! dictionary keys. Each name therefore materialises as an empty native class
//! whose identity is fresh on every access, like the `typing` placeholders.
//! `FrameType` and `CodeType` instead report the cached native classes of the
//! real frame and code objects, so `type(sys._getframe(0)) is
//! types.FrameType` holds on a thread.
//!
//! `CellType`, `FunctionType`, `UnionType` and `DynamicClassAttribute` are
//! cached:
//!
//! * `CellType(value)` is a native instance carrying `cell_contents`;
//! * `FunctionType` is the cached `function` class the runtime gives every
//!   function value, so `isinstance(f, types.FunctionType)` holds. The module
//!   also declares it as a constructor, so `types.FunctionType(code, globals,
//!   ...)` lowers as a module call; `isinstance` resolves the native function
//!   target back to the class. The constructor accepts a Hydro function value
//!   as `code` and returns a new delegating callable; rebinding
//!   `argdefs`/`closure`/`kwdefaults` needs a code object the runtime does not
//!   reify and raises a tagged `NotImplementedError`.
//! * `UnionType` is a class of native union values carrying `__args__`.
//!   `types.UnionType[A, B]` and `A | B` (for type-like operands: classes,
//!   `None`, function values and existing unions) construct them; a
//!   one-element union collapses to its member.
//! * `DynamicClassAttribute(fget, fset, fdel, doc)` is a real data descriptor:
//!   instance access calls `fget(instance)`, class access raises
//!   `AttributeError` (unless the getter is abstract, in which case the
//!   descriptor itself is returned), and `getter`/`setter`/`deleter` return
//!   updated copies. `inspect.getmembers` relies on this behaviour.
//! * `MethodType(function, instance)` builds a bound method value carrying
//!   `__func__`/`__self__` (both read-only); calling it prepends `instance`,
//!   and equality/hash follow CPython's method objects. The module value is
//!   the cached class, so `type(method) is types.MethodType` holds.
//!
//! `SimpleNamespace(...)` accepts one optional mapping and returns the native
//! namespace object used by `argparse`, so attribute reads work immediately.
//! CPython spells the attributes as keyword arguments; the frontend has no
//! `**kwargs` lowering for native module functions yet, so the runtime takes
//! the equivalent mapping instead of rejecting the constructor outright.
//! The module value itself is the cached `SimpleNamespace` class carrying a
//! `__repr__` member, because `Lib/pprint.py` keys its dispatch table by
//! `_types.SimpleNamespace.__repr__` while the module body runs.

use super::ModuleDef;
use super::*;
mod specs;
use specs::function_spec;

use hydro_ir::{MethodKind, ParamKind};

use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, NOT_IMPLEMENTED_ERROR, TYPE_ERROR};
use crate::heap;
use crate::methods;
use crate::ops;
use crate::value::{self, NONE};

/// The class value for `types.<name>` when the name is a real class the
/// attribute lookup must return instead of the module-call constructor.
pub(crate) fn class_value(module: &str, name: &str) -> Option<i64> {
    if module == "types" && name == "DynamicClassAttribute" {
        return Some(dynamic_class_attribute_class());
    }
    // `Lib/pprint.py` registers `_dispatch[_types.SimpleNamespace.__repr__]`
    // while the module body runs. The name is declared as a module function so
    // `SimpleNamespace(...)` lowers as a module call, but the value itself
    // must be a class carrying a real `__repr__` member: a constructor
    // function in that slot raises
    // `AttributeError: 'function' object has no attribute '__repr__'`.
    if module == "types" && name == "SimpleNamespace" {
        return Some(simple_namespace_class());
    }
    None
}

/// Names exposed as empty native classes.
const CLASSES: &[&str] = &[
    "AsyncGeneratorType",
    // Python-2 compatibility alias kept for `six`'s guarded import path.
    "ClassType",
    "EllipsisType",
    "GetSetDescriptorType",
    "LambdaType",
    "MappingProxyType",
    "MemberDescriptorType",
    "NoneType",
];

/// The `types` names whose module value is a callable *predicate* rather than a
/// class.
///
/// CPython exposes these as real type objects; Hydro's builtin method values
/// are native functions whose `type()` is not a distinct class, so the names
/// are native functions the `isinstance` dispatcher recognises through
/// [`type_check_target`].
const DESCRIPTOR_PREDICATES: &[&str] = &[
    "BuiltinFunctionType",
    "BuiltinMethodType",
    // The type object's own `__name__`, which `isinstance` sees when the
    // module attribute was read as a value.
    "builtin_function_or_method",
    "ClassMethodDescriptorType",
    "MethodDescriptorType",
    "MethodWrapperType",
    "WrapperDescriptorType",
];

/// `types.GenericAlias`: a subclass of the `typing._GenericAlias` class whose
/// display name is the public spelling. CPython's alias type reports
/// `GenericAlias`; Hydro's parameterized aliases share one `_GenericAlias`
/// implementation, so a thin subclass provides the correctly named class while
/// preserving the alias protocol inherited from the base.
fn generic_alias_subclass() -> i64 {
    const KEY: &str = "types.GenericAlias.class";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let base = crate::modules::typing::generic_alias_class_value();
    let class = value::class_new("GenericAlias".to_string(), base, Vec::new());
    crate::heap::add_thread_root(class);
    globals::registry_set(KEY, class);
    class
}

/// Whether `class` is the public `types.GenericAlias` subclass. Every
/// parameterized alias is built as the `_GenericAlias` base, so `isinstance`
/// also treats those instances as `types.GenericAlias` values.
pub(crate) fn is_public_generic_alias(class: i64) -> bool {
    class == generic_alias_subclass()
}

/// Materialises the module constant `name`.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "CellType" => cell_type_class(),
        // Reified frames and code objects report these real native classes, so
        // `type(sys._getframe(0)) is types.FrameType` holds on a thread.
        "FrameType" => value::frame_class(),
        "CodeType" => value::code_class(),
        // Exposed as a module function too, so that `types.FunctionType(...)`
        // lowers as a call; the class form still answers direct lookups and
        // the `isinstance` route through `type_check_target`.
        "FunctionType" => function_type_class(),
        "UnionType" => union_type_class(),
        // Generator instances report `type(gen) == types.GeneratorType`; both
        // spellings resolve to the cached native class `type()` materialises
        // for the `"generator"` runtime type. `isinstance(gen,
        // types.GeneratorType)` then follows the same named-type check
        // (`named_type_check`'s `"generator"` arm).
        "GeneratorType" => value::native_class("generator"),
        "DynamicClassAttribute" => dynamic_class_attribute_class(),
        // The module value is the cached class (see [`class_value`]); the
        // constructor remains the module call handled by [`call`].
        "SimpleNamespace" => simple_namespace_class(),
        // `types.MethodType(func, obj)`: a real `method` class whose instances
        // bind `func` to `obj`. A tag-only class rejected every constructor
        // argument, so no stdlib use of `MethodType` could build a callable.
        "MethodType" => method_type_class(),
        // `types.ModuleType(name[, doc])`: a real class with a module-shaped
        // initialiser, so subclasses (`six._LazyModule`) can call
        // `super().__init__(name)`.
        "ModuleType" => module_type_class(),
        // The real traceback class the runtime materialises, so
        // `isinstance(e.__traceback__, types.TracebackType)` and
        // `types.TracebackType(tb_next, frame, lasti, lineno)` both work.
        "TracebackType" => exc::traceback_class(),
        "NoneType" => value::type_class(NONE),
        // `types.GenericAlias` is the class every parameterized alias is an
        // instance of; CPython serves it from the `typing` machinery, but the
        // type's own `__name__` is `GenericAlias` (not the private
        // `_GenericAlias` spelling). A subclass gives that name while keeping
        // the alias protocol and `typing._GenericAlias` identity intact.
        "GenericAlias" => generic_alias_subclass(),
        "EllipsisType" => value::type_class(crate::modules::builtins::constant("Ellipsis")),
        "NotImplementedType" => value::type_class(value::NOT_IMPLEMENTED),
        // `types.CoroutineType` is the type of a coroutine object, whose
        // CPython `__name__` is `coroutine` (not the module attribute name),
        // so it is the cached fiber class `type(coro)` reports rather than a
        // tag-only `CLASSES` placeholder.
        "CoroutineType" => value::native_class("coroutine"),
        _ if DESCRIPTOR_PREDICATES.contains(&name) => descriptor_predicate(name),
        _ if CLASSES.contains(&name) => value::class_new(name.to_string(), NONE, Vec::new()),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'types' has no attribute '{name}'"),
        ),
    }
}

/// The cached `types.CellType` class.
///
/// A cell is a plain native instance carrying a `cell_contents` attribute.
/// The class is cached in the runtime registry so repeated accesses share
/// identity, which `isinstance(..., types.CellType)` compares exactly like
/// CPython's native cell type.
pub(crate) fn cell_type_class() -> i64 {
    if let Some(cached) = globals::registry_get("types.CellType") {
        return cached;
    }
    let class = value::class_new("CellType".to_string(), NONE, Vec::new());
    globals::registry_set("types.CellType", class);
    class
}

/// The cached `types.ModuleType` class.
///
/// Unlike the tag-only classes in [`CLASSES`], this class carries a real
/// `__init__(self, name, doc=None)` so a Python subclass (`six._LazyModule`)
/// can initialise its module attributes through `super().__init__`.
pub(crate) fn module_type_class() -> i64 {
    if let Some(cached) = globals::registry_get("types.ModuleType") {
        return cached;
    }
    let init = value::native_function_new("types", "ModuleType.__init__", 3);
    let class = value::class_new_full(
        "module".to_string(),
        NONE,
        vec![("__init__".to_string(), init, MethodKind::Normal)],
        Vec::new(),
    );
    globals::registry_set("types.ModuleType", class);
    class
}

/// `types.ModuleType.__init__(self, name, doc=None)`.
fn module_type_init(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "ModuleType.__init__ missing self");
    };
    let Some(name) = args.get(1).copied().filter(|value| *value != NONE) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "module() missing required argument 'name' (pos 1)",
        );
    };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "module name must be a string");
    };
    let doc = args.get(2).copied().unwrap_or(NONE);
    let name = value::str_alloc(name.to_string());
    let roots = heap::root_values(&[name, doc]);
    value::instance_setattr(instance, "__name__".to_string(), name);
    value::instance_setattr(instance, "__doc__".to_string(), doc);
    value::instance_setattr(instance, "__package__".to_string(), NONE);
    value::instance_setattr(instance, "__loader__".to_string(), NONE);
    value::instance_setattr(instance, "__spec__".to_string(), NONE);
    heap::release_roots(roots);
    NONE
}

/// Whether `v` is callable, including instances whose class defines
/// `__call__` (CPython's `PyCallable_Check`).
fn is_callable(v: i64) -> bool {
    crate::builtins::callable(v) == value::TRUE
        || value::as_instance(v)
            .is_some_and(|instance| value::class_lookup(instance.class, "__call__").is_some())
}

/// `types.MethodType.__init__(self, function, instance)`.
fn method_type_init_module(args: &[i64]) -> i64 {
    let Some(&method) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "method() missing self");
    };
    let (Some(function), Some(instance)) = (args.get(1).copied(), args.get(2).copied()) else {
        return exc::raise_with_message(TYPE_ERROR, "method() takes exactly 2 arguments");
    };
    if !is_callable(function) {
        return exc::raise_with_message(TYPE_ERROR, "first argument must be callable");
    }
    // CPython's `method_new` rejects `None` as the instance; a `None` receiver
    // would silently change the call signature of `func`.
    if instance == NONE {
        return exc::raise_with_message(TYPE_ERROR, "instance must not be None");
    }
    let roots = heap::root_values(&[function, instance]);
    value::instance_setattr(method, "__func__".to_string(), function);
    value::instance_setattr(method, "__self__".to_string(), instance);
    heap::release_roots(roots);
    NONE
}

/// The callable/receiver pair stored on a `types.MethodType` instance.
fn method_type_parts(method: i64) -> Result<(i64, i64), i64> {
    let Some(function) = value::instance_attr(method, "__func__") else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "'method' object has no attribute '__func__'",
        ));
    };
    let Some(receiver) = value::instance_attr(method, "__self__") else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "'method' object has no attribute '__self__'",
        ));
    };
    Ok((function, receiver))
}

/// `method(instance, *args)`: calls the stored function with the receiver
/// prepended, exactly like an attribute-bound method call.
fn method_type_call_module(args: &[i64]) -> i64 {
    let Some(&method) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "method() missing self");
    };
    let (function, receiver) = match method_type_parts(method) {
        Ok(parts) => parts,
        Err(raised) => return raised,
    };
    // The receiver/func live only in the instance attribute table; root the
    // instance and both values while the call runs so a collection inside the
    // callee cannot reclaim them.
    let roots = heap::root_values(&[method, function, receiver]);
    let mut call_args = Vec::with_capacity(args.len());
    call_args.push(receiver);
    call_args.extend_from_slice(&args[1..]);
    let result = crate::builtins::call(function, call_args.len(), call_args.as_ptr());
    heap::release_roots(roots);
    result
}

/// `types.CellType([value])`: a cell object holding `value` (empty when
/// omitted).
fn cell_type_new(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("CellType() takes at most 1 argument ({} given)", args.len()),
        );
    }
    let class = cell_type_class();
    let instance = value::instance_new(class);
    let Some(&contents) = args.first() else {
        return instance;
    };
    // `setattr` may allocate (attribute name/interning), so keep the value
    // reachable across it.
    let roots = heap::root_values(&[contents]);
    let _ = methods::setattr(
        instance,
        b"cell_contents".as_ptr(),
        "cell_contents".len(),
        contents,
    );
    heap::release_roots(roots);
    instance
}

/// The cached `types.MethodType` class.
///
/// CPython exposes `method` as `types.MethodType`; the values it produces
/// carry `__func__`/`__self__` and prepend the bound instance when called.
/// Hydro has no native method-constructor body, so this class provides the
/// equivalent surface through `__init__`/`__call__` and the metadata getset
/// hooks. It is cached so `type(types.MethodType(f, obj)) is
/// types.MethodType` holds.
pub(crate) fn method_type_class() -> i64 {
    const KEY: &str = "types.MethodType.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // Each native method is rooted as it is built: the following
    // allocations may reach a collection safepoint.
    let mut entries: Vec<(String, i64, MethodKind)> = Vec::with_capacity(10);
    let mut marks: Vec<usize> = Vec::with_capacity(10);

    let init = value::native_function_new("types", "MethodType.__init__", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "function".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            value::ParamMeta {
                name: "instance".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, method_type_init as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&init)));
    entries.push(("__init__".to_string(), init, MethodKind::Normal));

    let call = value::native_function_new("types", "MethodType.__call__", usize::MAX);
    value::function_set_signature(
        call,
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
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(call, method_type_call as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&call)));
    entries.push(("__call__".to_string(), call, MethodKind::Normal));

    let getattr = value::native_function_new("types", "MethodType.__getattr__", usize::MAX);
    value::function_set_signature(
        getattr,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "name".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(getattr, method_type_getattr as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&getattr)));
    entries.push(("__getattr__".to_string(), getattr, MethodKind::Normal));

    let eq = method_type_comparison("__eq__", method_type_eq);
    marks.push(heap::root_values(std::slice::from_ref(&eq)));
    entries.push(("__eq__".to_string(), eq, MethodKind::Normal));

    let ne = method_type_comparison("__ne__", method_type_ne);
    marks.push(heap::root_values(std::slice::from_ref(&ne)));
    entries.push(("__ne__".to_string(), ne, MethodKind::Normal));

    let hash = value::native_function_new("types", "MethodType.__hash__", usize::MAX);
    value::function_set_signature(hash, vec![self_parameter()]);
    value::function_set_full_entry(hash, method_type_hash as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&hash)));
    entries.push(("__hash__".to_string(), hash, MethodKind::Normal));

    let get = value::native_function_new("types", "MethodType.__get__", usize::MAX);
    value::function_set_signature(
        get,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "instance".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            value::ParamMeta {
                name: "owner".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(get, method_type_get as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&get)));
    entries.push(("__get__".to_string(), get, MethodKind::Normal));

    let setattr = method_type_attribute_hook("__setattr__", method_type_setattr, 2);
    marks.push(heap::root_values(std::slice::from_ref(&setattr)));
    entries.push(("__setattr__".to_string(), setattr, MethodKind::Normal));

    let delattr = method_type_attribute_hook("__delattr__", method_type_delattr, 1);
    marks.push(heap::root_values(std::slice::from_ref(&delattr)));
    entries.push(("__delattr__".to_string(), delattr, MethodKind::Normal));

    let repr = value::native_function_new("types", "MethodType.__repr__", usize::MAX);
    value::function_set_signature(repr, vec![self_parameter()]);
    value::function_set_full_entry(repr, method_type_repr as *const () as usize);
    marks.push(heap::root_values(std::slice::from_ref(&repr)));
    entries.push(("__repr__".to_string(), repr, MethodKind::Normal));

    let class = value::class_new_full("method".to_string(), NONE, entries, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    for mark in marks.into_iter().rev() {
        heap::release_roots(mark);
    }
    class
}

/// A native `__eq__`/`__ne__` method for [`method_type_class`].
fn method_type_comparison(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
) -> i64 {
    let function = value::native_function_new("types", name, usize::MAX);
    value::function_set_signature(
        function,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "other".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

/// A native `__setattr__`/`__delattr__` method taking `arity` forwarded
/// arguments after `self`.
fn method_type_attribute_hook(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    arity: usize,
) -> i64 {
    let mut signature = vec![self_parameter()];
    if arity >= 1 {
        signature.push(value::ParamMeta {
            name: "name".to_string(),
            kind: ParamKind::PosOnly,
            default: None,
        });
    }
    if arity >= 2 {
        signature.push(value::ParamMeta {
            name: "value".to_string(),
            kind: ParamKind::PosOnly,
            default: None,
        });
    }
    let function = value::native_function_new("types", name, usize::MAX);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

/// Validates and stores the bound-method slots on `method`.
fn method_type_bind(method: i64, function: i64, instance: i64) -> i64 {
    if !method_type_is_callable(function) {
        return exc::raise_with_message(TYPE_ERROR, "first argument must be callable");
    }
    if instance == NONE {
        return exc::raise_with_message(TYPE_ERROR, "instance must not be None");
    }
    value::instance_setattr(method, "__func__".to_string(), function);
    value::instance_setattr(method, "__self__".to_string(), instance);
    NONE
}

/// Whether `value` is callable for the `types.MethodType` constructor: the
/// same shapes `builtins::call` can invoke.
fn method_type_is_callable(value: i64) -> bool {
    if value::as_function(value).is_some()
        || value::as_class(value).is_some()
        || value::as_ext_function(value).is_some()
        || crate::modules::extension::ext_object_is_callable(value)
    {
        return true;
    }
    if value::as_instance(value)
        .is_some_and(|state| value::class_lookup(state.class, "__call__").is_some())
    {
        return true;
    }
    value::as_descriptor(value)
        .is_some_and(|state| state.kind == value::DescriptorKind::Staticmethod)
}

extern "C" fn method_type_init(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, `function` and `instance`.
    let method = unsafe { *argv };
    let function = unsafe { *argv.add(1) };
    let instance = unsafe { *argv.add(2) };
    let roots = heap::root_values(&[method, function, instance]);
    let result = method_type_bind(method, function, instance);
    heap::release_roots(roots);
    result
}

/// `method(*args, **kwargs)`: call `__func__` with `__self__` prepended.
extern "C" fn method_type_call(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, the `*args` list and the `**kwargs`
    // dict.
    let method = unsafe { *argv };
    let args = unsafe { *argv.add(1) };
    let kwargs = unsafe { *argv.add(2) };
    let Some(function) = value::instance_attr(method, "__func__") else {
        return exc::raise_with_message(TYPE_ERROR, "method has no __func__");
    };
    let receiver = value::instance_attr(method, "__self__").unwrap_or(NONE);
    let roots = heap::root_values(&[method, function, receiver, args, kwargs]);
    let mut positional = Vec::with_capacity(
        value::as_list(args).map(|items| items.len() + 1).unwrap_or(1),
    );
    positional.push(receiver);
    if let Some(items) = value::as_list(args) {
        positional.extend_from_slice(items);
    }
    let mut pairs: Vec<i64> = Vec::new();
    if let Some(mapping) = value::as_dict(kwargs) {
        for (key, item) in mapping.iter() {
            pairs.push(*key);
            pairs.push(*item);
        }
    }
    let pair_roots = heap::root_values(&pairs);
    let result = if pairs.is_empty() {
        crate::builtins::call(function, positional.len(), positional.as_ptr())
    } else {
        crate::builtins::call_kw(
            function,
            positional.len(),
            positional.as_ptr(),
            pairs.len() / 2,
            pairs.as_ptr(),
        )
    };
    heap::release_roots(pair_roots);
    heap::release_roots(roots);
    result
}

/// `method.name` for names the method's own surface does not define: CPython
/// forwards them to the underlying function.
extern "C" fn method_type_getattr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` and the attribute name.
    let method = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let Some(attribute) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    let Some(function) = value::instance_attr(method, "__func__") else {
        return exc::raise_with_message(TYPE_ERROR, "method has no __func__");
    };
    let roots = heap::root_values(&[method, function, name]);
    let result = methods::getattr(function, attribute.as_ptr(), attribute.len());
    heap::release_roots(roots);
    result
}

/// `method == other`: equal functions and the identical bound instance.
///
/// CPython's `method_richcompare` compares the functions with `==` and the
/// instances by identity; anything that is not a method yields
/// `NotImplemented`.
extern "C" fn method_type_eq(argv: *const i64) -> i64 {
    method_type_compare(argv, true)
}

extern "C" fn method_type_ne(argv: *const i64) -> i64 {
    method_type_compare(argv, false)
}

fn method_type_compare(argv: *const i64, equality: bool) -> i64 {
    // SAFETY: the binder passes `self` and `other`.
    let method = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    if value::instance_class_value(other) != Some(method_type_class()) {
        return value::NOT_IMPLEMENTED;
    }
    let (Some(function), Some(receiver)) = (
        value::instance_attr(method, "__func__"),
        value::instance_attr(method, "__self__"),
    ) else {
        return value::NOT_IMPLEMENTED;
    };
    let (Some(other_function), Some(other_receiver)) = (
        value::instance_attr(other, "__func__"),
        value::instance_attr(other, "__self__"),
    ) else {
        return value::NOT_IMPLEMENTED;
    };
    let roots = heap::root_values(&[method, other]);
    let equal = crate::core::ops::rich_equals(function, other_function)
        && receiver == other_receiver;
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    value::bool_value(equal == equality)
}

/// `hash(method)`: CPython hashes the bound instance by identity and the
/// function with `hash()`, then XORs the two.
extern "C" fn method_type_hash(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let method = unsafe { *argv };
    let Some(function) = value::instance_attr(method, "__func__") else {
        return exc::raise_with_message(TYPE_ERROR, "method has no __func__");
    };
    let receiver = value::instance_attr(method, "__self__").unwrap_or(NONE);
    let roots = heap::root_values(&[method, function, receiver]);
    let identity = crate::core::ops::int_result(
        (crate::container::identity_hash(receiver) >> 4) as i64,
    );
    let function_hash = crate::builtins::hash(function);
    let result = if exc::pending() {
        NONE
    } else {
        crate::core::ops::binop(crate::core::ops::OP_BIT_XOR, identity, function_hash)
    };
    heap::release_roots(roots);
    result
}

/// `method.__get__(instance, owner=None)`: like CPython's 3.14 `method`
/// descriptor, the method returns itself.
extern "C" fn method_type_get(argv: *const i64) -> i64 {
    // SAFETY: `self` is the method being retrieved.
    unsafe { *argv }
}

/// `method.attr = value`: method objects have no writable attributes.
extern "C" fn method_type_setattr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, the attribute name and the value.
    let name = unsafe { *argv.add(1) };
    method_type_readonly(name)
}

/// `del method.attr`: method objects have no deletable attributes.
extern "C" fn method_type_delattr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` and the attribute name.
    let name = unsafe { *argv.add(1) };
    method_type_readonly(name)
}

fn method_type_readonly(name: i64) -> i64 {
    let Some(attribute) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    if matches!(attribute, "__func__" | "__self__") {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "readonly attribute");
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "'method' object has no attribute '{attribute}' and no __dict__ for setting new attributes"
        ),
    )
}

/// `repr(method)`: CPython renders `<bound method NAME of RECEIVER>`, using
/// the callable's `__qualname__` and falling back to `__name__`.
extern "C" fn method_type_repr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let method = unsafe { *argv };
    let function = value::instance_attr(method, "__func__").unwrap_or(NONE);
    let receiver = value::instance_attr(method, "__self__").unwrap_or(NONE);
    let roots = heap::root_values(&[method, function, receiver]);
    let name = try_getattr(function, "__qualname__")
        .and_then(value::as_str)
        .map(str::to_string)
        .or_else(|| try_getattr(function, "__name__").and_then(value::as_str).map(str::to_string))
        .unwrap_or_else(|| "?".to_string());
    let rendered = format!("<bound method {name} of {}>", value::repr(receiver));
    heap::release_roots(roots);
    value::str_alloc(rendered)
}

/// Dispatches a native `types` function. Arity is enforced by the central spec.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    if let Some(result) = dynamic_class_attribute_method(function, args) {
        return result;
    }
    if let Some(method) = function.strip_prefix("mappingproxy.") {
        return mappingproxy_method(method, args);
    }
    match function {
        "SimpleNamespace" => {
            if args.len() > 1 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "SimpleNamespace expected at most 1 argument, got {}",
                        args.len()
                    ),
                );
            }
            simple_namespace(args.first().copied().unwrap_or(NONE))
        }
        "prepare_class" => prepare_class(args),
        "CellType" => cell_type_new(args),
        // Native members of the `method` class. Class instantiation reaches
        // `__init__` through the keyword-capable native path, so both dispatch
        // forms are wired.
        "MethodType.__init__" => method_type_init_module(args),
        "MethodType.__call__" => method_type_call_module(args),
        // The class value is materialised through `constant`; a direct
        // module-call spelling constructs one through the same class.
        "MethodType" => {
            let class = method_type_class();
            crate::builtins::call(class, args.len(), args.as_ptr())
        }
        // The mapping proxy is a read-only view over its argument mapping.
        "MappingProxyType" => mappingproxy_new(args),
        "ModuleType.__init__" => module_type_init(args),
        // Native members of the traceback class (see `exc::traceback_class`).
        "TracebackType.__init__" => exc::traceback_init(args),
        "TracebackType.__setattr__" => exc::traceback_setattr(args),
        "TracebackType.__delattr__" => exc::traceback_delattr(args),
        "TracebackType.__eq__" => exc::traceback_eq(args),
        // `types.FunctionType(code, globals, ...)`.
        "FunctionType" => function_type_new(args),
        // `types.UnionType[a, b, ...]` through the module-call path (the
        // subscript spelling goes through [`union_subscript`]).
        "UnionType" => union_new(args),
        "DynamicClassAttribute" => new_dynamic_class_attribute(
            args.first().copied().unwrap_or(NONE),
            args.get(1).copied().unwrap_or(NONE),
            args.get(2).copied().unwrap_or(NONE),
            args.get(3).copied().unwrap_or(NONE),
        ),
        // `types.coroutine(func)`.
        "coroutine" => coroutine_decorator(args.first().copied().unwrap_or(NONE)),
        "new_class" => new_class(args, &[]),
        "get_original_bases" => get_original_bases(args.first().copied().unwrap_or(NONE)),
        "resolve_bases" => resolve_bases(args.first().copied().unwrap_or(NONE)),
        // `SimpleNamespace`'s slot methods are unbound functions when read off
        // the class (`types.SimpleNamespace.__repr__`), so a direct positional
        // call arrives through the module dispatcher without the full-entry
        // trampoline the bound-method path uses.
        "_simple_namespace_repr" => simple_namespace_repr(args.as_ptr()),
        "_simple_namespace_eq" => simple_namespace_eq(args.as_ptr()),
        "_simple_namespace_ne" => simple_namespace_ne(args.as_ptr()),
        "_simple_namespace_replace" => {
            let instance = args.first().copied().unwrap_or(NONE);
            let changes = args.get(1).copied().unwrap_or(NONE);
            let argv = [instance, changes];
            simple_namespace_replace(argv.as_ptr())
        }
        "SimpleNamespace.__init__" => {
            let instance = args.first().copied().unwrap_or(NONE);
            let mapping = args.get(1).copied().unwrap_or(NONE);
            let argv = [instance, mapping, NONE];
            simple_namespace_init(argv.as_ptr())
        }
        _ if wrapper_property_target(function).is_some() => {
            wrapper_property_get(function, args)
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'types' has no attribute '{function}'"),
        ),
    }
}

/// `types.prepare_class(name, bases=(), kwds=None)`.
///
/// CPython's class-creation protocol: copy `kwds`, pop the explicit
/// `metaclass` (or derive `type(bases[0])`, or `type` for no bases), compute
/// the most derived metaclass, then call `meta.__prepare__(name, bases,
/// **kwds)`. Returns `(metaclass, namespace, kwds_without_metaclass)`; the
/// caller keeps ownership of the passed mapping because this copies it.
fn prepare_class(args: &[i64]) -> i64 {
    let name = args.first().copied().unwrap_or(NONE);
    let bases = match args.get(1).copied() {
        Some(value_arg) if value_arg != NONE => value_arg,
        _ => value::tuple_new(Vec::new()),
    };
    let kwds = args.get(2).copied().unwrap_or(NONE);
    prepare_class_namespace(name, bases, kwds).unwrap_or(NONE)
}

/// Shared body of `prepare_class`/`new_class`: returns the
/// `(metaclass, namespace, kwds)` tuple, or `NONE` with a pending exception.
fn prepare_class_namespace(name: i64, bases: i64, kwds: i64) -> Option<i64> {
    let base_items: Vec<i64> = if let Some(items) = value::as_tuple(bases) {
        items.to_vec()
    } else if let Some(items) = value::as_list(bases) {
        items.to_vec()
    } else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "prepare_class() argument 'bases' must be a tuple, not {}",
                value::type_name(bases)
            ),
        );
        return None;
    };
    // `dict(kwds)`: the caller's mapping is never mutated.
    let kwd_pairs: Vec<(i64, i64)> = if kwds == NONE {
        Vec::new()
    } else if let Some(pairs) = value::as_dict(kwds) {
        pairs.to_vec()
    } else {
        let copied = crate::builtins::dict_from(kwds);
        if exc::pending() {
            return None;
        }
        value::as_dict(copied).map(|pairs| pairs.to_vec()).unwrap_or_default()
    };
    let mut roots_source = vec![name, bases, kwds];
    roots_source.extend(base_items.iter().copied());
    let roots = heap::root_values(&roots_source);
    let mut metaclass = NONE;
    let mut forwarded: Vec<(i64, i64)> = Vec::with_capacity(kwd_pairs.len());
    for (key, item) in kwd_pairs {
        if value::as_str(key) == Some("metaclass") {
            metaclass = item;
        } else {
            forwarded.push((key, item));
        }
    }
    // `metaclass=` may arrive as the builtin `type` spelling.
    metaclass = if metaclass == NONE {
        if let Some(&first) = base_items.first() {
            value::type_class(value::normalize_class_base(first))
        } else {
            value::native_type_class()
        }
    } else {
        value::normalize_class_base(metaclass)
    };
    // `_calculate_meta`: the winner must be a (non-strict) subclass of every
    // base's metaclass (and vice versa where it is more derived).
    if value::as_class(metaclass).is_some() {
        for &base in &base_items {
            let base_meta = value::type_class(value::normalize_class_base(base));
            if value::is_subclass_of(metaclass, base_meta) {
                continue;
            }
            if value::is_subclass_of(base_meta, metaclass) {
                metaclass = base_meta;
                continue;
            }
            heap::release_roots(roots);
            exc::raise_with_message(
                TYPE_ERROR,
                "metaclass conflict: the metaclass of a derived class must be a \
                 (non-strict) subclass of the metaclasses of all its bases",
            );
            return None;
        }
    }
    let namespace = if methods::hasattr(metaclass, b"__prepare__".as_ptr(), b"__prepare__".len()) == value::TRUE {
        let prepare = methods::getattr(metaclass, b"__prepare__".as_ptr(), b"__prepare__".len());
        if exc::pending() {
            heap::release_roots(roots);
            return None;
        }
        let prepare_roots = heap::root_values(&[prepare]);
        let arguments = [name, bases];
        // The keyword names are fresh heap strings; root them until the call.
        let mark = heap::root_values(&[]);
        let mut pairs: Vec<i64> = Vec::with_capacity(forwarded.len() * 2);
        for (key, item) in &forwarded {
            let Some(key_name) = value::as_str(*key) else {
                heap::release_roots(mark);
                heap::release_roots(prepare_roots);
                heap::release_roots(roots);
                exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
                return None;
            };
            let name_value = value::str_alloc(key_name.to_string());
            heap::root_values(std::slice::from_ref(&name_value));
            pairs.push(name_value);
            pairs.push(*item);
        }
        let _defining = methods::DefiningClassGuard::enter(metaclass);
        let prepared = crate::builtins::call_kw(
            prepare,
            arguments.len(),
            arguments.as_ptr(),
            forwarded.len(),
            pairs.as_ptr(),
        );
        heap::release_roots(mark);
        heap::release_roots(prepare_roots);
        if exc::pending() {
            heap::release_roots(roots);
            return None;
        }
        prepared
    } else {
        if exc::pending() {
            heap::release_roots(roots);
            return None;
        }
        value::dict_new(Vec::new())
    };
    let forwarded_roots = heap::root_values(&[namespace]);
    let kwds_value = value::dict_new(forwarded);
    heap::release_roots(forwarded_roots);
    let result_roots = heap::root_values(&[metaclass, namespace, kwds_value]);
    let result = value::tuple_new(vec![metaclass, namespace, kwds_value]);
    heap::release_roots(result_roots);
    heap::release_roots(roots);
    Some(result)
}

/// Parameter names of `types.new_class` in declaration order.
const NEW_CLASS_PARAMS: [&str; 4] = ["name", "bases", "kwds", "exec_body"];

/// `types.new_class(name, bases=(), kwds=None, exec_body=None)`: dynamic class
/// creation through the metaclass protocol.
///
/// `kwds` is copied rather than mutated (CPython also leaves the caller's
/// mapping untouched), `metaclass` is popped from it, `exec_body` fills the
/// namespace dict *before* the class exists, and the remaining keywords are
/// forwarded to the metaclass.
///
/// A metaclass that is a class runs Hydro's class-creation protocol
/// (`__prepare__`/`__new__`/`__init__`). A plain callable metaclass — CPython
/// allows one, e.g. `metaclass=some_function` — is invoked directly as
/// `meta(name, bases, ns, **kwds)` and its return value is handed back.
pub(crate) fn new_class(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > NEW_CLASS_PARAMS.len() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "new_class() takes at most 4 arguments ({} given)",
                args.len()
            ),
        );
    }
    let mut slots = [NONE; NEW_CLASS_PARAMS.len()];
    for (index, argument) in args.iter().enumerate() {
        slots[index] = *argument;
    }
    for (name, item) in keywords {
        let Some(index) = NEW_CLASS_PARAMS.iter().position(|param| param == name) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("new_class() got an unexpected keyword argument '{name}'"),
            );
        };
        if slots[index] != NONE {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("new_class() got multiple values for argument '{name}'"),
            );
        }
        slots[index] = *item;
    }
    new_class_impl(slots[0], slots[1], slots[2], slots[3])
}

/// Identity-stable native function for `types.new_class`.
///
/// `module_get_named` normally allocates a fresh native function per access;
/// repeated reads of `types.new_class` are observable (`is` comparisons in
/// generic-model code), so the value is cached in the globals registry.
pub(crate) fn new_class_function() -> i64 {
    if let Some(cached) = globals::registry_get("types.new_class") {
        return cached;
    }
    let function = value::native_function_new("types", "new_class", NEW_CLASS_PARAMS.len());
    globals::registry_set("types.new_class", function);
    function
}

fn new_class_impl(name: i64, bases: i64, kwds: i64, exec_body: i64) -> i64 {
    let Some(name_text) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "new_class() argument 1 must be str, not {}",
                value::type_name(name)
            ),
        );
    };
    let name_text = name_text.to_string();
    let bases_value = if bases == NONE {
        value::tuple_new(Vec::new())
    } else if value::as_tuple(bases).is_some() || value::as_list(bases).is_some() {
        bases
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "new_class() argument 2 must be a tuple, not {}",
                value::type_name(bases)
            ),
        );
    };
    // CPython: `resolved_bases = resolve_bases(bases)`.
    let resolved = resolve_bases(bases_value);
    if exc::pending() {
        return NONE;
    }
    let setup_roots = heap::root_values(&[bases_value, resolved, name, kwds, exec_body]);
    // CPython: `meta, ns, kwds = prepare_class(name, resolved_bases, kwds)`.
    let Some(prepared) = prepare_class_namespace(name, resolved, kwds) else {
        heap::release_roots(setup_roots);
        return NONE;
    };
    let prepared_roots = heap::root_values(&[prepared]);
    let parts = value::as_tuple(prepared)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let (metaclass, namespace, forwarded) = match parts.as_slice() {
        [metaclass, namespace, forwarded] => (*metaclass, *namespace, *forwarded),
        _ => {
            heap::release_roots(prepared_roots);
            heap::release_roots(setup_roots);
            return exc::raise_with_message(TYPE_ERROR, "prepare_class() internal error");
        }
    };
    if exec_body != NONE {
        let _ = crate::builtins::call(exec_body, 1, &namespace as *const i64);
        if exc::pending() {
            heap::release_roots(prepared_roots);
            heap::release_roots(setup_roots);
            return NONE;
        }
    }
    // `if resolved_bases is not bases: ns['__orig_bases__'] = bases`.
    if resolved != bases_value {
        let key = value::str_alloc("__orig_bases__".to_string());
        let key_roots = heap::root_values(&[key]);
        crate::container::dict_set(namespace, key, bases_value);
        heap::release_roots(key_roots);
        if exc::pending() {
            heap::release_roots(prepared_roots);
            heap::release_roots(setup_roots);
            return NONE;
        }
    }
    let forwarded_pairs: Vec<(String, i64)> = value::as_dict(forwarded)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(key, item)| value::as_str(*key).map(|name| (name.to_string(), *item)))
                .collect()
        })
        .unwrap_or_default();
    let resolved_items: Vec<i64> = if let Some(items) = value::as_tuple(resolved) {
        items.to_vec()
    } else if let Some(items) = value::as_list(resolved) {
        items.to_vec()
    } else {
        Vec::new()
    };
    // A class metaclass (including the default native `type`) builds the
    // class through the runtime allocator; `type` itself is passed as `NONE`
    // so the allocator derives it from the bases exactly like `type(...)`.
    if metaclass == NONE || value::as_class(metaclass).is_some() {
        let entries = value::as_dict(namespace)
            .map(|pairs| pairs.to_vec())
            .unwrap_or_default();
        let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(entries.len());
        let mut attrs: Vec<(String, i64)> = Vec::with_capacity(entries.len());
        for (key, item) in entries {
            let Some(attr) = value::as_str(key) else {
                heap::release_roots(prepared_roots);
                heap::release_roots(setup_roots);
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "new_class() namespace keys must be strings",
                );
            };
            if value::as_function(item).is_some() {
                methods.push((attr.to_string(), item, MethodKind::Normal));
            } else {
                attrs.push((attr.to_string(), item));
            }
        }
        // `type('C', (), ns)` records `(object,)`; an empty tuple only
        // reaches the allocator here (no `__mro_entries__` supplied an
        // implicit base).
        let mut class_bases = resolved_items;
        if class_bases.is_empty() {
            class_bases.push(value::object_class());
        }
        let explicit = if value::is_type_class(metaclass) {
            NONE
        } else {
            metaclass
        };
        let created = value::class_new_multi_kw(
            name_text,
            class_bases,
            explicit,
            methods,
            attrs,
            &forwarded_pairs,
        );
        heap::release_roots(prepared_roots);
        heap::release_roots(setup_roots);
        return created;
    }
    if !value::truthy(crate::builtins::callable(metaclass)) {
        heap::release_roots(prepared_roots);
        heap::release_roots(setup_roots);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "new_class() metaclass must be a class or callable, not {}",
                value::type_name(metaclass)
            ),
        );
    }
    // Non-class metaclass: call it exactly like CPython's
    // `meta(name, resolved_bases, ns, **kwds)`.
    let name_value = value::str_alloc(name_text);
    let call_args = [name_value, resolved, namespace];
    let roots = heap::root_values(&call_args);
    let mut pair_args: Vec<i64> = Vec::with_capacity(forwarded_pairs.len() * 2);
    for (key, item) in &forwarded_pairs {
        let key_value = value::str_alloc(key.clone());
        heap::root_values(std::slice::from_ref(&key_value));
        pair_args.push(key_value);
        pair_args.push(*item);
    }
    let result = crate::builtins::call_kw(
        metaclass,
        call_args.len(),
        call_args.as_ptr(),
        forwarded_pairs.len(),
        pair_args.as_ptr(),
    );
    heap::release_roots(roots);
    heap::release_roots(prepared_roots);
    heap::release_roots(setup_roots);
    result
}

/// `types.resolve_bases(bases)`: PEP 560 `__mro_entries__` resolution.
///
/// A base that is already a class (or a builtin type spelling) is kept. Any
/// other value with a `__mro_entries__` hook is called with the *whole*
/// original bases tuple and its result must be a tuple, which is spliced into
/// the base list; `()` removes the base. When nothing changed, the original
/// object is returned unchanged (`types.resolve_bases(x) is x`).
fn resolve_bases(bases: i64) -> i64 {
    let items: Vec<i64> = if bases == NONE {
        Vec::new()
    } else if let Some(items) = value::as_tuple(bases) {
        items.to_vec()
    } else if let Some(items) = value::as_list(bases) {
        items.to_vec()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not iterable", value::type_name(bases)),
        );
    };
    let mark = heap::root_values(&[]);
    heap::root_values(&[bases]);
    heap::root_values(&items);
    let mut new_bases = items.clone();
    let mut updated = false;
    let mut shift: isize = 0;
    for index in 0..items.len() {
        let base = items[index];
        if value::as_class(base).is_some() || value::builtin_type_class(base).is_some() {
            continue;
        }
        let exists = methods::hasattr(
            base,
            b"__mro_entries__".as_ptr(),
            b"__mro_entries__".len(),
        );
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        if exists != value::TRUE {
            continue;
        }
        let hook = methods::getattr(
            base,
            b"__mro_entries__".as_ptr(),
            b"__mro_entries__".len(),
        );
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        let hook_roots = heap::root_values(&[hook]);
        let produced = crate::builtins::call(hook, 1, &bases as *const i64);
        heap::release_roots(hook_roots);
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        let Some(produced_items) = value::as_tuple(produced).map(|items| items.to_vec()) else {
            heap::release_roots(mark);
            return exc::raise_with_message(
                TYPE_ERROR,
                "__mro_entries__ must return a tuple",
            );
        };
        updated = true;
        let start = usize::try_from(index as isize + shift).unwrap_or(0);
        new_bases.splice(start..start.saturating_add(1), produced_items.iter().copied());
        shift += produced_items.len() as isize - 1;
        heap::root_values(&produced_items);
    }
    if !updated {
        heap::release_roots(mark);
        return bases;
    }
    let result = value::tuple_new(new_bases);
    heap::release_roots(mark);
    result
}

/// Keyword-aware `types` dispatch: `DynamicClassAttribute` accepts the four
/// CPython parameter names.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // CPython's `method` constructor is positional-only. The generic native
    // binder offers the declared parameter names, so refuse them here before
    // any argument is consumed.
    if function == "MethodType.__init__" {
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("method() got an unexpected keyword argument '{name}'"),
            );
        }
        return method_type_init_module(args);
    }
    if function == "MethodType.__call__" {
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("method() got an unexpected keyword argument '{name}'"),
            );
        }
        return method_type_call_module(args);
    }
    if function == "new_class" {
        return new_class(args, keywords);
    }
    if function == "SimpleNamespace" {
        if args.len() > 1 {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "SimpleNamespace expected at most 1 argument, got {}",
                    args.len()
                ),
            );
        }
        let namespace = simple_namespace(args.first().copied().unwrap_or(NONE));
        if exc::pending() {
            return NONE;
        }
        for (name, item) in keywords {
            value::instance_setattr(namespace, name.clone(), *item);
        }
        return namespace;
    }
    if function == "prepare_class" {
        let mut bound = args.to_vec();
        for (name, item) in keywords {
            match name.as_str() {
                "name" => {
                    if !bound.is_empty() {
                        bound[0] = *item;
                    } else {
                        bound.push(*item);
                    }
                }
                "bases" => {
                    if bound.len() > 1 {
                        bound[1] = *item;
                    } else {
                        bound.push(*item);
                    }
                }
                "kwds" => {
                    while bound.len() < 2 {
                        bound.push(NONE);
                    }
                    if bound.len() > 2 {
                        bound[2] = *item;
                    } else {
                        bound.push(*item);
                    }
                }
                other => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("prepare_class() got an unexpected keyword argument '{other}'"),
                    )
                }
            }
        }
        if bound.len() < 2 {
            return exc::raise_with_message(
                TYPE_ERROR,
                "prepare_class() missing required arguments",
            );
        }
        return prepare_class(&bound);
    }
    if function == "coroutine" {
        // The generic binder already moved `func=` into the positional slot;
        // a name left here belongs to no parameter of the decorator.
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("coroutine() got an unexpected keyword argument '{name}'"),
            );
        }
        return coroutine_decorator(args.first().copied().unwrap_or(NONE));
    }
    if function != "DynamicClassAttribute" {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'types' has no attribute '{function}'"),
        );
    }
    const PARAMS: [&str; 4] = ["fget", "fset", "fdel", "doc"];
    if args.len() > PARAMS.len() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "DynamicClassAttribute() takes at most 4 arguments ({} given)",
                args.len()
            ),
        );
    }
    let mut slots: [Option<i64>; 4] = [None; 4];
    for (index, argument) in args.iter().enumerate() {
        slots[index] = Some(*argument);
    }
    for (name, item) in keywords {
        let Some(index) = PARAMS.iter().position(|param| param == name) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("DynamicClassAttribute() got an unexpected keyword argument '{name}'"),
            );
        };
        if slots[index].is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("DynamicClassAttribute() got multiple values for argument '{name}'"),
            );
        }
        slots[index] = Some(*item);
    }
    let fget = slots[0].unwrap_or(NONE);
    let fset = slots[1].unwrap_or(NONE);
    let fdel = slots[2].unwrap_or(NONE);
    let doc = slots[3].unwrap_or(NONE);
    new_dynamic_class_attribute(fget, fset, fdel, doc)
}

/// `types.coroutine(func)`: convert a generator-like function into a coroutine
/// function.
///
/// A native coroutine function and a generator function keep their identity,
/// like CPython (which only rewrites the generator's code flags). Any other
/// callable is wrapped by a [`coroutine_decorator_class`] instance so a
/// generator-like *result* becomes a `types._GeneratorWrapper`, exactly the
/// vendored `Lib/types.py` adapter CPython uses for Cython-style generators.
fn coroutine_decorator(func: i64) -> i64 {
    if !value::truthy(crate::builtins::callable(func)) {
        return exc::raise_with_message(TYPE_ERROR, "types.coroutine() expects a callable");
    }
    let is_coroutine = crate::modules::inspect::call("iscoroutinefunction", &[func]);
    if exc::pending() {
        exc::clear();
    } else if value::truthy(is_coroutine) {
        crate::modules::inspect::mark_coroutine_function(func);
        if exc::pending() {
            exc::clear();
        }
        return func;
    }
    let is_generator = crate::modules::inspect::call("isgeneratorfunction", &[func]);
    if exc::pending() {
        exc::clear();
    } else if value::truthy(is_generator) {
        // CPython keeps the generator function object and rewrites its code
        // flags with `CO_ITERABLE_COROUTINE` (0x100). Hydro has no code flag
        // setter on the function record, so installing a code object with that
        // bit set is the observable equivalent: `func.__code__.co_flags`
        // gains the bit while the identity and call behaviour stay unchanged.
        // `CO_COROUTINE` stays clear, so `inspect.iscoroutinefunction` keeps
        // reporting False exactly like CPython.
        mark_iterable_coroutine_function(func);
        return func;
    }
    let instance = value::instance_new(coroutine_decorator_class());
    let roots = heap::root_values(&[instance, func]);
    value::instance_setattr(instance, "__wrapped__".to_string(), func);
    heap::release_roots(roots);
    instance
}

/// `CO_ITERABLE_COROUTINE`: the code flag `types.coroutine` adds to a
/// generator function.
const CO_ITERABLE_COROUTINE: u32 = 0x100;

/// Marks `func` as an iterable-coroutine generator function by installing a
/// code object whose `co_flags` carry `CO_ITERABLE_COROUTINE`.
fn mark_iterable_coroutine_function(func: i64) {
    let mut state = value::function_code_state(func);
    if state.flags & CO_ITERABLE_COROUTINE == 0 {
        state.flags |= CO_ITERABLE_COROUTINE;
        let code = value::code_new(state);
        value::function_set_code(func, code);
    }
}

/// The cached `types._CoroutineDecorator` class: a callable that forwards to
/// the decorated function and adapts a generator-like result.
fn coroutine_decorator_class() -> i64 {
    if let Some(cached) = globals::registry_get("types._CoroutineDecorator") {
        return cached;
    }
    let init = value::native_function_new("types", "_coroutine_decorator_init", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "func".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, coroutine_decorator_init as *const () as usize);
    let call = value::native_function_new("types", "_coroutine_decorator_call", usize::MAX);
    value::function_set_signature(
        call,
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
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(call, coroutine_decorator_call as *const () as usize);
    let class = value::class_new(
        "_CoroutineDecorator".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init),
            ("__call__".to_string(), call),
        ],
    );
    globals::registry_set("types._CoroutineDecorator", class);
    class
}

fn self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

extern "C" fn coroutine_decorator_init(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` then `func`.
    let instance = unsafe { *argv };
    let func = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[instance, func]);
    value::instance_setattr(instance, "__wrapped__".to_string(), func);
    heap::release_roots(roots);
    NONE
}

extern "C" fn coroutine_decorator_call(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, the `*args` list and the `**kwargs`
    // dict.
    let instance = unsafe { *argv };
    let args = unsafe { *argv.add(1) };
    let kwargs = unsafe { *argv.add(2) };
    let Some(func) = value::instance_attr(instance, "__wrapped__") else {
        return exc::raise_with_message(TYPE_ERROR, "coroutine decorator has no target");
    };
    let roots = heap::root_values(&[instance, func, args, kwargs]);
    let positional = value::as_list(args).map(|items| items.to_vec()).unwrap_or_default();
    let mut pairs: Vec<i64> = Vec::new();
    if let Some(mapping) = value::as_dict(kwargs) {
        for (key, item) in mapping.iter() {
            pairs.push(*key);
            pairs.push(*item);
        }
    }
    let pair_roots = heap::root_values(&pairs);
    let result = if pairs.is_empty() {
        crate::builtins::call(func, positional.len(), positional.as_ptr())
    } else {
        crate::builtins::call_kw(
            func,
            positional.len(),
            positional.as_ptr(),
            pairs.len() / 2,
            pairs.as_ptr(),
        )
    };
    heap::release_roots(pair_roots);
    if exc::pending() {
        heap::release_roots(roots);
        return result;
    }
    let wrapped = coroutine_wrap_result(result);
    heap::release_roots(roots);
    wrapped
}

/// Adapts a generator-like call result to a `types._GeneratorWrapper`.
///
/// A native coroutine, a `_GeneratorWrapper` (already decorated), an object
/// implementing `__await__` (a duck coroutine), and a generator already marked
/// `CO_ITERABLE_COROUTINE` pass through unchanged; a duck generator is wrapped.
fn coroutine_wrap_result(result: i64) -> i64 {
    let roots = heap::root_values(&[result]);
    // Generator and coroutine objects are fibers, not class instances, so
    // their kind comes from `type_name`, not `instance_class_name`.
    let kind = value::type_name(result);
    let name = value::instance_class_name(result);
    if matches!(name, Some("_GeneratorWrapper" | "coroutine" | "Coroutine"))
        || kind == "coroutine"
    {
        heap::release_roots(roots);
        return result;
    }
    if try_getattr(result, "__await__").is_some() {
        heap::release_roots(roots);
        return result;
    }
    let is_generator_like = ["send", "throw", "close", "iter", "next"]
        .iter()
        .all(|name| try_getattr(result, &delegation_name(name)).is_some());
    // A plain generator object is wrapped unless it already carries the
    // iterable-coroutine flag on its derived `gi_code`.
    let already_iterable_coroutine =
        kind == "generator" && generator_is_iterable_coroutine(result);
    let wrapped = if is_generator_like && !already_iterable_coroutine {
        generator_wrapper_new(result)
    } else {
        result
    };
    heap::release_roots(roots);
    wrapped
}

fn delegation_name(name: &str) -> String {
    match name {
        "iter" => "__iter__".to_string(),
        "next" => "__next__".to_string(),
        other => other.to_string(),
    }
}

/// `co_flags & CO_ITERABLE_COROUTINE (0x100)` for a generator's `gi_code`.
fn generator_is_iterable_coroutine(generator: i64) -> bool {
    let Some(code) = try_getattr(generator, "gi_code") else {
        return false;
    };
    let Some(flags) = try_getattr(code, "co_flags") else {
        return false;
    };
    value::as_integer(flags).is_some_and(|flags| flags & 0x100 != 0)
}

/// Reads `obj.name` without leaking a pending `AttributeError`.
fn try_getattr(obj: i64, name: &str) -> Option<i64> {
    let roots = heap::root_values(&[obj]);
    let result = methods::getattr(obj, name.as_ptr(), name.len());
    let found = !exc::pending();
    if !found {
        exc::clear();
    }
    heap::release_roots(roots);
    found.then_some(result)
}

/// `types._GeneratorWrapper(gen)`: the vendored `Lib/types.py` adapter around a
/// generator-like object.
fn generator_wrapper_new(gen: i64) -> i64 {
    let instance = value::instance_new(generator_wrapper_class());
    let roots = heap::root_values(&[instance, gen]);
    value::instance_setattr(instance, "__wrapped".to_string(), gen);
    // Generator objects are fibers, so their kind comes from `type_name`.
    let is_generator = value::type_name(gen) == "generator";
    value::instance_setattr(
        instance,
        "__isgen".to_string(),
        value::bool_value(is_generator),
    );
    for attribute in ["__name__", "__qualname__"] {
        let found = try_getattr(gen, attribute).unwrap_or(NONE);
        let found_roots = heap::root_values(&[found]);
        value::instance_setattr(instance, attribute.to_string(), found);
        heap::release_roots(found_roots);
    }
    heap::release_roots(roots);
    instance
}

/// The cached `types._GeneratorWrapper` class.
fn generator_wrapper_class() -> i64 {
    if let Some(cached) = globals::registry_get("types._GeneratorWrapper") {
        return cached;
    }
    let init = value::native_function_new("types", "_generator_wrapper_init", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "gen".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, generator_wrapper_init as *const () as usize);
    let mut methods: Vec<(String, i64)> = vec![
        ("__init__".to_string(), init),
        (
            "__repr__".to_string(),
            wrapper_method(
                "_generator_wrapper_repr",
                &["self"],
                generator_wrapper_repr as *const () as usize,
            ),
        ),
        (
            "__str__".to_string(),
            wrapper_method(
                "_generator_wrapper_str",
                &["self"],
                generator_wrapper_repr as *const () as usize,
            ),
        ),
        (
            "send".to_string(),
            wrapper_method(
                "_generator_wrapper_send",
                &["self", "val"],
                generator_wrapper_send as *const () as usize,
            ),
        ),
        (
            "close".to_string(),
            wrapper_method(
                "_generator_wrapper_close",
                &["self"],
                generator_wrapper_close as *const () as usize,
            ),
        ),
        (
            "__next__".to_string(),
            wrapper_method(
                "_generator_wrapper_next",
                &["self"],
                generator_wrapper_next as *const () as usize,
            ),
        ),
        (
            "__iter__".to_string(),
            wrapper_method(
                "_generator_wrapper_iter",
                &["self"],
                generator_wrapper_iter as *const () as usize,
            ),
        ),
        (
            "__await__".to_string(),
            wrapper_method(
                "_generator_wrapper_await",
                &["self"],
                generator_wrapper_iter as *const () as usize,
            ),
        ),
        (
            "__getattr__".to_string(),
            wrapper_method(
                "_generator_wrapper_getattr",
                &["self", "name"],
                generator_wrapper_getattr as *const () as usize,
            ),
        ),
    ];
    // `throw` accepts optional exception details, so it carries a `*rest`
    // parameter the fixed helper above cannot express.
    let throw = value::native_function_new("types", "_generator_wrapper_throw", usize::MAX);
    value::function_set_signature(
        throw,
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "tp".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "rest".to_string(),
                kind: ParamKind::VarArg,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(throw, generator_wrapper_throw as *const () as usize);
    methods.push(("throw".to_string(), throw));
    // The vendored `Lib/types.py` wrapper exposes the generator introspection
    // slots as properties delegating to the wrapped object. Registering them
    // as properties keeps `dir(wrapper)` complete (`test_types` checks the
    // documented set) while reads stay live.
    let mut attrs = Vec::new();
    for attribute in [
        "gi_code",
        "gi_frame",
        "gi_running",
        "gi_suspended",
        "gi_yieldfrom",
        "cr_code",
        "cr_frame",
        "cr_running",
        "cr_suspended",
        "cr_await",
    ] {
        let getter = value::native_function_new("types", wrapper_property_name(attribute), 1);
        let getter_roots = heap::root_values(std::slice::from_ref(&getter));
        let property = value::property_new(getter, NONE, NONE);
        heap::release_roots(getter_roots);
        attrs.push((attribute.to_string(), property));
    }
    let class = value::class_new_full(
        "_GeneratorWrapper".to_string(),
        NONE,
        methods
            .into_iter()
            .map(|(name, function)| (name, function, MethodKind::Normal))
            .collect(),
        attrs,
    );
    globals::registry_set("types._GeneratorWrapper", class);
    class
}

/// Native function name of one `_GeneratorWrapper` introspection property.
fn wrapper_property_name(attribute: &str) -> &'static str {
    match attribute {
        "gi_code" => "_generator_wrapper_get_gi_code",
        "gi_frame" => "_generator_wrapper_get_gi_frame",
        "gi_running" => "_generator_wrapper_get_gi_running",
        "gi_suspended" => "_generator_wrapper_get_gi_suspended",
        "gi_yieldfrom" => "_generator_wrapper_get_gi_yieldfrom",
        "cr_code" => "_generator_wrapper_get_cr_code",
        "cr_frame" => "_generator_wrapper_get_cr_frame",
        "cr_running" => "_generator_wrapper_get_cr_running",
        "cr_suspended" => "_generator_wrapper_get_cr_suspended",
        "cr_await" => "_generator_wrapper_get_cr_await",
        _ => "_generator_wrapper_get_unknown",
    }
}

/// The wrapped-generator attribute an introspection property delegates to.
fn wrapper_property_target(function: &str) -> Option<&'static str> {
    Some(match function {
        "_generator_wrapper_get_gi_code" | "_generator_wrapper_get_cr_code" => "gi_code",
        "_generator_wrapper_get_gi_frame" | "_generator_wrapper_get_cr_frame" => "gi_frame",
        "_generator_wrapper_get_gi_running" | "_generator_wrapper_get_cr_running" => "gi_running",
        "_generator_wrapper_get_gi_suspended" | "_generator_wrapper_get_cr_suspended" => {
            "gi_suspended"
        }
        "_generator_wrapper_get_gi_yieldfrom" | "_generator_wrapper_get_cr_await" => "gi_yieldfrom",
        _ => return None,
    })
}

fn wrapper_method(name: &'static str, params: &[&str], entry: usize) -> i64 {
    let signature = params
        .iter()
        .map(|parameter| value::ParamMeta {
            name: (*parameter).to_string(),
            kind: ParamKind::Positional,
            default: None,
        })
        .collect();
    let function = value::native_function_new("types", name, usize::MAX);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry);
    function
}

fn wrapper_target(instance: i64) -> Option<i64> {
    value::instance_attr(instance, "__wrapped")
}

/// Reads one introspection property (`gi_code`, `cr_frame`, ...) off the
/// wrapped generator object.
fn wrapper_property_get(function: &str, args: &[i64]) -> i64 {
    let Some(attribute) = wrapper_property_target(function) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'types' has no attribute '{function}'"),
        );
    };
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "_GeneratorWrapper property needs a receiver");
    };
    let Some(target) = wrapper_target(instance) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "wrapper has no target");
    };
    let roots = heap::root_values(&[target]);
    let result = methods::getattr(target, attribute.as_ptr(), attribute.len());
    heap::release_roots(roots);
    result
}

fn wrapper_forward(instance: i64, method: &str, args: &[i64]) -> i64 {
    let Some(target) = wrapper_target(instance) else {
        return exc::raise_with_message(TYPE_ERROR, "_GeneratorWrapper has no target");
    };
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push(target);
    full.extend_from_slice(args);
    let roots = heap::root_values(&full);
    let result = methods::call(
        target,
        method.as_ptr(),
        method.len(),
        args.len(),
        args.as_ptr(),
    );
    heap::release_roots(roots);
    result
}

extern "C" fn generator_wrapper_init(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` then `gen`.
    let instance = unsafe { *argv };
    let gen = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[instance, gen]);
    value::instance_setattr(instance, "__wrapped".to_string(), gen);
    let is_generator = value::type_name(gen) == "generator";
    value::instance_setattr(
        instance,
        "__isgen".to_string(),
        value::bool_value(is_generator),
    );
    let name = try_getattr(gen, "__name__").unwrap_or(NONE);
    let name_roots = heap::root_values(&[name]);
    value::instance_setattr(instance, "__name__".to_string(), name);
    heap::release_roots(name_roots);
    let qualname = try_getattr(gen, "__qualname__").unwrap_or(NONE);
    let qualname_roots = heap::root_values(&[qualname]);
    value::instance_setattr(instance, "__qualname__".to_string(), qualname);
    heap::release_roots(qualname_roots);
    heap::release_roots(roots);
    NONE
}

extern "C" fn generator_wrapper_repr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let _ = unsafe { *argv };
    value::str_alloc("<types._GeneratorWrapper object>".to_string())
}

extern "C" fn generator_wrapper_send(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` then `val`.
    let instance = unsafe { *argv };
    let val = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[instance, val]);
    let result = wrapper_forward(instance, "send", &[val]);
    heap::release_roots(roots);
    result
}

extern "C" fn generator_wrapper_throw(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, `tp` and the `*rest` list.
    let instance = unsafe { *argv };
    let tp = unsafe { *argv.add(1) };
    let rest = unsafe { *argv.add(2) };
    let Some(rest) = value::as_list(rest)
        .or_else(|| value::as_tuple(rest))
    else {
        return exc::raise_with_message(TYPE_ERROR, "throw() rest must be a sequence");
    };
    let mut args = Vec::with_capacity(rest.len() + 1);
    args.push(tp);
    args.extend_from_slice(rest);
    let roots = heap::root_values(&args);
    let result = wrapper_forward(instance, "throw", &args);
    heap::release_roots(roots);
    result
}

extern "C" fn generator_wrapper_close(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let instance = unsafe { *argv };
    let roots = heap::root_values(&[instance]);
    let result = wrapper_forward(instance, "close", &[]);
    heap::release_roots(roots);
    result
}

extern "C" fn generator_wrapper_next(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let instance = unsafe { *argv };
    let roots = heap::root_values(&[instance]);
    let result = wrapper_forward(instance, "__next__", &[]);
    heap::release_roots(roots);
    result
}

extern "C" fn generator_wrapper_iter(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let instance = unsafe { *argv };
    let is_generator = value::instance_attr(instance, "__isgen").is_some_and(value::truthy);
    let target = wrapper_target(instance).unwrap_or(instance);
    if is_generator {
        target
    } else {
        instance
    }
}

extern "C" fn generator_wrapper_getattr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` then the attribute name.
    let instance = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be str");
    };
    let Some(target) = wrapper_target(instance) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "wrapper has no target");
    };
    let roots = heap::root_values(&[target]);
    let result = methods::getattr(target, name.as_ptr(), name.len());
    heap::release_roots(roots);
    result
}

/// `types.get_original_bases(cls, /)`: the class's own `__orig_bases__` when
/// it has one (class-body assignment or a class-level attribute), otherwise
/// `__bases__`. A base-less class reports `(object,)` like CPython's implicit
/// edge. Class creation records the declared bases in `__orig_bases__` when
/// `__mro_entries__` rewrote them, so a special-form base is reported as
/// declared rather than as the classes it expanded into. (A generic alias is
/// still normalized to its origin before class creation, so it reports the
/// origin unless the class namespace recorded the alias itself.)
fn get_original_bases(class: i64) -> i64 {
    // Builtin type spellings (`int`, `list`, ...) name the cached native
    // class; `cls.__dict__`/`__bases__` are read from it, like CPython.
    let class = value::normalize_class_base(class);
    let Some(state) = value::as_class(class) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Expected an instance of type, not '{}'",
                value::type_name(class)
            ),
        );
    };
    if let Some(original) = state
        .attrs
        .iter()
        .find(|(name, _)| name.as_str() == "__orig_bases__")
        .map(|(_, value)| *value)
    {
        return original;
    }
    let original = state
        .overlay
        .snapshot()
        .into_iter()
        .find(|(name, _)| name.as_str() == "__orig_bases__")
        .map(|(_, value)| value);
    if let Some(original) = original {
        return original;
    }
    if state.name == "object" || !state.bases.is_empty() {
        return value::tuple_new(state.bases.clone());
    }
    value::tuple_new(vec![value::object_class()])
}

/// The cached `types.DynamicClassAttribute` class.
pub(crate) fn dynamic_class_attribute_class() -> i64 {
    if let Some(cached) = globals::registry_get("types.DynamicClassAttribute") {
        return cached;
    }
    let mut signature = Vec::with_capacity(5);
    signature.push(value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    });
    for name in ["fget", "fset", "fdel", "doc"] {
        signature.push(value::ParamMeta {
            name: name.to_string(),
            kind: ParamKind::Positional,
            default: Some(NONE),
        });
    }
    let init = value::native_function_new("types", "_dca_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(init, init_dynamic_class_attribute as *const () as usize);
    let get = method_entry(
        "types",
        "_dca_get",
        get_dynamic_class_attribute_entry,
        &["self", "obj", "owner"],
    );
    let set = method_entry(
        "types",
        "_dca_set",
        set_dynamic_class_attribute_entry,
        &["self", "obj", "value"],
    );
    let delete = method_entry(
        "types",
        "_dca_delete",
        delete_dynamic_class_attribute_entry,
        &["self", "obj"],
    );
    let getter = method_entry(
        "types",
        "_dca_getter",
        getter_dynamic_class_attribute_entry,
        &["self", "fget"],
    );
    let setter = method_entry(
        "types",
        "_dca_setter",
        setter_dynamic_class_attribute_entry,
        &["self", "fset"],
    );
    let deleter = method_entry(
        "types",
        "_dca_deleter",
        deleter_dynamic_class_attribute_entry,
        &["self", "fdel"],
    );
    let class = value::class_new_full(
        "DynamicClassAttribute".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("__get__".to_string(), get, MethodKind::Normal),
            ("__set__".to_string(), set, MethodKind::Normal),
            ("__delete__".to_string(), delete, MethodKind::Normal),
            ("getter".to_string(), getter, MethodKind::Normal),
            ("setter".to_string(), setter, MethodKind::Normal),
            ("deleter".to_string(), deleter, MethodKind::Normal),
        ],
        Vec::new(),
    );
    globals::registry_set("types.DynamicClassAttribute", class);
    class
}

/// A native method with a declared signature and full-argv trampoline.
///
/// Descriptor methods are invoked through class binding, which uses the
/// trampoline directly; they are not module-call targets and therefore need
/// no central spec entry.
fn method_entry(
    module: &'static str,
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    params: &[&str],
) -> i64 {
    let function = value::native_function_new(module, name, usize::MAX);
    let signature: Vec<value::ParamMeta> = params
        .iter()
        .map(|param| value::ParamMeta {
            name: (*param).to_string(),
            kind: ParamKind::Positional,
            default: None,
        })
        .collect();
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

extern "C" fn get_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    // SAFETY: the descriptor binder passes `(self, obj, owner)`.
    dynamic_class_attribute_get(unsafe { *argv }, unsafe { *argv.add(1) }, unsafe {
        *argv.add(2)
    })
}

extern "C" fn set_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    // SAFETY: the descriptor binder passes `(self, obj, value)`.
    dynamic_class_attribute_set(unsafe { *argv }, unsafe { *argv.add(1) }, unsafe {
        *argv.add(2)
    })
}

extern "C" fn delete_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    // SAFETY: the descriptor binder passes `(self, obj)`.
    dynamic_class_attribute_delete(unsafe { *argv }, unsafe { *argv.add(1) })
}

extern "C" fn getter_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, function)`.
    dynamic_class_attribute_copy(unsafe { *argv }, 0, unsafe { *argv.add(1) })
}

extern "C" fn setter_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    dynamic_class_attribute_copy(unsafe { *argv }, 1, unsafe { *argv.add(1) })
}

extern "C" fn deleter_dynamic_class_attribute_entry(argv: *const i64) -> i64 {
    dynamic_class_attribute_copy(unsafe { *argv }, 2, unsafe { *argv.add(1) })
}

/// `DynamicClassAttribute.__init__` through the class-call binder.
extern "C" fn init_dynamic_class_attribute(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes `self` then the four parameters.
    let instance = unsafe { *argv };
    let fget = unsafe { *argv.add(1) };
    let fset = unsafe { *argv.add(2) };
    let fdel = unsafe { *argv.add(3) };
    let doc = unsafe { *argv.add(4) };
    initialize_dynamic_class_attribute(instance, fget, fset, fdel, doc)
}

/// `DynamicClassAttribute(fget=None, fset=None, fdel=None, doc=None)`.
fn new_dynamic_class_attribute(fget: i64, fset: i64, fdel: i64, doc: i64) -> i64 {
    let class = dynamic_class_attribute_class();
    let roots = heap::root_values(&[class, fget, fset, fdel, doc]);
    let instance = value::instance_new(class);
    let instance_roots = heap::root_values(&[instance]);
    let result = initialize_dynamic_class_attribute(instance, fget, fset, fdel, doc);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// Stores CPython's descriptor state: the accessors, the effective `__doc__`
/// and the `overwrite_doc` flag.
fn initialize_dynamic_class_attribute(
    instance: i64,
    fget: i64,
    fset: i64,
    fdel: i64,
    doc: i64,
) -> i64 {
    let effective_doc = if doc != NONE {
        doc
    } else if fget != NONE {
        accessor_doc(fget)
    } else {
        NONE
    };
    let is_abstract = if fget == NONE {
        value::FALSE
    } else {
        methods::abstract_flag(fget)
    };
    if exc::pending() {
        return NONE;
    }
    let overwrite_doc = doc == NONE;
    let roots = heap::root_values(&[instance, fget, fset, fdel, effective_doc]);
    for (name, item) in [
        ("fget", fget),
        ("fset", fset),
        ("fdel", fdel),
        ("__doc__", effective_doc),
        ("overwrite_doc", value::bool_value(overwrite_doc)),
        ("__isabstractmethod__", is_abstract),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    heap::release_roots(roots);
    instance
}

/// Reads `obj.__doc__` without leaking a missing attribute as an exception.
fn accessor_doc(obj: i64) -> i64 {
    let doc = methods::getattr(obj, b"__doc__".as_ptr(), "__doc__".len());
    if exc::pending() {
        exc::clear();
        NONE
    } else {
        doc
    }
}

fn dynamic_attribute_slot(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name).unwrap_or(NONE)
}

/// `DynamicClassAttribute.__get__(instance, ownerclass=None)`.
fn dynamic_class_attribute_get(instance: i64, obj: i64, _owner: i64) -> i64 {
    if obj == NONE {
        if value::truthy(dynamic_attribute_slot(instance, "__isabstractmethod__")) {
            return instance;
        }
        return exc::raise_with_message(ATTRIBUTE_ERROR, "");
    }
    let fget = dynamic_attribute_slot(instance, "fget");
    if fget == NONE {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "unreadable attribute");
    }
    let args = [obj];
    let roots = heap::root_values(&[instance, fget]);
    let result = crate::core::builtins::call(fget, args.len(), args.as_ptr());
    heap::release_roots(roots);
    result
}

/// `DynamicClassAttribute.__set__(instance, value)`.
fn dynamic_class_attribute_set(instance: i64, obj: i64, new_value: i64) -> i64 {
    let fset = dynamic_attribute_slot(instance, "fset");
    if fset == NONE {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "can't set attribute");
    }
    let args = [obj, new_value];
    let roots = heap::root_values(&[instance, fset]);
    let result = crate::core::builtins::call(fset, args.len(), args.as_ptr());
    heap::release_roots(roots);
    result
}

/// `DynamicClassAttribute.__delete__(instance)`.
fn dynamic_class_attribute_delete(instance: i64, obj: i64) -> i64 {
    let fdel = dynamic_attribute_slot(instance, "fdel");
    if fdel == NONE {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "can't delete attribute");
    }
    let args = [obj];
    let roots = heap::root_values(&[instance, fdel]);
    let result = crate::core::builtins::call(fdel, args.len(), args.as_ptr());
    heap::release_roots(roots);
    result
}

/// `getter`/`setter`/`deleter`: returns an updated copy of the same (possibly
/// user-derived) descriptor class.
fn dynamic_class_attribute_copy(instance: i64, which: usize, function: i64) -> i64 {
    let mut fget = dynamic_attribute_slot(instance, "fget");
    let mut fset = dynamic_attribute_slot(instance, "fset");
    let mut fdel = dynamic_attribute_slot(instance, "fdel");
    let doc = dynamic_attribute_slot(instance, "__doc__");
    let overwrite_doc = value::truthy(dynamic_attribute_slot(instance, "overwrite_doc"));
    match which {
        0 => fget = function,
        1 => fset = function,
        _ => fdel = function,
    }
    // CPython: `getter` keeps the previous docstring when the new getter has
    // none (only when the descriptor owns its docstring); `setter`/`deleter`
    // carry the current docstring over verbatim.
    let effective_doc = if which == 0 && overwrite_doc {
        let fdoc = accessor_doc(function);
        if fdoc != NONE {
            fdoc
        } else {
            doc
        }
    } else {
        doc
    };
    let class = value::instance_class_value(instance).unwrap_or_else(dynamic_class_attribute_class);
    let roots = heap::root_values(&[class, fget, fset, fdel, effective_doc]);
    let copy = value::instance_new(class);
    let copy_roots = heap::root_values(&[copy]);
    let result = initialize_dynamic_class_attribute(copy, fget, fset, fdel, effective_doc);
    value::instance_setattr(
        copy,
        "overwrite_doc".to_string(),
        value::bool_value(overwrite_doc),
    );
    heap::release_roots(copy_roots);
    heap::release_roots(roots);
    result
}

/// Dispatches the native methods of `DynamicClassAttribute`.
pub(crate) fn dynamic_class_attribute_method(function: &str, args: &[i64]) -> Option<i64> {
    let method = function.strip_prefix("_dca_")?;
    Some(match method {
        "init" => match args {
            [instance, fget, fset, fdel, doc] => {
                initialize_dynamic_class_attribute(*instance, *fget, *fset, *fdel, *doc)
            }
            _ => exc::raise_with_message(TYPE_ERROR, "_dca_init() takes 5 arguments"),
        },
        "get" => match args {
            [instance, obj, owner] => dynamic_class_attribute_get(*instance, *obj, *owner),
            _ => exc::raise_with_message(TYPE_ERROR, "__get__() takes 3 arguments"),
        },
        "set" => match args {
            [instance, obj, new_value] => dynamic_class_attribute_set(*instance, *obj, *new_value),
            _ => exc::raise_with_message(TYPE_ERROR, "__set__() takes 3 arguments"),
        },
        "delete" => match args {
            [instance, obj] => dynamic_class_attribute_delete(*instance, *obj),
            _ => exc::raise_with_message(TYPE_ERROR, "__delete__() takes 2 arguments"),
        },
        "getter" => match args {
            [instance, function] => dynamic_class_attribute_copy(*instance, 0, *function),
            _ => exc::raise_with_message(TYPE_ERROR, "getter() takes 2 arguments"),
        },
        "setter" => match args {
            [instance, function] => dynamic_class_attribute_copy(*instance, 1, *function),
            _ => exc::raise_with_message(TYPE_ERROR, "setter() takes 2 arguments"),
        },
        "deleter" => match args {
            [instance, function] => dynamic_class_attribute_copy(*instance, 2, *function),
            _ => exc::raise_with_message(TYPE_ERROR, "deleter() takes 2 arguments"),
        },
        _ => return None,
    })
}

/// The cached predicate function a descriptor type name resolves to.
///
/// `types.BuiltinFunctionType` and `types.BuiltinMethodType` are the same
/// object in CPython, so both spellings share one cache entry.
fn descriptor_predicate(name: &str) -> i64 {
    let (key, canonical) = match name {
        // `types.BuiltinFunctionType is types.BuiltinMethodType`, and the
        // shared type object's `__name__` is `builtin_function_or_method`.
        "BuiltinFunctionType" | "BuiltinMethodType" | "builtin_function_or_method" => (
            "types.BuiltinMethodType.predicate",
            "builtin_function_or_method",
        ),
        "ClassMethodDescriptorType" => (
            "types.ClassMethodDescriptorType.predicate",
            "ClassMethodDescriptorType",
        ),
        "MethodDescriptorType" => (
            "types.MethodDescriptorType.predicate",
            "MethodDescriptorType",
        ),
        "MethodWrapperType" => ("types.MethodWrapperType.predicate", "MethodWrapperType"),
        "WrapperDescriptorType" => (
            "types.WrapperDescriptorType.predicate",
            "WrapperDescriptorType",
        ),
        other => {
            // Every predicate name is one of the constants above; keep a
            // defensive spelling for a program-level alias.
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("module 'types' has no attribute '{other}'"),
            );
        }
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let function = value::native_function_new("types", canonical, 1);
    let roots = heap::root_values(std::slice::from_ref(&function));
    globals::registry_set(key, function);
    heap::release_roots(roots);
    function
}

/// How a builtin-bound callable is classified for `isinstance`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundCategory {
    /// `str.join`, `list.append`: an unbound method of a builtin type.
    MethodDescriptor,
    /// `''.join`, `[].append`, `int.from_bytes`, `int.__new__`: a method bound
    /// to an instance or a classmethod reached through its type.
    BuiltinMethod,
    /// `object().__str__`, `(42).__lt__`: a slot wrapper bound to an instance.
    MethodWrapper,
}

/// The parameter names a builtin type exposes as classmethods/staticmethods
/// rather than unbound method descriptors.
fn is_type_level_classmethod(method: &str) -> bool {
    matches!(
        method,
        "from_bytes" | "fromhex" | "fromkeys" | "maketrans" | "mro" | "__new__"
    )
}

fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

/// Whether a bound method delegates to a user-defined function.
fn bound_method_is_user(receiver: i64, method: &str) -> bool {
    methods::bound_method_function(receiver, method)
        .and_then(value::as_function)
        .is_some_and(|function| {
            matches!(
                &function.body,
                value::FunctionBody::Wrapper { .. }
                    | value::FunctionBody::Host { .. }
                    | value::FunctionBody::Exec { .. }
            )
        })
}

/// Classifies a `FunctionBody::BoundMethod` value.
fn bound_method_category(receiver: i64, method: &str) -> Option<BoundCategory> {
    if bound_method_is_user(receiver, method) {
        return None;
    }
    // Reached through a builtin type spelling (`str.join`) or a class value:
    // CPython reports an unbound method descriptor, except for the attributes
    // that are classmethods/staticmethods on the type.
    if value::builtin_type_class(receiver).is_some() || value::as_class(receiver).is_some() {
        return Some(if is_type_level_classmethod(method) {
            BoundCategory::BuiltinMethod
        } else {
            BoundCategory::MethodDescriptor
        });
    }
    // An instance of a Hydro class with a native slot (`object().__str__`).
    if value::instance_class_value(receiver).is_some() {
        return Some(if is_dunder(method) {
            BoundCategory::MethodWrapper
        } else {
            BoundCategory::BuiltinMethod
        });
    }
    // A scalar/container receiver (`''.join`, `(42).__lt__`).
    Some(if is_dunder(method) {
        BoundCategory::MethodWrapper
    } else {
        BoundCategory::BuiltinMethod
    })
}

fn value_bound_category(value_arg: i64) -> Option<BoundCategory> {
    let function = value::as_function(value_arg)?;
    match &function.body {
        value::FunctionBody::BoundMethod {
            receiver, method, ..
        } => bound_method_category(*receiver, method),
        _ => None,
    }
}

/// `isinstance(v, types.<descriptor type>)` for the descriptor type names.
fn descriptor_type_matches(value_arg: i64, name: &str) -> bool {
    match name {
        "MethodDescriptorType" => value_bound_category(value_arg)
            == Some(BoundCategory::MethodDescriptor),
        "BuiltinMethodType" | "BuiltinFunctionType" | "builtin_function_or_method" => {
            match value_bound_category(value_arg) {
                Some(BoundCategory::BuiltinMethod) => true,
                None => value::as_function(value_arg).is_some_and(|function| {
                    matches!(
                        &function.body,
                        value::FunctionBody::Native { .. } | value::FunctionBody::Builtin(_)
                    )
                }),
                Some(_) => false,
            }
        }
        "MethodWrapperType" => {
            value_bound_category(value_arg) == Some(BoundCategory::MethodWrapper)
        }
        // `int.__dict__['from_bytes']`: a classmethod descriptor. The runtime
        // binds it to the type it was read through, so both the class object
        // and the builtin type spelling identify the same classmethod.
        "ClassMethodDescriptorType" => match value_bound_category(value_arg) {
            Some(BoundCategory::BuiltinMethod) => value::as_function(value_arg)
                .and_then(|function| match &function.body {
                    value::FunctionBody::BoundMethod {
                        receiver,
                        method,
                        ..
                    } => Some(
                        is_type_level_classmethod(method)
                            && (value::as_class(*receiver).is_some()
                                || value::builtin_type_class(*receiver).is_some()),
                    ),
                    _ => None,
                })
                .unwrap_or(false),
            _ => value::as_descriptor(value_arg).is_some_and(|descriptor| {
                descriptor.kind == value::DescriptorKind::Classmethod
            }),
        },
        // Hydro's wrapper descriptor values are native functions without a
        // distinct class; answering `false` keeps the name a real predicate
        // instead of matching every property object.
        "WrapperDescriptorType" => false,
        _ => false,
    }
}

/// `isinstance` membership for the `types` names that are exposed as module
/// functions (so the module value is the native function, not the class).
pub(crate) fn type_check_target(value_arg: i64, name: &str) -> Option<bool> {
    match name {
        "FunctionType" => Some(value::as_function(value_arg).is_some()),
        "UnionType" => Some(is_union(value_arg)),
        _ if DESCRIPTOR_PREDICATES.contains(&name) => {
            Some(descriptor_type_matches(value_arg, name))
        }
        _ => None,
    }
}

/// The cached `PyCapsule` class, the value `type(capsule)` reports.
///
/// `types.CapsuleType` is CPython's `PyCapsule_Type`: a real type, identical
/// to the type of every capsule object. Capsules created through the C API
/// reach Python as `KIND_CAPSULE` values whose `type_name` is `PyCapsule`, so
/// the cached class of that name is exactly the right object; the identity
/// `type(capsule) is types.CapsuleType` then holds like in CPython.
pub(crate) fn capsule_type_class() -> i64 {
    value::native_class("PyCapsule")
}

/// The cached `function` class.
///
/// Every function value reports this class from `type()`, so
/// `types.FunctionType` must be the same heap value rather than a new class.
///
/// The registry entry is validated on every hit: a class from a previous heap
/// generation (or one whose cell no longer holds a class, for example after a
/// `reset`) is rebuilt instead of being handed out. The returned class is
/// additionally rooted on the calling thread, so the identity cache never
/// depends on a scoped root that an in-flight `release_roots` marker could
/// truncate.
pub(crate) fn function_type_class() -> i64 {
    if let Some(class) = globals::registry_get("types.function") {
        if heap::is_registered_class_named(class, "function") {
            heap::add_thread_root(class);
            return class;
        }
    }
    // `type()` of a function value resolves the runtime's cached `function`
    // class; a throwaway probe avoids exposing a private `value` helper.
    let probe = value::native_function_new("types", "_function_probe", 0);
    let roots = heap::root_values(&[probe]);
    let class = value::type_class(probe);
    heap::release_roots(roots);
    // Root before publishing: a collection on another thread must never see
    // the registry entry before its value is marked reachable.
    heap::add_thread_root(class);
    globals::registry_set("types.function", class);
    class
}

/// `types.FunctionType(code, globals, name=None, argdefs=None, closure=None,
/// kwdefaults=None)`.
///
/// Hydro functions already carry their compiled globals; the constructor can
/// therefore only reproduce a function from another function value. The
/// result is a new delegating callable (a `functools.partial` with no bound
/// arguments). Rebinding `argdefs`/`closure`/`kwdefaults` or accepting a code
/// object requires a reified code type the runtime does not have, so those
/// forms raise a tagged `NotImplementedError` instead of silently ignoring the
/// request.
fn function_type_new(args: &[i64]) -> i64 {
    let code = args.first().copied().unwrap_or(NONE);
    let globals_namespace = args.get(1).copied().unwrap_or(NONE);
    let name = args.get(2).copied().unwrap_or(NONE);
    let argdefs = args.get(3).copied().unwrap_or(NONE);
    let closure = args.get(4).copied().unwrap_or(NONE);
    let kwdefaults = args.get(5).copied().unwrap_or(NONE);
    function_type_from(code, globals_namespace, name, argdefs, closure, kwdefaults)
}

/// The code object form: the body the code was taken from, on new globals.
fn function_from_code_object(
    code: i64,
    globals_namespace: i64,
    name: i64,
    argdefs: i64,
    closure: i64,
    kwdefaults: i64,
) -> i64 {
    if closure != NONE || value::code_freevars(code).unwrap_or(0) != 0 {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "types.FunctionType() cannot bind a closure to a code object",
        );
    }
    let name = value::as_str(name).map(str::to_string);
    let Some(function) = value::function_from_code(code, globals_namespace, name) else {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "types.FunctionType() requires the code object of a Hydro function",
        );
    };
    let roots = crate::heap::root_values(&[function]);
    // CPython takes the defaults from the call, never from the code object.
    value::function_set_defaults(function, argdefs);
    value::function_set_kwdefaults(function, kwdefaults);
    crate::heap::release_roots(roots);
    function
}

fn function_type_from(
    code: i64,
    globals_namespace: i64,
    name: i64,
    argdefs: i64,
    closure: i64,
    kwdefaults: i64,
) -> i64 {
    if globals_namespace != NONE
        && value::as_dict(globals_namespace).is_none()
        && value::as_instance(globals_namespace).is_none()
    {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "FunctionType() globals must be a dict, not {}",
                value::type_name(globals_namespace)
            ),
        );
    }
    if name != NONE && value::as_str(name).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "FunctionType() name must be a str, not {}",
                value::type_name(name)
            ),
        );
    }
    if value::as_code(code).is_some() {
        return function_from_code_object(code, globals_namespace, name, argdefs, closure, kwdefaults);
    }
    if value::as_function(code).is_none() {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "types.FunctionType() requires a Hydro function value as 'code': \
             code objects are not reified by the runtime",
        );
    }
    if argdefs != NONE || closure != NONE || kwdefaults != NONE {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "types.FunctionType() cannot rebind argdefs/closure/kwdefaults: \
             Hydro functions close over their globals at compile time",
        );
    }
    // A new callable forwarding every argument to `code`, matching CPython's
    // distinct-object result without pretending a different globals dict was
    // installed.
    value::partial_new(code, Vec::new())
}

/// The cached `types.UnionType` class of native union values.
///
/// CPython 3.14 unified `typing.Union` and `types.UnionType`: the class is
/// really `typing.Union`, so the reported `__module__`/`__name__` (and the
/// `cannot create 'typing.Union' instances` diagnostic) match. The internal
/// class name stays `UnionType` so the runtime's cheap union gates keep
/// working.
pub(crate) fn union_type_class() -> i64 {
    if let Some(class) = globals::registry_get("types.UnionType") {
        return class;
    }
    let class = value::class_new_full(
        "UnionType".to_string(),
        NONE,
        vec![
            (
                "__repr__".to_string(),
                union_native_method(union_repr_method, 1, "__repr__"),
                MethodKind::Normal,
            ),
            (
                "__str__".to_string(),
                union_native_method(union_repr_method, 1, "__str__"),
                MethodKind::Normal,
            ),
            (
                "__eq__".to_string(),
                union_native_method(union_eq_method, 2, "__eq__"),
                MethodKind::Normal,
            ),
            (
                "__ne__".to_string(),
                union_native_method(union_ne_method, 2, "__ne__"),
                MethodKind::Normal,
            ),
            (
                "__getitem__".to_string(),
                union_native_method(union_getitem_method, 2, "__getitem__"),
                MethodKind::Normal,
            ),
            (
                "__or__".to_string(),
                union_native_method(union_or_method, 2, "__or__"),
                MethodKind::Normal,
            ),
            (
                "__ror__".to_string(),
                union_native_method(union_ror_method, 2, "__ror__"),
                MethodKind::Normal,
            ),
        ],
        vec![(
            "__module__".to_string(),
            value::str_alloc("typing".to_string()),
        )],
    );
    // Rename the class to CPython's `typing.Union`: `__name__` and
    // `__qualname__` are runtime-renamable (the class-body attributes are
    // shadowed by the metatype), and the name is observable through `repr`,
    // `isinstance` diagnostics and `check_disallow_instantiation`.
    for (attribute, length, text) in [
        ("__name__", 8, "Union"),
        ("__qualname__", 12, "Union"),
    ] {
        let text = value::str_alloc(text.to_string());
        let roots = heap::root_values(&[class, text]);
        let _ = methods::setattr(class, attribute.as_ptr(), length, text);
        heap::release_roots(roots);
        if exc::pending() {
            exc::clear();
        }
    }
    globals::registry_set("types.UnionType", class);
    class
}

fn union_native_method(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

/// Whether `v` is a native union value.
pub(crate) fn is_union(v: i64) -> bool {
    // Only instances can be unions; this keeps the registry lookup (which
    // allocates a key) off the scalar fast path of `A | B`.
    let Some(class) = value::instance_class_value(v) else {
        return false;
    };
    union_class(class)
}

/// True when `class` is the runtime's union class. The class keeps the
/// internal name `UnionType` while reporting `typing.Union` to user code, so
/// the gate reads the raw class name instead of `__name__`.
fn union_class(class: i64) -> bool {
    value::as_class(class).is_some_and(|state| state.name == "UnionType")
        && globals::registry_get("types.UnionType") == Some(class)
}

/// Values accepted as union members: classes, `None` (standing for
/// `NoneType`), existing unions, function values and PEP 695 type aliases.
/// Function values act as types in this runtime (`isinstance(x, f)` consults
/// the builtin/native name, and `types.FunctionType` is itself a module
/// function), so both operand orders of `A | B` used by annotation aliases
/// work. `typing.TypeAliasType` instances join so an alias defined with
/// `type X = ...` composes into a union exactly like the class it names.
fn is_union_member(v: i64) -> bool {
    value::as_class(v).is_some()
        || v == NONE
        || value::as_function(v).is_some()
        || is_union(v)
        || crate::modules::typing::is_type_alias_value(v)
        || crate::modules::typing::is_union_member_value(v)
}

/// Appends `value_arg` to `out`, flattening tuple input and the `__args__` of
/// an existing union like CPython's `types.UnionType`.
fn flatten_union_member(value_arg: i64, out: &mut Vec<i64>) {
    if let Some(items) = value::as_tuple(value_arg) {
        for item in items {
            flatten_union_member(*item, out);
        }
        return;
    }
    if is_union(value_arg) {
        if let Some(args) = value::instance_attr(value_arg, "__args__").and_then(value::as_tuple) {
            for item in args {
                flatten_union_member(*item, out);
            }
            return;
        }
    }
    out.push(value_arg);
}

/// Builds `A | B | ...`, flattening tuple/union input and collapsing
/// duplicates and one-element results like CPython's `types.UnionType`.
///
/// Subscription accepts arbitrary members (CPython's `types.UnionType[1, 2]`
/// builds a union of the two ints), so this does not validate them; the
/// `A | B` operator path checks the operand kinds in [`union_binary_or`].
pub(crate) fn union_new(values: &[i64]) -> i64 {
    let mut members: Vec<i64> = Vec::with_capacity(values.len());
    for value_arg in values {
        flatten_union_member(*value_arg, &mut members);
    }
    let mut unique: Vec<i64> = Vec::with_capacity(members.len());
    for member in members {
        if !unique.contains(&member) {
            unique.push(member);
        }
    }
    match unique.len() {
        0 => exc::raise_with_message(TYPE_ERROR, "types.UnionType needs at least one member"),
        1 => unique[0],
        _ => {
            let roots = heap::root_values(&unique);
            let class = union_type_class();
            let instance = value::instance_new(class);
            let args_tuple = value::tuple_new(unique.clone());
            let core = heap::root_values(&[instance, args_tuple]);
            let name = value::str_alloc("Union".to_string());
            let qualname = value::str_alloc("Union".to_string());
            let module = value::str_alloc("typing".to_string());
            let origin = crate::modules::typing::union_origin();
            let parameters = crate::modules::typing::collect_parameters(args_tuple);
            let tail = heap::root_values(&[name, qualname, module, origin, parameters]);
            value::instance_setattr(instance, "__args__".to_string(), args_tuple);
            value::instance_setattr(instance, "__origin__".to_string(), origin);
            value::instance_setattr(instance, "__parameters__".to_string(), parameters);
            value::instance_setattr(instance, "__name__".to_string(), name);
            value::instance_setattr(instance, "__qualname__".to_string(), qualname);
            value::instance_setattr(instance, "__module__".to_string(), module);
            heap::release_roots(tail);
            heap::release_roots(core);
            heap::release_roots(roots);
            instance
        }
    }
}

/// `types.UnionType[index]` for the class-subscript path. Returns `None` when
/// `class` is not the union class so the caller keeps generic-alias behaviour.
pub(crate) fn union_subscript(class: i64, index: i64) -> Option<i64> {
    if !union_class(class) {
        return None;
    }
    let values: Vec<i64> = match value::as_tuple(index) {
        Some(items) => items.to_vec(),
        None => vec![index],
    };
    Some(union_new(&values))
}

/// `A | B` for supported type values; `None` means "not a type union" and the
/// native bitwise path reports its usual `TypeError`.
pub(crate) fn union_binary_or(left: i64, right: i64) -> Option<i64> {
    if !is_union_member(left) || !is_union_member(right) {
        return None;
    }
    let roots = heap::root_values(&[left, right]);
    let result = union_new(&[left, right]);
    heap::release_roots(roots);
    Some(result)
}

fn union_member_text(value_arg: i64) -> String {
    if is_union(value_arg) {
        return union_repr_text(value_arg);
    }
    if value_arg == NONE {
        return "None".to_string();
    }
    if let Some(function) = value::as_function(value_arg) {
        return function.name.clone();
    }
    // Type variables (`~T`), NewTypes (`__main__.NT`) and parameterized
    // aliases (`list[int]`) render through their own `repr`, not the class
    // name.
    if let Some(name) = value::instance_class_name(value_arg) {
        if matches!(
            name,
            "TypeVar"
                | "ParamSpec"
                | "ParamSpecArgs"
                | "ParamSpecKwargs"
                | "TypeVarTuple"
                | "NewType"
                | "_GenericAlias"
                | "_ConcatenateGenericAlias"
        ) {
            return value::repr(value_arg);
        }
    }
    if let Some(name) = value::class_display_name(value_arg) {
        return name.to_string();
    }
    value::repr(value_arg)
}

/// `union == other`: two union values compare equal when their member lists
/// are equal, like CPython's `types.UnionType.__eq__`.
pub(crate) fn union_equals(left: i64, right: i64) -> bool {
    if !is_union(left) || !is_union(right) {
        return false;
    }
    let Some(left_args) = value::instance_attr(left, "__args__").and_then(value::as_tuple) else {
        return false;
    };
    let Some(right_args) = value::instance_attr(right, "__args__").and_then(value::as_tuple) else {
        return false;
    };
    left_args.len() == right_args.len()
        && left_args
            .iter()
            .zip(right_args)
            .all(|(a, b)| container::equals(*a, *b))
}

extern "C" fn union_getitem_method(argv: *const i64) -> i64 {
    // SAFETY: `__getitem__` receives `self` and the index operand.
    let this = unsafe { *argv };
    let index = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[this, index]);
    let result = crate::modules::typing::union_getitem(this, index);
    heap::release_roots(roots);
    result
}

extern "C" fn union_eq_method(argv: *const i64) -> i64 {
    // SAFETY: `__eq__` receives `self` and the other operand.
    let this = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    value::bool_value(union_equals(this, other))
}

extern "C" fn union_ne_method(argv: *const i64) -> i64 {
    // SAFETY: `__ne__` receives `self` and the other operand.
    let this = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    value::bool_value(!union_equals(this, other))
}

fn union_repr_text(union_value: i64) -> String {
    let Some(args) = value::instance_attr(union_value, "__args__") else {
        return "None".to_string();
    };
    let Some(items) = value::as_tuple(args) else {
        return "None".to_string();
    };
    let roots = heap::root_values(&[args]);
    let rendered: Vec<String> = items.iter().map(|item| union_member_text(*item)).collect();
    heap::release_roots(roots);
    rendered.join(" | ")
}

extern "C" fn union_repr_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    value::str_alloc(union_repr_text(this))
}

extern "C" fn union_or_method(argv: *const i64) -> i64 {
    // SAFETY: `__or__` receives `self` and the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    match union_binary_or(left, right) {
        Some(result) => result,
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unsupported operand type(s) for |: '{}' and '{}'",
                value::type_name_of(left),
                value::type_name_of(right)
            ),
        ),
    }
}

extern "C" fn union_ror_method(argv: *const i64) -> i64 {
    // SAFETY: `__ror__` receives `self` and the left operand.
    let this = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    match union_binary_or(other, this) {
        Some(result) => result,
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unsupported operand type(s) for |: '{}' and '{}'",
                value::type_name_of(other),
                value::type_name_of(this)
            ),
        ),
    }
}

/// Identity-stable `types.SimpleNamespace` class.
///
/// `pprint` keys its dispatch table by `_types.SimpleNamespace.__repr__`, so
/// the module value must be a class carrying a `__repr__` member (a module
/// function has no `__repr__` attribute at all). The member is stored as a
/// class attribute rather than a method entry, so every read returns the same
/// function object, which is what a dispatch-table key needs. Its body is the
/// builtin `repr`, so the class-level entry renders a namespace payload the
/// same way `repr(ns)` does.
///
/// Construction stays on the module-call path ([`simple_namespace`]), which
/// returns the native namespace object `argparse` and `pprint` read
/// attributes through. The class exists for the type surface `pprint`,
/// `isinstance` and dispatch tables need.
pub(crate) fn simple_namespace_class() -> i64 {
    const KEY: &str = "types.SimpleNamespace.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let init = namespace_method(
        "SimpleNamespace.__init__",
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "mapping".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
            value::ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
        simple_namespace_init as *const () as usize,
    );
    let repr = namespace_method(
        "_simple_namespace_repr",
        vec![self_parameter()],
        simple_namespace_repr as *const () as usize,
    );
    let eq = namespace_method(
        "_simple_namespace_eq",
        vec![self_parameter(), other_parameter()],
        simple_namespace_eq as *const () as usize,
    );
    let ne = namespace_method(
        "_simple_namespace_ne",
        vec![self_parameter(), other_parameter()],
        simple_namespace_ne as *const () as usize,
    );
    let replace = namespace_method(
        "_simple_namespace_replace",
        vec![
            self_parameter(),
            value::ParamMeta {
                name: "changes".to_string(),
                kind: ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
        simple_namespace_replace as *const () as usize,
    );
    let roots = heap::root_values(&[init, repr, eq, ne, replace]);
    let class = value::class_new_full(
        "SimpleNamespace".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("__repr__".to_string(), repr, MethodKind::Normal),
            // `object.__str__` delegates to `__repr__`; make the slot explicit
            // so `str(ns)` renders the same text without entering the default
            // instance renderer.
            ("__str__".to_string(), repr, MethodKind::Normal),
            ("__eq__".to_string(), eq, MethodKind::Normal),
            ("__ne__".to_string(), ne, MethodKind::Normal),
            ("__replace__".to_string(), replace, MethodKind::Normal),
        ],
        // Defining `__eq__` makes the type unhashable in CPython.
        vec![("__hash__".to_string(), NONE)],
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

fn other_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "other".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn namespace_method(name: &'static str, params: Vec<value::ParamMeta>, entry: usize) -> i64 {
    let function = value::native_function_new("types", name, usize::MAX);
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry);
    function
}

/// `SimpleNamespace(mapping=None, /, **kwargs)`: constructs an instance of the
/// cached class and copies the mapping into its live attribute dictionary.
fn simple_namespace(mapping: i64) -> i64 {
    let class = simple_namespace_class();
    let roots = heap::root_values(&[class]);
    let instance = value::instance_new(class);
    let instance_roots = heap::root_values(std::slice::from_ref(&instance));
    if mapping != NONE {
        apply_namespace_mapping(instance, mapping);
    }
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    instance
}

/// Copies `mapping`'s items into `instance`'s attribute table.
///
/// The argument follows `dict`'s constructor contract (a mapping or an
/// iterable of pairs); using the `dict` builtin keeps `UserDict`, `OrderedDict`
/// and sequence forms uniform with CPython.
fn apply_namespace_mapping(instance: i64, mapping: i64) {
    // A non-dict argument goes through `dict(...)` so sequence-of-pairs and
    // mapping-protocol forms follow CPython's constructor contract.
    let converted = if value::as_dict(mapping).is_some() {
        NONE
    } else {
        let converted = crate::core::builtins::call_builtin(
            hydro_ir::Builtin::Dict,
            1,
            &mapping as *const i64,
        );
        if exc::pending() {
            return;
        }
        converted
    };
    let converted_roots = heap::root_values(&[converted]);
    let source = if converted == NONE { mapping } else { converted };
    let pairs = value::as_dict(source)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    for (key, item) in pairs {
        let Some(name) = value::as_str(key) else {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "SimpleNamespace() attribute names must be str, not {}",
                    value::type_name(key)
                ),
            );
            break;
        };
        let name = name.to_string();
        let roots = heap::root_values(&[instance, item]);
        value::instance_setattr(instance, name, item);
        heap::release_roots(roots);
    }
    heap::release_roots(converted_roots);
}

extern "C" fn simple_namespace_init(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`, the optional mapping and the
    // collected `**kwargs` dictionary.
    let instance = unsafe { *argv };
    let mapping = unsafe { *argv.add(1) };
    let kwargs = unsafe { *argv.add(2) };
    if mapping != NONE {
        apply_namespace_mapping(instance, mapping);
        if exc::pending() {
            return NONE;
        }
    }
    if let Some(pairs) = value::as_dict(kwargs) {
        let snapshot = pairs.to_vec();
        for (key, item) in snapshot {
            let Some(name) = value::as_str(key) else {
                return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
            };
            let name = name.to_string();
            let roots = heap::root_values(&[instance, item]);
            value::instance_setattr(instance, name, item);
            heap::release_roots(roots);
        }
    }
    NONE
}

thread_local! {
    /// `SimpleNamespace` instances whose `repr` is being rendered, so a
    /// namespace that contains itself reports `namespace(...)` like CPython.
    static NAMESPACE_REPR_DEPTH: std::cell::RefCell<std::collections::HashSet<i64>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

struct NamespaceReprGuard(i64);

impl Drop for NamespaceReprGuard {
    fn drop(&mut self) {
        NAMESPACE_REPR_DEPTH.with(|active| {
            active.borrow_mut().remove(&self.0);
        });
    }
}

extern "C" fn simple_namespace_repr(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self`.
    let instance = unsafe { *argv };
    let recursive = NAMESPACE_REPR_DEPTH.with(|active| !active.borrow_mut().insert(instance));
    if recursive {
        return value::str_alloc("namespace(...)".to_string());
    }
    let _guard = NamespaceReprGuard(instance);
    let name = value::instance_class_value(instance)
        .map(|class| {
            if class == simple_namespace_class() {
                "namespace".to_string()
            } else {
                value::class_display_name(class).unwrap_or("namespace").to_string()
            }
        })
        .unwrap_or_else(|| "namespace".to_string());
    let Some(attributes) = value::instance_attributes(instance) else {
        return value::str_alloc(format!("{name}()"));
    };
    let pairs = attributes.snapshot();
    let mut out = String::from(&name);
    out.push('(');
    let mut first = true;
    for (attribute, item) in pairs {
        if attribute.starts_with('\u{0}') {
            continue;
        }
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push_str(&attribute);
        out.push('=');
        out.push_str(&value::repr(item));
    }
    out.push(')');
    value::str_alloc(out)
}

/// True when `other` is a `types.SimpleNamespace` (or subclass) instance.
fn is_simple_namespace_instance(other: i64) -> bool {
    value::as_instance(other)
        .is_some_and(|state| value::class_mro(state.class).contains(&simple_namespace_class()))
}

fn namespace_attributes_equal(left: i64, right: i64) -> bool {
    let (Some(left_attrs), Some(right_attrs)) = (
        value::instance_attributes(left),
        value::instance_attributes(right),
    ) else {
        return false;
    };
    let left_pairs = left_attrs.snapshot();
    let right_pairs = right_attrs.snapshot();
    let visible = |pairs: &[(String, i64)]| -> Vec<(String, i64)> {
        pairs
            .iter()
            .filter(|(name, _)| !name.starts_with('\u{0}'))
            .cloned()
            .collect()
    };
    let left_pairs = visible(&left_pairs);
    let right_pairs = visible(&right_pairs);
    if left_pairs.len() != right_pairs.len() {
        return false;
    }
    left_pairs.iter().all(|(name, item)| {
        right_pairs.iter().any(|(other_name, other_item)| {
            other_name == name && crate::container::equals(*item, *other_item)
        })
    })
}

extern "C" fn simple_namespace_eq(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` and `other`.
    let instance = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    if !is_simple_namespace_instance(other) {
        return value::NOT_IMPLEMENTED;
    }
    value::bool_value(namespace_attributes_equal(instance, other))
}

extern "C" fn simple_namespace_ne(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` and `other`.
    let instance = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    if !is_simple_namespace_instance(other) {
        return value::NOT_IMPLEMENTED;
    }
    value::bool_value(!namespace_attributes_equal(instance, other))
}

/// `SimpleNamespace.__replace__(**changes)`: rebuilds the same class with the
/// current attributes overlaid by `changes`, exactly like `copy.replace`.
extern "C" fn simple_namespace_replace(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` and the collected `**changes` dict.
    let instance = unsafe { *argv };
    let changes = unsafe { *argv.add(1) };
    let Some(class) = value::instance_class_value(instance) else {
        return exc::raise_with_message(TYPE_ERROR, "SimpleNamespace has no class");
    };
    let mut merged: Vec<(String, i64)> = value::instance_attributes(instance)
        .map(|attributes| {
            attributes
                .snapshot()
                .into_iter()
                .filter(|(name, _)| !name.starts_with('\u{0}'))
                .collect()
        })
        .unwrap_or_default();
    if let Some(pairs) = value::as_dict(changes) {
        for (key, item) in pairs.iter().copied() {
            let Some(name) = value::as_str(key) else {
                return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
            };
            if let Some(existing) = merged.iter_mut().find(|(existing, _)| existing.as_str() == name) {
                existing.1 = item;
            } else {
                merged.push((name.to_string(), item));
            }
        }
    }
    // Build the keyword buffer: name strings and values must stay rooted until
    // the class call finishes.
    let roots = heap::root_values(&[class, instance, changes]);
    let mark = heap::root_values(&[]);
    let mut pair_values: Vec<i64> = Vec::with_capacity(merged.len() * 2);
    for (name, item) in &merged {
        let key = value::str_alloc(name.clone());
        heap::root_values(std::slice::from_ref(&key));
        pair_values.push(key);
        pair_values.push(*item);
    }
    let result = crate::builtins::call_kw(
        class,
        0,
        std::ptr::null(),
        merged.len(),
        pair_values.as_ptr(),
    );
    heap::release_roots(mark);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    if !is_simple_namespace_instance(result) {
        let qualname = value::class_qualname(class)
            .unwrap_or_else(|| value::class_display_name(class).unwrap_or("SimpleNamespace"))
            .to_string();
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expect types.SimpleNamespace type, but {qualname}() returned '{}' object",
                value::type_name(result)
            ),
        );
    }
    result
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant: Some(|name| Some(constant(name))),
    getattr: Some(attribute),
    names: Some(names),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// Materialises the members whose module value is a class or a cached
/// function instead of a fresh native function value.
///
/// The order matches the legacy central block: the shared class table first
/// (`DynamicClassAttribute`, `SimpleNamespace`), then the identity-stable
/// `new_class` function, the cached `FunctionType` class and the cached
/// `CellType` class.
fn attribute(name: &str) -> Option<i64> {
    if let Some(class) = class_value("types", name) {
        return Some(class);
    }
    match name {
        "new_class" => Some(new_class_function()),
        "FunctionType" => Some(constant(name)),
        "CellType" => Some(cell_type_class()),
        // The parameterized-alias class (what `isinstance(alias,
        // types.GenericAlias)` and `class Sub(types.GenericAlias)` need).
        "GenericAlias" => Some(generic_alias_subclass()),
        // The vendored `Lib/types.py` adapter class and the C-only capsule
        // type. `CapsuleType` is the real `PyCapsule` class, identical to
        // `type(capsule)`, matching CPython's C-only `PyCapsule_Type`.
        "_GeneratorWrapper" => Some(generator_wrapper_class()),
        "CapsuleType" => Some(capsule_type_class()),
        "__all__" => Some(all_names_list()),
        _ => None,
    }
}

/// `types.__all__`: the exported type names, in CPython's order.
fn all_names_list() -> i64 {
    if let Some(cached) = globals::registry_get("types.__all__.list") {
        return cached;
    }
    const NAMES: &[&str] = &[
        "AsyncGeneratorType",
        "BuiltinFunctionType",
        "BuiltinMethodType",
        "CapsuleType",
        "CellType",
        "ClassMethodDescriptorType",
        "CodeType",
        "CoroutineType",
        "EllipsisType",
        "FrameType",
        "FunctionType",
        "GeneratorType",
        "GenericAlias",
        "GetSetDescriptorType",
        "LambdaType",
        "MappingProxyType",
        "MemberDescriptorType",
        "MethodDescriptorType",
        "MethodType",
        "MethodWrapperType",
        "ModuleType",
        "NoneType",
        "NotImplementedType",
        "SimpleNamespace",
        "TracebackType",
        "UnionType",
        "WrapperDescriptorType",
        "new_class",
        "resolve_bases",
        "prepare_class",
        "get_original_bases",
        "DynamicClassAttribute",
        "coroutine",
    ];
    let items: Vec<i64> = NAMES
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let roots = heap::root_values(&items);
    let list = value::list_new(items);
    let list_roots = heap::root_values(std::slice::from_ref(&list));
    globals::registry_set("types.__all__.list", list);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    list
}

/// Hidden backing-mapping attribute of a `mappingproxy` value.
///
/// Sharing the runtime's generic mapping slot lets `dict(proxy)` and the
/// mapping protocol read the live entries while `isinstance(proxy, dict)`
/// stays false (the value is an instance, not a dict).
const MAPPING_PROXY_STORAGE: &str = value::MAPPING_STORAGE_ATTR;

fn mappingproxy_class() -> i64 {
    const KEY: &str = "types.mappingproxy.class";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let methods = [
        ("mappingproxy.__getitem__", 2),
        ("mappingproxy.__setitem__", 3),
        ("mappingproxy.__delitem__", 2),
        ("mappingproxy.__contains__", 2),
        ("mappingproxy.__iter__", 1),
        ("mappingproxy.__len__", 1),
        ("mappingproxy.__eq__", 2),
        ("mappingproxy.__repr__", 1),
        ("mappingproxy.get", 3),
        ("mappingproxy.keys", 1),
        ("mappingproxy.values", 1),
        ("mappingproxy.items", 1),
        ("mappingproxy.copy", 1),
    ];
    let method_values = methods
        .iter()
        .map(|(name, arity)| {
            (
                name.strip_prefix("mappingproxy.").unwrap_or(name).to_string(),
                value::native_function_new("types", name, *arity),
            )
        })
        .collect();
    let class = value::class_new("mappingproxy".to_string(), NONE, method_values);
    globals::registry_set(KEY, class);
    class
}

fn mappingproxy_new(args: &[i64]) -> i64 {
    let Some(&mapping) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "MappingProxyType() missing required argument 'mapping'",
        );
    };
    if value::as_dict(mapping).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "mappingproxy() argument must be a mapping",
        );
    }
    let instance = value::instance_new(mappingproxy_class());
    let roots = heap::root_values(&[instance, mapping]);
    value::instance_setattr(instance, MAPPING_PROXY_STORAGE.to_string(), mapping);
    heap::release_roots(roots);
    instance
}

fn mappingproxy_method(method: &str, args: &[i64]) -> i64 {
    let instance = args[0];
    let Some(mapping) = value::instance_attr(instance, MAPPING_PROXY_STORAGE) else {
        return exc::raise_with_message(TYPE_ERROR, "mappingproxy storage is missing");
    };
    match method {
        "__getitem__" => container::subscript(mapping, args[1]),
        "__setitem__" | "__delitem__" => exc::raise_with_message(
            TYPE_ERROR,
            "'mappingproxy' object does not support item assignment",
        ),
        "__contains__" => ops::binop(ops::OP_IN, args[1], mapping),
        "__iter__" => {
            let keys = value::as_dict(mapping)
                .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
                .unwrap_or_default();
            crate::iter::iter_new(value::list_new(keys))
        }
        "__len__" => crate::builtins::len(mapping),
        "__eq__" => ops::binop(ops::OP_EQ, mapping, args[1]),
        "__repr__" => value::str_alloc(value::to_string(mapping)),
        "get" => {
            if ops::binop(ops::OP_IN, args[1], mapping) == value::TRUE {
                container::subscript(mapping, args[1])
            } else {
                args.get(2).copied().unwrap_or(NONE)
            }
        }
        "keys" => value::list_new(
            value::as_dict(mapping)
                .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
                .unwrap_or_default(),
        ),
        "values" => value::list_new(
            value::as_dict(mapping)
                .map(|pairs| pairs.iter().map(|(_, item)| *item).collect())
                .unwrap_or_default(),
        ),
        "items" => value::list_new(
            value::as_dict(mapping)
                .map(|pairs| {
                    pairs
                        .iter()
                        .map(|(key, item)| {
                            let roots = heap::root_values(&[*key, *item]);
                            let tuple = value::tuple_new(vec![*key, *item]);
                            heap::release_roots(roots);
                            tuple
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "copy" => value::dict_new(
            value::as_dict(mapping)
                .map(|pairs| pairs.to_vec())
                .unwrap_or_default(),
        ),
        _ => missing_attribute("types", method),
    }
}

/// Extra names `vars(types)` lists beyond the central spec.
fn names() -> &'static [&'static str] {
    &[
        "CellType",
        "GenericAlias",
        "_GeneratorWrapper",
        "CapsuleType",
        "__all__",
    ]
}

#[cfg(test)]
mod tests;

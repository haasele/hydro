//! `_collections_abc` / `collections.abc`: the abstract base class objects.
//!
//! Each name is a real class value created once per heap generation and
//! exposed by both module spellings, so `collections.abc.Mapping is
//! _collections_abc.Mapping` holds within a thread. The classes mirror
//! CPython's single-inheritance projection of the ABC graph: the runtime
//! class model stores one base, so a class whose CPython definition has
//! several bases (`Collection(Sized, Iterable, Container)`) uses the
//! semantically primary one (`Iterable`) and documents the approximation.
//!
//! What works through the normal runtime paths:
//!
//! * `class MyMapping(Mapping): ...` — the class statement takes a native
//!   class value as its base, so `isinstance(instance, Mapping)` and
//!   `issubclass(MyMapping, Mapping)` are true through the ordinary base
//!   chain;
//! * `Mapping.register(WeakSet)` — every ABC is an `abc.ABCMeta` instance
//!   (as in CPython), so `register` is inherited from the metaclass and
//!   records a real virtual-subclass edge in [`crate::modules::abc`]. The
//!   builtin `isinstance`/`issubclass` consult that edge, so a registration
//!   changes later checks; the private `_abc_register` spelling answers
//!   through the same entry point;
//! * the class objects themselves (`Mapping.__name__`, identity, importing).
//!
//! What is deliberately not emulated: the structural `__subclasshook__`
//! bodies of the non-`Buffer` ABCs. The runtime cannot run a Python-level
//! hook implementation, so `isinstance({}, Mapping)` is only `True` after an
//! explicit `Mapping.register(dict)`; it is never inferred structurally.
//!
//! `Buffer` (PEP 688) is special in its hook, not its registration: it is an
//! `ABCMeta` class like every other ABC, it declares the abstract
//! `__buffer__(flags)` hook (`__abstractmethods__` reports `__buffer__`), and
//! it additionally carries `__subclasshook__`, whose structural answer the
//! native `isinstance`/`issubclass` paths reproduce: native exporters
//! (`bytes`, `bytearray`, `memoryview`) and classes declaring `__buffer__`
//! match without a registered edge.
//!
//! The class cache lives in the globals side store under
//! `\0hydro.registry`, which roots every cached class and is cleared by
//! `hydro_runtime_init`, so no class value can survive its heap.

use hydro_ir::{MethodKind, ParamKind};

use super::ModuleDef;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, NOT_IMPLEMENTED_ERROR, TYPE_ERROR};
use crate::heap;
use crate::modules::abc;
use crate::value::{self, FunctionBody, ParamMeta, NONE};

/// Class name and its bases, in declaration order. The runtime class model
/// stores the full base tuple, so `Collection(Sized, Iterable, Container)` and
/// `Sequence(Reversible, Collection)` keep CPython's real ancestry: a native
/// container registered with `MutableSequence` is a `Reversible` through the
/// ordinary class chain, exactly as in `_collections_abc`.
const CLASSES: &[(&str, &[&str])] = &[
    ("Hashable", &[]),
    ("Awaitable", &[]),
    ("Coroutine", &["Awaitable"]),
    ("AsyncIterable", &[]),
    ("AsyncIterator", &["AsyncIterable"]),
    ("AsyncGenerator", &["AsyncIterator"]),
    ("Iterable", &[]),
    ("Iterator", &["Iterable"]),
    ("Generator", &["Iterator"]),
    ("Reversible", &["Iterable"]),
    ("Sized", &[]),
    ("Container", &[]),
    ("Callable", &[]),
    ("Collection", &["Sized", "Iterable", "Container"]),
    ("Set", &["Collection"]),
    ("MutableSet", &["Set"]),
    ("Mapping", &["Collection"]),
    ("MutableMapping", &["Mapping"]),
    ("Sequence", &["Reversible", "Collection"]),
    // `ByteString` is CPython's read-only bytes-sequence ABC: `__getitem__`
    // and `__len__` are abstract, and `__subclasshook__` matches a candidate
    // declaring both (see [`bytestring_class`]).
    ("ByteString", &["Sequence"]),
    ("MutableSequence", &["Sequence"]),
    ("MappingView", &["Sized"]),
    ("KeysView", &["MappingView"]),
    ("ItemsView", &["MappingView"]),
    ("ValuesView", &["MappingView"]),
    // PEP 688. Like every name above this one is an `ABCMeta` instance;
    // `Buffer` additionally declares `__buffer__` and its `__subclasshook__`:
    // see [`buffer_class`].
    ("Buffer", &[]),
];

/// Registry key of the `Buffer` ABC (also its cache key).
const BUFFER_KEY: &str = "collections.abc.Buffer";

/// The bases of `name` (empty when it declares none).
fn base_names(name: &str) -> &'static [&'static str] {
    CLASSES
        .iter()
        .find(|(class, _)| *class == name)
        .map(|(_, bases)| *bases)
        .unwrap_or(&[])
}

fn is_abc(name: &str) -> bool {
    CLASSES.iter().any(|(class, _)| *class == name)
}

/// The native class value a registration target name denotes.
///
/// `array` is not a builtin spelling: its class lives in the `array` module,
/// so it is materialised through the module's own constant hook instead of
/// reaching into the module's internals.
fn native_target(name: &str) -> i64 {
    match name {
        "array" => crate::modules::array_mod::constant("array").unwrap_or(NONE),
        other => value::native_class(other),
    }
}

/// Native containers CPython makes virtual subclasses of `name` when
/// `_collections_abc` is imported (`MutableSequence.register(list)`, ...),
/// plus the structural `__subclasshook__` matches the runtime cannot infer
/// (native types carry no `__getitem__`/`__iter__` in their class namespace).
///
/// The target set is deliberately complete for every ABC a caller can reach
/// first: `from collections.abc import Reversible` alone still observes
/// `isinstance([], Reversible)`.
fn native_registrations(name: &str) -> &'static [&'static str] {
    const SEQUENCES: &[&str] = &[
        "tuple",
        "str",
        "bytes",
        "bytearray",
        "range",
        "memoryview",
        "list",
        "array",
    ];
    const ITERABLES: &[&str] = &[
        "tuple",
        "str",
        "bytes",
        "bytearray",
        "range",
        "memoryview",
        "list",
        "array",
        "dict",
        "set",
        "frozenset",
    ];
    match name {
        "Iterable" | "Sized" | "Container" | "Collection" => ITERABLES,
        "Reversible" => &[
            "tuple",
            "str",
            "bytes",
            "bytearray",
            "range",
            "memoryview",
            "list",
            "array",
            "dict",
        ],
        "Sequence" => SEQUENCES,
        "ByteString" => &["bytes", "bytearray"],
        "MutableSequence" => &["list", "bytearray", "array"],
        "Mapping" | "MutableMapping" => &["dict"],
        "Set" => &["frozenset"],
        "MutableSet" => &["set"],
        _ => &[],
    }
}

/// Records the native virtual-subclass edges for a freshly created ABC.
fn register_native_subclasses(name: &str, class: i64) {
    for target in native_registrations(name) {
        let subclass = native_target(target);
        if subclass == NONE || subclass == class {
            continue;
        }
        let _ = abc::register_from_method(&[class, subclass]);
    }
}

/// Returns (creating on first use) the class object for `name`.
fn class_for(name: &str) -> i64 {
    if name == "Buffer" {
        return buffer_class();
    }
    if name == "ByteString" {
        return bytestring_class();
    }
    let key = format!("collections.abc.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let bases = base_names(name)
        .iter()
        .map(|&base| class_for(base))
        .collect::<Vec<_>>();
    // Every ABC is an `ABCMeta` instance, exactly like CPython: `register` is
    // not stored in the class namespace but inherited from the metaclass, so
    // `Mapping.register(X)` binds `Mapping` and records into the single
    // virtual-subclass registry in [`abc`] (`__abstractmethods__` is reported
    // the same way). The metaclass object itself is cached in the process-wide
    // registry, so no thread creates a second one.
    let metaclass = abc::constant("ABCMeta");
    let mut roots_source = bases.clone();
    roots_source.push(metaclass);
    // `bases` and `metaclass` are referenced only by this Rust frame until the
    // class owns them, so root them across the allocation.
    let roots = heap::root_values(&roots_source);
    let class = value::class_new_multi(name.to_string(), bases, metaclass, Vec::new(), Vec::new());
    heap::release_roots(roots);
    // Publish the class before any further allocation: the registry roots it
    // for the rest of the heap generation.
    globals::registry_set(&key, class);
    // Native containers are virtual subclasses in `_collections_abc`; recording
    // them here makes `isinstance([], Sequence)` and its siblings answer like
    // CPython without a Python-level `__subclasshook__`.
    register_native_subclasses(name, class);
    class
}

/// Returns (creating on first use) the `collections.abc.Buffer` class.
///
/// `Buffer` is an `ABCMeta` class like every other ABC (so `register` comes
/// from the metaclass), but its contract is also enforceable structurally: it
/// declares the abstract `__buffer__(flags)` hook and its `__subclasshook__`
/// answers structurally.
///
/// CPython implements the hook as `_check_methods(C, "__buffer__")`; the
/// runtime cannot run Python-level `__subclasshook__` implementations, so the
/// same rule is honoured natively by [`buffer_subclass_supported`] and the
/// builtin `isinstance`/`issubclass` paths. Native exporters (`bytes`,
/// `bytearray`, `memoryview`) satisfy it without a registered edge and without
/// carrying a Python-level `__buffer__` method.
fn buffer_class() -> i64 {
    if let Some(cached) = globals::registry_get(BUFFER_KEY) {
        return cached;
    }
    let base = abc::constant("ABC");
    let buffer = value::native_function_new("_collections_abc", "_abc_buffer", 2);
    let subclasshook =
        value::native_function_new("_collections_abc", "_abc_buffer_subclasshook", 2);
    // `Buffer.__buffer__` is `@abstractmethod`, so `__abstractmethods__`
    // reports it exactly as CPython does.
    abc::mark_abstract(buffer);
    // `__slots__ = ()`, as in CPython's definition.
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[base, buffer, subclasshook, slots]);
    let methods = vec![
        ("__buffer__".to_string(), buffer, MethodKind::Normal),
        (
            "__subclasshook__".to_string(),
            subclasshook,
            MethodKind::Classmethod,
        ),
    ];
    let attrs = vec![("__slots__".to_string(), slots)];
    let class = value::class_new_multi("Buffer".to_string(), vec![base], NONE, methods, attrs);
    heap::release_roots(roots);
    globals::registry_set(BUFFER_KEY, class);
    class
}

/// Whether `class` is the runtime's `collections.abc.Buffer` class.
///
/// The registry lookup performs no allocation: before `Buffer` is materialised
/// no value can name it, so a missing entry is a truthful "no".
pub(crate) fn is_buffer_class(class: i64) -> bool {
    globals::registry_get(BUFFER_KEY) == Some(class)
}

/// Whether `value` is a native buffer exporter (`bytes`, `bytearray`,
/// `memoryview`).
pub(crate) fn is_native_buffer_type(value: i64) -> bool {
    if let Some(function) = value::as_function(value) {
        if let FunctionBody::Builtin(builtin) = &function.body {
            return matches!(builtin.name(), "bytes" | "bytearray" | "memoryview");
        }
    }
    value::is_cached_type_class(value)
        && matches!(
            value::class_display_name(value),
            Some("bytes" | "bytearray" | "memoryview")
        )
}

/// `Buffer.__subclasshook__(C)` natively: `C` supports the buffer protocol
/// when it is a native exporter or declares `__buffer__` in its MRO.
pub(crate) fn buffer_subclass_supported(subclass: i64) -> bool {
    is_native_buffer_type(subclass) || value::class_lookup(subclass, "__buffer__").is_some()
}

/// `isinstance(value, Buffer)` for the structural (unregistered) case.
///
/// The virtual-subclass registry is consulted by the caller first; this covers
/// native exporters and user classes that declare `__buffer__` without
/// inheriting from `Buffer` (CPython's `__subclasshook__` behaviour).
pub(crate) fn buffer_instance_supported(value: i64) -> bool {
    if value::as_bytearray(value).is_some()
        || value::as_bytes(value).is_some()
        || value::as_memoryview(value).is_some()
    {
        return true;
    }
    let Some(instance) = value::as_instance(value) else {
        return false;
    };
    value::class_lookup(instance.class, "__buffer__").is_some()
}

/// Registry key of the `ByteString` ABC (also its cache key).
const BYTESTRING_KEY: &str = "collections.abc.ByteString";

/// `ByteString.__getitem__`/`__len__` abstract bodies and its structural hook.
///
/// The functions carry a signature plus a concrete entry so calls bypass the
/// central `_collections_abc` spec table, which only declares the `register`,
/// `__buffer__` and `__subclasshook__` bodies.
extern "C" fn bytestring_getitem_entry(_argv: *const i64) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "ByteString.__getitem__ is abstract and cannot be called directly",
    )
}

extern "C" fn bytestring_len_entry(_argv: *const i64) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "ByteString.__len__ is abstract and cannot be called directly",
    )
}

extern "C" fn bytestring_subclasshook_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `cls` and `candidate`.
    let candidate = unsafe { *argv.add(1) };
    value::bool_value(bytestring_subclass_supported(candidate))
}

/// `ByteString.__subclasshook__(C)` natively: `C` matches when it declares
/// both `__getitem__` and `__len__` (`_check_methods(C, "__getitem__",
/// "__len__")` in CPython).
fn bytestring_subclass_supported(subclass: i64) -> bool {
    value::class_lookup(subclass, "__getitem__").is_some()
        && value::class_lookup(subclass, "__len__").is_some()
}

/// Returns (creating on first use) the `collections.abc.ByteString` class.
fn bytestring_class() -> i64 {
    if let Some(cached) = globals::registry_get(BYTESTRING_KEY) {
        return cached;
    }
    let base = class_for("Sequence");
    let getitem = value::native_function_new("_collections_abc", "ByteString.__getitem__", 2);
    let len = value::native_function_new("_collections_abc", "ByteString.__len__", 1);
    let hook = value::native_function_new("_collections_abc", "ByteString.__subclasshook__", 2);
    let self_param = || ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    };
    value::function_set_signature(getitem, vec![self_param(), self_param()]);
    value::function_set_full_entry(getitem, bytestring_getitem_entry as *const () as usize);
    value::function_set_signature(len, vec![self_param()]);
    value::function_set_full_entry(len, bytestring_len_entry as *const () as usize);
    value::function_set_signature(
        hook,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "candidate".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(hook, bytestring_subclasshook_entry as *const () as usize);
    // CPython declares both methods abstract and `__slots__ = ()`.
    abc::mark_abstract(getitem);
    abc::mark_abstract(len);
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[base, getitem, len, hook, slots]);
    let methods = vec![
        ("__getitem__".to_string(), getitem, MethodKind::Normal),
        ("__len__".to_string(), len, MethodKind::Normal),
        (
            "__subclasshook__".to_string(),
            hook,
            MethodKind::Classmethod,
        ),
    ];
    let attrs = vec![("__slots__".to_string(), slots)];
    let class = value::class_new_multi("ByteString".to_string(), vec![base], NONE, methods, attrs);
    heap::release_roots(roots);
    globals::registry_set(BYTESTRING_KEY, class);
    register_native_subclasses("ByteString", class);
    class
}

/// `Buffer.__buffer__(self, flags)`: the abstract body, which raises like
/// CPython's `raise NotImplementedError`.
fn buffer_method(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "Buffer.__buffer__ is abstract and cannot be called directly",
    )
}

/// `Buffer.__subclasshook__(cls, candidate)`: the native structural check.
fn buffer_subclasshook(args: &[i64]) -> i64 {
    let Some(&candidate) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "Buffer.__subclasshook__() takes 2 arguments");
    };
    value::bool_value(buffer_subclass_supported(candidate))
}

/// Materialises a `collections.abc` / `_collections_abc` constant.
pub(crate) fn constant(name: &str) -> i64 {
    if is_abc(name) {
        return class_for(name);
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module 'collections.abc' has no attribute '{name}'"),
    )
}

/// Dispatches a native `_collections_abc` function.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // `ABCMeta.register` body. `X.register(Y)` on a class reaches it
        // through the metaclass with `[X, Y]`; this private spelling forwards
        // to the same registry instead of keeping a second one.
        "_abc_register" => abc::register_from_method(args),
        "_abc_buffer" => buffer_method(args),
        "_abc_buffer_subclasshook" => buffer_subclasshook(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'collections.abc' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant_module: Some(constant_module),
    ..ModuleDef::EMPTY
};

/// `collections.abc.abc` resolves to the nested module itself.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if module == "collections.abc" && name == "abc" {
        return Some(crate::modules::collections_abc_module());
    }
    Some(constant(name))
}

#[cfg(test)]
mod tests;

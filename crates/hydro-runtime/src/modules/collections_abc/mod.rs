//! `_collections_abc` / `collections.abc`: the abstract base class objects.
//!
//! Each name is a real class value created once per heap generation and
//! exposed by both module spellings, so `collections.abc.Mapping is
//! _collections_abc.Mapping` holds within a thread. The classes mirror
//! CPython's single-inheritance projection of the ABC graph: the runtime
//! class model stores one base, so a class whose CPython definition has
//! several bases (`Collection(Sized, Iterable, Container)`) uses the
//! semantically primary one (`Iterable`) and documents the approximation.
//! The mapping views (`KeysView`/`ItemsView`) are the exception: they keep
//! CPython's real `Set` second base so they inherit the set mixins.
//!
//! The concrete methods CPython defines in Python on `Mapping`,
//! `MutableMapping`, `Set`, `MutableSet`, `Sequence` and the mapping views are
//! installed as native bodies ([`mixin_methods`]). They dispatch through the
//! subclass's abstract methods (`__getitem__`, `__setitem__`, `__delitem__`,
//! `__iter__`, `__len__`, `__contains__`, `add`, `discard`) exactly like the
//! Python-level implementations in `_collections_abc.py`, so a user subclass
//! implemented in Hydro inherits `get`/`keys`/`items`/`values`/`__eq__`,
//! `clear`/`update`/`pop`/`popitem`/`setdefault`, the set comparisons and
//! operators, and `index`/`count`/`__iter__`/`__reversed__`.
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
//! The structural `__subclasshook__` bodies CPython defines in
//! `_collections_abc.py` (`Iterable`, `Iterator`, `Sized`, `Container`,
//! `Collection`, `Sequence`'s parents, the async protocol classes, ...) are
//! reproduced natively by one shared hook (see [`STRUCTURAL_HOOKS`]); the
//! native types CPython registers (`Sequence.register(tuple)`,
//! `MutableMapping.register(dict)`, the iterator classes, ...) are recorded
//! as virtual edges when the ABC is created, so `isinstance({}, Mapping)` and
//! `isinstance(iter([]), Iterator)` agree with CPython.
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
use crate::builtins;
use crate::container;
use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, INDEX_ERROR, KEY_ERROR, NOT_IMPLEMENTED_ERROR, TYPE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::iter;
use crate::methods;
use crate::modules::abc;
use crate::ops;
use crate::value::{self, FunctionBody, ParamMeta, NONE};

mod specs;

use specs::function_spec;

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
    ("KeysView", &["MappingView", "Set"]),
    ("ItemsView", &["MappingView", "Set"]),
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

/// The ABCs whose CPython definitions carry a structural `__subclasshook__`,
/// with the methods `_check_methods` requires.
///
/// Only these classes get the inherited native hook: `Mapping`, `Sequence`,
/// `Set` and the other classes without a hook fall through to the virtual
/// registrations below, exactly like `_collections_abc.py`.
const STRUCTURAL_HOOKS: &[(&str, &[&str])] = &[
    ("Hashable", &["__hash__"]),
    ("Awaitable", &["__await__"]),
    ("Coroutine", &["__await__", "send", "throw", "close"]),
    ("AsyncIterable", &["__aiter__"]),
    ("AsyncIterator", &["__aiter__", "__anext__"]),
    (
        "AsyncGenerator",
        &["__aiter__", "__anext__", "asend", "athrow", "aclose"],
    ),
    ("Iterable", &["__iter__"]),
    ("Iterator", &["__iter__", "__next__"]),
    ("Reversible", &["__reversed__", "__iter__"]),
    (
        "Generator",
        &["__iter__", "__next__", "send", "throw", "close"],
    ),
    ("Sized", &["__len__"]),
    ("Container", &["__contains__"]),
    ("Collection", &["__len__", "__iter__", "__contains__"]),
    ("Callable", &["__call__"]),
];

fn structural_hook_methods(name: &str) -> Option<&'static [&'static str]> {
    STRUCTURAL_HOOKS
        .iter()
        .find(|(class, _)| *class == name)
        .map(|(_, methods)| *methods)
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
        "Iterator" => &["iterator"],
        "Generator" => &["generator"],
        "Coroutine" => &["coroutine"],
        "AsyncGenerator" => &["async_generator"],
        "KeysView" => &["dict_keys"],
        "ItemsView" => &["dict_items"],
        "ValuesView" => &["dict_values"],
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
///
/// Besides the base chain, a class gets CPython's concrete mixin methods as
/// native bodies (see [`mixin_methods`]); they dispatch through the abstract
/// methods of the subclass (`__getitem__`, `__setitem__`, `__delitem__`,
/// `__iter__`, `__len__`, `__contains__`) exactly like the Python-level
/// implementations in `_collections_abc`.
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
    // The bases are rooted by the registry, but the method values built below
    // are not: root every one until the class owns them.
    let mut roots = vec![heap::root_values(&bases), heap::root_values(&[metaclass])];
    let mut methods = Vec::new();
    for &(method, native) in mixin_methods(name) {
        let function = value::native_function_new("_collections_abc", native, specs::min_args(native));
        roots.push(heap::root_values(std::slice::from_ref(&function)));
        methods.push((method.to_string(), function, method_kind(native)));
    }
    // CPython's `_collections_abc` defines `__subclasshook__` on exactly the
    // classes in `STRUCTURAL_HOOKS`; the native body reproduces
    // `_check_methods` (and its `NotImplemented` answer) generically.
    if structural_hook_methods(name).is_some() {
        let hook =
            value::native_function_new("_collections_abc", "_abc_collections_subclasshook", 2);
        roots.push(heap::root_values(std::slice::from_ref(&hook)));
        methods.push((
            "__subclasshook__".to_string(),
            hook,
            MethodKind::Classmethod,
        ));
    }
    // CPython's `_collections_abc` gives exactly `Iterable` and `Container`
    // `__class_getitem__ = classmethod(types.GenericAlias)`; every other ABC
    // inherits it, which is what makes `Mapping[str, T]` a generic base and
    // `class M(Mapping[str, T]): ...; M[int]` subscriptable.
    if matches!(name, "Iterable" | "Container") {
        let hook = value::native_function_new("_collections_abc", "_abc_class_getitem", 2);
        roots.push(heap::root_values(std::slice::from_ref(&hook)));
        methods.push((
            "__class_getitem__".to_string(),
            hook,
            MethodKind::Classmethod,
        ));
    }
    let class = value::class_new_multi(name.to_string(), bases, metaclass, methods, Vec::new());
    for root in roots.into_iter().rev() {
        heap::release_roots(root);
    }
    // Publish the class before any further allocation: the registry roots it
    // for the rest of the heap generation.
    globals::registry_set(&key, class);
    // Native containers are virtual subclasses in `_collections_abc`; recording
    // them here makes `isinstance([], Sequence)` and its siblings answer like
    // CPython without a Python-level `__subclasshook__`.
    register_native_subclasses(name, class);
    class
}

/// Virtual-subclass edges CPython installs when `_collections_abc` is
/// imported: the builtin sequence/mapping/set types are registered under the
/// ABCs they structurally satisfy, so `isinstance([], Sequence)` and
/// `isinstance({}, Mapping)` answer `True` without an explicit
/// `MutableSequence.register(list)` by user code.
///
/// The cache key lives in the per-heap globals registry, so a new heap
/// generation installs the edges again. The key is published before the
/// registrations to keep a re-entrant `constant()` from repeating them.
fn register_builtin_edges() {
    const KEY: &str = "collections.abc.builtin_edges";
    if globals::registry_get(KEY).is_some() {
        return;
    }
    globals::registry_set(KEY, value::TRUE);
    let edges: &[(&str, &[&str])] = &[
        ("Sequence", &["tuple", "str", "range", "memoryview"]),
        ("ByteString", &["bytes", "bytearray"]),
        ("MutableSequence", &["list", "bytearray"]),
        ("Mapping", &["dict"]),
        ("MutableMapping", &["dict"]),
        ("Set", &["set", "frozenset"]),
        ("MutableSet", &["set"]),
    ];
    for &(abc_name, builtins) in edges {
        let abc = class_for(abc_name);
        for &builtin in builtins {
            let class = value::native_class(builtin);
            abc::register_from_method(&[abc, class]);
        }
    }
}

/// The method name (`(method, native body)`) pairs installed on `name`.
fn mixin_methods(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "Mapping" => MAPPING_METHODS,
        "MutableMapping" => MUTABLE_MAPPING_METHODS,
        "Set" => SET_METHODS,
        "MutableSet" => MUTABLE_SET_METHODS,
        "Sequence" => SEQUENCE_METHODS,
        "MutableSequence" => MUTABLE_SEQUENCE_METHODS,
        "MappingView" => MAPPING_VIEW_METHODS,
        "KeysView" => KEYS_VIEW_METHODS,
        "ItemsView" => ITEMS_VIEW_METHODS,
        "ValuesView" => VALUES_VIEW_METHODS,
        _ => &[],
    }
}

/// `_from_iterable` is a classmethod in CPython; every other native mixin is an
/// ordinary method.
fn method_kind(native: &str) -> MethodKind {
    if native.ends_with("_from_iterable") {
        MethodKind::Classmethod
    } else {
        MethodKind::Normal
    }
}

/// CPython `Mapping` mixins (`_collections_abc.py`).
const MAPPING_METHODS: &[(&str, &str)] = &[
    ("get", "_abc_mapping_get"),
    ("__contains__", "_abc_mapping_contains"),
    ("keys", "_abc_mapping_keys"),
    ("items", "_abc_mapping_items"),
    ("values", "_abc_mapping_values"),
    ("__eq__", "_abc_mapping_eq"),
    ("__ne__", "_abc_mapping_ne"),
];

/// CPython `MutableMapping` mixins.
const MUTABLE_MAPPING_METHODS: &[(&str, &str)] = &[
    ("pop", "_abc_mutablemapping_pop"),
    ("popitem", "_abc_mutablemapping_popitem"),
    ("clear", "_abc_mutablemapping_clear"),
    ("update", "_abc_mutablemapping_update"),
    ("setdefault", "_abc_mutablemapping_setdefault"),
];

/// CPython `Set` mixins. The reflected spellings are aliases of the same body.
const SET_METHODS: &[(&str, &str)] = &[
    ("__le__", "_abc_set_le"),
    ("__lt__", "_abc_set_lt"),
    ("__gt__", "_abc_set_gt"),
    ("__ge__", "_abc_set_ge"),
    ("__eq__", "_abc_set_eq"),
    ("__ne__", "_abc_set_ne"),
    ("_from_iterable", "_abc_set_from_iterable"),
    ("__and__", "_abc_set_and"),
    ("__rand__", "_abc_set_and"),
    ("__or__", "_abc_set_or"),
    ("__ror__", "_abc_set_or"),
    ("__sub__", "_abc_set_sub"),
    ("__rsub__", "_abc_set_rsub"),
    ("__xor__", "_abc_set_xor"),
    ("__rxor__", "_abc_set_xor"),
    ("isdisjoint", "_abc_set_isdisjoint"),
];

/// CPython `MutableSet` mixins.
const MUTABLE_SET_METHODS: &[(&str, &str)] = &[
    ("remove", "_abc_mutableset_remove"),
    ("pop", "_abc_mutableset_pop"),
    ("clear", "_abc_mutableset_clear"),
    ("__ior__", "_abc_mutableset_ior"),
    ("__iand__", "_abc_mutableset_iand"),
    ("__ixor__", "_abc_mutableset_ixor"),
    ("__isub__", "_abc_mutableset_isub"),
];

/// CPython `Sequence` mixins.
const SEQUENCE_METHODS: &[(&str, &str)] = &[
    ("__iter__", "_abc_sequence_iter"),
    ("__contains__", "_abc_sequence_contains"),
    ("__reversed__", "_abc_sequence_reversed"),
    ("index", "_abc_sequence_index"),
    ("count", "_abc_sequence_count"),
];

/// CPython `MutableSequence` mixins.
const MUTABLE_SEQUENCE_METHODS: &[(&str, &str)] = &[
    ("append", "_abc_mutablesequence_append"),
    ("clear", "_abc_mutablesequence_clear"),
    ("reverse", "_abc_mutablesequence_reverse"),
    ("extend", "_abc_mutablesequence_extend"),
    ("pop", "_abc_mutablesequence_pop"),
    ("remove", "_abc_mutablesequence_remove"),
    ("__iadd__", "_abc_mutablesequence_iadd"),
];

/// CPython `MappingView` mixins.
const MAPPING_VIEW_METHODS: &[(&str, &str)] = &[
    ("__init__", "_abc_mappingview_init"),
    ("__len__", "_abc_mappingview_len"),
    ("__repr__", "_abc_mappingview_repr"),
];

/// CPython `KeysView` mixins (`_from_iterable` builds a `set`).
const KEYS_VIEW_METHODS: &[(&str, &str)] = &[
    ("__contains__", "_abc_keysview_contains"),
    ("__iter__", "_abc_keysview_iter"),
    ("_from_iterable", "_abc_keysview_from_iterable"),
];

/// CPython `ItemsView` mixins.
const ITEMS_VIEW_METHODS: &[(&str, &str)] = &[
    ("__contains__", "_abc_itemsview_contains"),
    ("__iter__", "_abc_itemsview_iter"),
    ("_from_iterable", "_abc_itemsview_from_iterable"),
];

/// CPython `ValuesView` mixins.
const VALUES_VIEW_METHODS: &[(&str, &str)] = &[
    ("__contains__", "_abc_valuesview_contains"),
    ("__iter__", "_abc_valuesview_iter"),
];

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
    // `_check_methods` answers NotImplemented when the candidate lacks the
    // required methods, letting a registration decide instead.
    if bytestring_subclass_supported(candidate) {
        value::TRUE
    } else {
        value::NOT_IMPLEMENTED
    }
}

/// `ByteString.__subclasshook__(C)` natively: `C` matches when it declares
/// both `__getitem__` and `__len__` (`_check_methods(C, "__getitem__",
/// "__len__")` in CPython).
fn bytestring_subclass_supported(subclass: i64) -> bool {
    class_declares_method(subclass, "__getitem__") && class_declares_method(subclass, "__len__")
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
///
/// CPython's `_check_methods` returns `NotImplemented` when no required method
/// is present, so a registration can still make the class a virtual subclass
/// (`Buffer.register(Plain)`); a definite `True` is the structural match.
fn buffer_subclasshook(args: &[i64]) -> i64 {
    let Some(&candidate) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "Buffer.__subclasshook__() takes 2 arguments");
    };
    if buffer_subclass_supported(candidate) {
        value::TRUE
    } else {
        value::NOT_IMPLEMENTED
    }
}

/// The shared structural hook of the ABCs in [`STRUCTURAL_HOOKS`].
///
/// CPython's classes check `if cls is <the defining class>` and then call
/// `_check_methods(C, ...)`. The owner test (`cls` must declare the hook
/// itself) reproduces that identity guard: a subclass inheriting the hook
/// answers `NotImplemented` and falls through to the virtual registry.
fn collections_subclasshook(args: &[i64]) -> i64 {
    let cls = argument(args, 0);
    let candidate = argument(args, 1);
    if value::as_class(cls).is_none()
        || value::class_lookup_owner(cls, "__subclasshook__") != Some(cls)
    {
        return value::NOT_IMPLEMENTED;
    }
    let Some(name) = value::class_display_name(cls) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(methods) = structural_hook_methods(name) else {
        return value::NOT_IMPLEMENTED;
    };
    if methods
        .iter()
        .all(|method| class_declares_method(candidate, method))
    {
        value::TRUE
    } else {
        value::NOT_IMPLEMENTED
    }
}

/// `_check_methods(C, method)` for one method: declared somewhere along `C`'s
/// MRO and not disabled with `= None`.
fn class_declares_method(class: i64, method: &str) -> bool {
    if let Some(name) = value::class_display_name(class) {
        if let Some(provided) = native_method_slot(name, method) {
            return provided;
        }
    }
    match value::class_lookup(class, method) {
        Some(value::ClassEntry::Method(_, function)) => function != NONE,
        Some(value::ClassEntry::Attr(item)) => item != NONE,
        None => false,
    }
}

/// C-level slots of the native classes `type()` reports for builtin values.
///
/// The native class records only the Python-visible namespace; iterator,
/// container and scalar operations are dispatched by value kind, so a
/// structural check has to consult the same capabilities CPython's C types
/// expose through `tp_iter`, `sq_contains`, the numeric slots, etc.
fn native_method_slot(name: &str, method: &str) -> Option<bool> {
    let provided = match name {
        "iterator" => matches!(method, "__iter__" | "__next__" | "__length_hint__"),
        "generator" => matches!(
            method,
            "__iter__" | "__next__" | "send" | "throw" | "close"
        ),
        "coroutine" => matches!(method, "__await__" | "send" | "throw" | "close"),
        "async_generator" => matches!(
            method,
            "__aiter__" | "__anext__" | "asend" | "athrow" | "aclose"
        ),
        "list" | "tuple" | "bytearray" => matches!(
            method,
            "__iter__" | "__len__" | "__getitem__" | "__contains__" | "__reversed__"
        ),
        "str" | "bytes" | "range" => matches!(
            method,
            "__iter__" | "__len__" | "__getitem__" | "__contains__" | "__reversed__"
        ),
        "memoryview" => matches!(
            method,
            "__iter__" | "__len__" | "__getitem__" | "__contains__"
        ),
        // `dict_values` has no `__contains__`; the other two views do.
        "dict_keys" | "dict_items" => {
            matches!(method, "__iter__" | "__len__" | "__contains__")
        }
        "dict_values" => matches!(method, "__iter__" | "__len__"),
        "dict" => matches!(
            method,
            "__iter__" | "__len__" | "__contains__" | "__getitem__" | "keys" | "items"
                | "values" | "get"
        ),
        "set" | "frozenset" => matches!(method, "__iter__" | "__len__" | "__contains__"),
        _ => return None,
    };
    if provided {
        return Some(true);
    }
    // CPython's unhashable builtin types declare `__hash__ = None`; the
    // runtime class otherwise inherits the object hash slot.
    if method == "__hash__"
        && matches!(
            name,
            "list" | "dict" | "set" | "bytearray" | "dict_keys" | "dict_items" | "dict_values"
        )
    {
        return Some(false);
    }
    // An unrecognized method stays `None` so the real class namespace (for
    // example `list.copy`) can answer.
    None
}

// -------------------------------------------------------------------------
// Native concrete mixins
//
// CPython implements these in Python on the ABCs themselves; the bodies here
// reproduce each algorithm against the runtime's native dispatch, so a user
// subclass only supplies the abstract methods (`__getitem__`, `__setitem__`,
// `__delitem__`, `__iter__`, `__len__`, `__contains__`, `add`, `discard`) and
// inherits the rest exactly as it would from `_collections_abc`.
// -------------------------------------------------------------------------

/// Keeps the argument vector of a native body alive across allocations (the
/// collector scans neither the Rust stack nor the caller's buffer itself).
struct Roots(usize);

impl Roots {
    fn capture(values: &[i64]) -> Roots {
        Roots(heap::root_values(values))
    }
}

impl Drop for Roots {
    fn drop(&mut self) {
        heap::release_roots(self.0);
    }
}

/// A scoped iterator whose yielded items stay rooted until it is dropped.
struct Iteration {
    object: i64,
    marker: usize,
}

impl Iteration {
    /// `iter(value)`, or `None` with the exception pending.
    fn start(value_in: i64) -> Option<Iteration> {
        let object = iter::iter_new(value_in);
        if exc::pending() {
            return None;
        }
        Some(Iteration {
            object,
            marker: heap::root_values(std::slice::from_ref(&object)),
        })
    }

    /// The next item, marked with a scoped root; `None` on exhaustion or an
    /// exception (distinguished by [`exc::pending`]).
    fn next_value(&mut self) -> Option<i64> {
        let mut item = NONE;
        if iter::iter_next(self.object, &mut item) == 0 {
            return None;
        }
        if exc::pending() {
            return None;
        }
        heap::push_scoped_root(item);
        Some(item)
    }
}

impl Drop for Iteration {
    fn drop(&mut self) {
        heap::release_roots(self.marker);
    }
}

fn argument(args: &[i64], index: usize) -> i64 {
    args.get(index).copied().unwrap_or(NONE)
}

fn call_method(obj: i64, name: &[u8], args: &[i64]) -> i64 {
    methods::call(obj, name.as_ptr(), name.len(), args.len(), args.as_ptr())
}

fn as_length(value_in: i64) -> Option<i64> {
    let length = builtins::len(value_in);
    if exc::pending() {
        return None;
    }
    value::as_integer(length)
}

/// Whether `value_in` is a mapping in CPython's sense: a native `dict` (which
/// `_collections_abc` registers) or an instance of the `Mapping` class.
fn is_mapping(value_in: i64) -> bool {
    value::mapping_pairs(value_in).is_some()
        || builtins::isinstance(value_in, class_for("Mapping")) == value::TRUE
}

/// Whether `value_in` is a set in CPython's sense: a native `set`/`frozenset`
/// (both registered) or an instance of the `Set` class.
fn is_set_like(value_in: i64) -> bool {
    value::as_set(value_in).is_some()
        || value::is_frozen_set(value_in)
        || builtins::isinstance(value_in, class_for("Set")) == value::TRUE
}

/// `hasattr(obj, "keys")`: `Some(bool)`, or `None` with an exception pending.
fn has_keys(obj: i64) -> Option<bool> {
    match methods::hasattr(obj, b"keys".as_ptr(), 4) {
        value::TRUE => Some(true),
        value::FALSE => Some(false),
        _ => None,
    }
}

/// Calls `self._from_iterable(iterable)` (a classmethod on the concrete class).
fn from_iterable(obj: i64, iterable: i64) -> i64 {
    let roots = heap::root_values(&[obj, iterable]);
    let result = call_method(obj, b"_from_iterable", &[iterable]);
    heap::release_roots(roots);
    result
}

/// Appends the items of `source` to `list`, optionally filtered by membership
/// in `membership`. `keep` selects whether members or non-members are kept.
/// Returns `false` with an exception pending on failure.
fn append_iterable(list: i64, source: i64, membership: Option<(i64, bool)>) -> bool {
    let Some(mut iteration) = Iteration::start(source) else {
        return false;
    };
    while let Some(item) = iteration.next_value() {
        if let Some((set, keep)) = membership {
            let found = ops::binop(ops::OP_IN, item, set);
            if exc::pending() {
                return false;
            }
            if value::truthy(found) != keep {
                continue;
            }
        }
        container::list_append(list, item);
        if exc::pending() {
            return false;
        }
    }
    !exc::pending()
}

/// Builds the `_from_iterable` operand from `source`, appending into a fresh
/// list filtered by membership. `None` with a pending exception on failure.
fn filtered_list(source: i64, membership: Option<(i64, bool)>) -> Option<i64> {
    let list = value::list_new(Vec::new());
    let marker = heap::root_values(std::slice::from_ref(&list));
    let ok = append_iterable(list, source, membership);
    heap::release_roots(marker);
    if ok {
        Some(list)
    } else {
        None
    }
}

/// `set(iterable)`: a mutable native set built through `container::set_add`, so
/// duplicates collapse and unhashable elements raise `TypeError`.
fn iterable_to_set(iterable: i64) -> i64 {
    let set = value::set_new(Vec::new());
    let marker = heap::root_values(std::slice::from_ref(&set));
    let Some(mut iteration) = Iteration::start(iterable) else {
        heap::release_roots(marker);
        return NONE;
    };
    while let Some(item) = iteration.next_value() {
        container::set_add(set, item);
        if exc::pending() {
            heap::release_roots(marker);
            return NONE;
        }
    }
    heap::release_roots(marker);
    if exc::pending() {
        return NONE;
    }
    set
}

/// Unpacks a two-element item into `(key, value)`.
fn pair_parts(item: i64) -> Option<(i64, i64)> {
    let length = as_length(item)?;
    if length != 2 {
        exc::raise_with_message(
            VALUE_ERROR,
            &format!("too many values to unpack (expected 2, got {length})"),
        );
        return None;
    }
    let key = container::subscript(item, ops::int_result(0));
    if exc::pending() {
        return None;
    }
    heap::push_scoped_root(key);
    let value = container::subscript(item, ops::int_result(1));
    if exc::pending() {
        return None;
    }
    Some((key, value))
}

/// The `_mapping` backing a mapping view.
fn view_mapping(view: i64) -> Option<i64> {
    match value::instance_attr(view, "_mapping") {
        Some(mapping) => Some(mapping),
        None => {
            exc::raise_with_message(TYPE_ERROR, "mapping view has no backing mapping");
            None
        }
    }
}

/// `MappingView(mapping)` / `KeysView(mapping)` / ...: binds the view.
fn mappingview_init(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let view = argument(args, 0);
    let mapping = argument(args, 1);
    let roots = heap::root_values(&[view, mapping]);
    methods::setattr(view, b"_mapping".as_ptr(), 8, mapping);
    heap::release_roots(roots);
    NONE
}

fn mappingview_len(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    builtins::len(mapping)
}

fn mappingview_repr(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let view = argument(args, 0);
    let Some(mapping) = view_mapping(view) else {
        return NONE;
    };
    value::str_alloc(format!(
        "{}({})",
        value::type_name(view),
        value::repr(mapping)
    ))
}

/// `Mapping.keys()`: a live `KeysView` over `self`.
fn mapping_keys(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    view_new("KeysView", argument(args, 0))
}

/// `Mapping.items()`: a live `ItemsView` over `self`.
fn mapping_items(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    view_new("ItemsView", argument(args, 0))
}

/// `Mapping.values()`: a live `ValuesView` over `self`.
fn mapping_values(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    view_new("ValuesView", argument(args, 0))
}

/// Instantiates a mapping view class with its `_mapping` already bound.
fn view_new(class_name: &str, mapping: i64) -> i64 {
    let class = class_for(class_name);
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[mapping, class]);
    let view = value::instance_new(class);
    let view_root = heap::root_values(std::slice::from_ref(&view));
    value::instance_setattr(view, "_mapping".to_string(), mapping);
    heap::release_roots(view_root);
    heap::release_roots(roots);
    view
}

// Mapping -----------------------------------------------------------------

/// `Mapping.get(key[, default])`.
fn mapping_get(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let result = container::subscript(argument(args, 0), argument(args, 1));
    if exc::pending() {
        if exc::pending_tag() == KEY_ERROR as i64 {
            exc::clear();
            return argument(args, 2);
        }
        return NONE;
    }
    result
}

/// `Mapping.__contains__(key)`: membership through `self[key]`.
fn mapping_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    container::subscript(argument(args, 0), argument(args, 1));
    if exc::pending() {
        if exc::pending_tag() == KEY_ERROR as i64 {
            exc::clear();
            return value::FALSE;
        }
        return NONE;
    }
    value::TRUE
}

/// `dict(self.items())` for [`mapping_eq`].
fn mapping_items_dict(obj: i64) -> Option<i64> {
    let items = call_method(obj, b"items", &[]);
    if exc::pending() {
        return None;
    }
    let roots = heap::root_values(std::slice::from_ref(&items));
    let dictionary = builtins::dict_from(items);
    heap::release_roots(roots);
    if exc::pending() {
        None
    } else {
        Some(dictionary)
    }
}

/// `Mapping.__eq__(other)`: `dict(self.items()) == dict(other.items())` when
/// `other` is a mapping, else `NotImplemented`.
fn mapping_eq(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_mapping(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let Some(left) = mapping_items_dict(this) else {
        return NONE;
    };
    let left_root = heap::root_values(std::slice::from_ref(&left));
    let Some(right) = mapping_items_dict(other) else {
        heap::release_roots(left_root);
        return NONE;
    };
    let right_root = heap::root_values(std::slice::from_ref(&right));
    let equal = container::equals(left, right);
    heap::release_roots(right_root);
    heap::release_roots(left_root);
    if exc::pending() {
        return NONE;
    }
    value::bool_value(equal)
}

/// `__ne__` through the class's `__eq__`, like CPython's `object.__ne__`.
fn negated_equality(args: &[i64]) -> i64 {
    let this = argument(args, 0);
    let other = argument(args, 1);
    let equal = call_method(this, b"__eq__", &[other]);
    if exc::pending() {
        return NONE;
    }
    if equal == value::NOT_IMPLEMENTED {
        return value::NOT_IMPLEMENTED;
    }
    value::bool_value(!value::truthy(equal))
}

fn mapping_ne(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    negated_equality(args)
}

// MutableMapping ----------------------------------------------------------

/// `MutableMapping.pop(key[, default])`.
fn mutablemapping_pop(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let key = argument(args, 1);
    let result = container::subscript(this, key);
    if exc::pending() {
        if exc::pending_tag() != KEY_ERROR as i64 {
            return NONE;
        }
        if args.len() > 2 {
            exc::clear();
            return args[2];
        }
        // No default: the original KeyError propagates unchanged.
        return NONE;
    }
    heap::push_scoped_root(result);
    container::delete_subscript(this, key);
    if exc::pending() {
        return NONE;
    }
    result
}

/// `MutableMapping.popitem()`: pop the first key yielded by iteration.
fn mutablemapping_popitem(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let Some(mut iteration) = Iteration::start(this) else {
        return NONE;
    };
    let Some(key) = iteration.next_value() else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(KEY_ERROR, "");
    };
    let result = container::subscript(this, key);
    if exc::pending() {
        return NONE;
    }
    heap::push_scoped_root(result);
    container::delete_subscript(this, key);
    if exc::pending() {
        return NONE;
    }
    value::tuple_new(vec![key, result])
}

/// `MutableMapping.clear()`: `popitem()` until the mapping is empty.
fn mutablemapping_clear(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    loop {
        call_method(this, b"popitem", &[]);
        if exc::pending() {
            if exc::pending_tag() == KEY_ERROR as i64 {
                exc::clear();
                return NONE;
            }
            return NONE;
        }
    }
}

/// `MutableMapping.update([other])`.
///
/// CPython's signature also accepts `**kwds`; the runtime's native instance
/// dispatch has no keyword channel for these bodies, so the positional
/// spelling is what is implemented here.
fn mutablemapping_update(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    if args.len() > 1 {
        let other = args[1];
        if is_mapping(other) {
            if exc::pending() {
                return NONE;
            }
            let Some(mut iteration) = Iteration::start(other) else {
                return NONE;
            };
            while let Some(key) = iteration.next_value() {
                let value = container::subscript(other, key);
                if exc::pending() {
                    return NONE;
                }
                heap::push_scoped_root(value);
                container::subscript_set(this, key, value);
                if exc::pending() {
                    return NONE;
                }
            }
            if exc::pending() {
                return NONE;
            }
        } else {
            let Some(with_keys) = has_keys(other) else {
                return NONE;
            };
            if with_keys {
                let keys = call_method(other, b"keys", &[]);
                if exc::pending() {
                    return NONE;
                }
                let key_roots = heap::root_values(std::slice::from_ref(&keys));
                let Some(mut iteration) = Iteration::start(keys) else {
                    heap::release_roots(key_roots);
                    return NONE;
                };
                while let Some(key) = iteration.next_value() {
                    let value = container::subscript(other, key);
                    if exc::pending() {
                        heap::release_roots(key_roots);
                        return NONE;
                    }
                    heap::push_scoped_root(value);
                    container::subscript_set(this, key, value);
                    if exc::pending() {
                        heap::release_roots(key_roots);
                        return NONE;
                    }
                }
                drop(iteration);
                heap::release_roots(key_roots);
                if exc::pending() {
                    return NONE;
                }
            } else {
                let Some(mut iteration) = Iteration::start(other) else {
                    return NONE;
                };
                while let Some(item) = iteration.next_value() {
                    let Some((key, value)) = pair_parts(item) else {
                        return NONE;
                    };
                    container::subscript_set(this, key, value);
                    if exc::pending() {
                        return NONE;
                    }
                }
                if exc::pending() {
                    return NONE;
                }
            }
        }
    }
    NONE
}

/// `MutableMapping.setdefault(key[, default])`.
fn mutablemapping_setdefault(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let key = argument(args, 1);
    let default = argument(args, 2);
    let result = container::subscript(this, key);
    if exc::pending() {
        if exc::pending_tag() != KEY_ERROR as i64 {
            return NONE;
        }
        exc::clear();
        heap::push_scoped_root(default);
        container::subscript_set(this, key, default);
        if exc::pending() {
            return NONE;
        }
        return default;
    }
    result
}

// Set ---------------------------------------------------------------------

fn set_le(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_set_like(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let (Some(left_len), Some(right_len)) = (as_length(this), as_length(other)) else {
        return NONE;
    };
    if left_len > right_len {
        return value::FALSE;
    }
    let Some(mut iteration) = Iteration::start(this) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        let found = ops::binop(ops::OP_IN, elem, other);
        if exc::pending() {
            return NONE;
        }
        if !value::truthy(found) {
            return value::FALSE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    value::TRUE
}

fn set_lt(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_set_like(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let (Some(left_len), Some(right_len)) = (as_length(this), as_length(other)) else {
        return NONE;
    };
    if left_len < right_len {
        call_method(this, b"__le__", &[other])
    } else {
        value::FALSE
    }
}

fn set_gt(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_set_like(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let (Some(left_len), Some(right_len)) = (as_length(this), as_length(other)) else {
        return NONE;
    };
    if left_len > right_len {
        call_method(this, b"__ge__", &[other])
    } else {
        value::FALSE
    }
}

fn set_ge(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_set_like(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let (Some(left_len), Some(right_len)) = (as_length(this), as_length(other)) else {
        return NONE;
    };
    if left_len < right_len {
        return value::FALSE;
    }
    let Some(mut iteration) = Iteration::start(other) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        let found = ops::binop(ops::OP_IN, elem, this);
        if exc::pending() {
            return NONE;
        }
        if !value::truthy(found) {
            return value::FALSE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    value::TRUE
}

fn set_eq(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !is_set_like(other) {
        return if exc::pending() {
            NONE
        } else {
            value::NOT_IMPLEMENTED
        };
    }
    let (Some(left_len), Some(right_len)) = (as_length(this), as_length(other)) else {
        return NONE;
    };
    if left_len == right_len {
        call_method(this, b"__le__", &[other])
    } else {
        value::FALSE
    }
}

fn set_ne(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    negated_equality(args)
}

/// `Set._from_iterable(it)`: `cls(it)`.
fn set_from_iterable(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let class = argument(args, 0);
    let iterable = argument(args, 1);
    let roots = heap::root_values(&[class, iterable]);
    let result = builtins::call(class, 1, &iterable as *const i64);
    heap::release_roots(roots);
    result
}

fn set_and(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !iter::is_iterable(other) {
        return value::NOT_IMPLEMENTED;
    }
    let Some(list) = filtered_list(other, Some((this, true))) else {
        return NONE;
    };
    let roots = heap::root_values(std::slice::from_ref(&list));
    let result = from_iterable(this, list);
    heap::release_roots(roots);
    result
}

fn set_or(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if !iter::is_iterable(other) {
        return value::NOT_IMPLEMENTED;
    }
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&list));
    let ok = append_iterable(list, this, None) && append_iterable(list, other, None);
    let result = if ok { from_iterable(this, list) } else { NONE };
    heap::release_roots(roots);
    result
}

fn set_sub(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let mut other = argument(args, 1);
    if !is_set_like(other) {
        if exc::pending() {
            return NONE;
        }
        if !iter::is_iterable(other) {
            return value::NOT_IMPLEMENTED;
        }
        other = from_iterable(this, other);
        if exc::pending() {
            return NONE;
        }
        heap::push_scoped_root(other);
    }
    let Some(list) = filtered_list(this, Some((other, false))) else {
        return NONE;
    };
    let roots = heap::root_values(std::slice::from_ref(&list));
    let result = from_iterable(this, list);
    heap::release_roots(roots);
    result
}

fn set_rsub(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let mut other = argument(args, 1);
    if !is_set_like(other) {
        if exc::pending() {
            return NONE;
        }
        if !iter::is_iterable(other) {
            return value::NOT_IMPLEMENTED;
        }
        other = from_iterable(this, other);
        if exc::pending() {
            return NONE;
        }
        heap::push_scoped_root(other);
    }
    let Some(list) = filtered_list(other, Some((this, false))) else {
        return NONE;
    };
    let roots = heap::root_values(std::slice::from_ref(&list));
    let result = from_iterable(this, list);
    heap::release_roots(roots);
    result
}

fn set_xor(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let mut other = argument(args, 1);
    if !is_set_like(other) {
        if exc::pending() {
            return NONE;
        }
        if !iter::is_iterable(other) {
            return value::NOT_IMPLEMENTED;
        }
        other = from_iterable(this, other);
        if exc::pending() {
            return NONE;
        }
        heap::push_scoped_root(other);
    }
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&list));
    let ok = append_iterable(list, this, Some((other, false)))
        && append_iterable(list, other, Some((this, false)));
    let result = if ok { from_iterable(this, list) } else { NONE };
    heap::release_roots(roots);
    result
}

fn set_isdisjoint(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    let Some(mut iteration) = Iteration::start(other) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        let found = ops::binop(ops::OP_IN, elem, this);
        if exc::pending() {
            return NONE;
        }
        if value::truthy(found) {
            return value::FALSE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    value::TRUE
}

// MutableSet --------------------------------------------------------------

fn mutableset_remove(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let elem = argument(args, 1);
    let found = ops::binop(ops::OP_IN, elem, this);
    if exc::pending() {
        return NONE;
    }
    if !value::truthy(found) {
        return exc::raise_with_message(KEY_ERROR, &value::repr(elem));
    }
    call_method(this, b"discard", &[elem])
}

fn mutableset_pop(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let Some(mut iteration) = Iteration::start(this) else {
        return NONE;
    };
    let Some(elem) = iteration.next_value() else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(KEY_ERROR, "");
    };
    call_method(this, b"discard", &[elem]);
    if exc::pending() {
        return NONE;
    }
    elem
}

fn mutableset_clear(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    loop {
        call_method(this, b"pop", &[]);
        if exc::pending() {
            if exc::pending_tag() == KEY_ERROR as i64 {
                exc::clear();
                return NONE;
            }
            return NONE;
        }
    }
}

fn mutableset_ior(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    let Some(mut iteration) = Iteration::start(other) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        call_method(this, b"add", &[elem]);
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    this
}

fn mutableset_isub(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    if other == this {
        return mutableset_clear(&[this]);
    }
    let Some(mut iteration) = Iteration::start(other) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        call_method(this, b"discard", &[elem]);
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    this
}

fn mutableset_iand(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let other = argument(args, 1);
    let difference = call_method(this, b"__sub__", &[other]);
    if exc::pending() {
        return NONE;
    }
    heap::push_scoped_root(difference);
    let Some(mut iteration) = Iteration::start(difference) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        call_method(this, b"discard", &[elem]);
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    this
}

fn mutableset_ixor(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let mut other = argument(args, 1);
    if other == this {
        return mutableset_clear(&[this]);
    }
    if !is_set_like(other) {
        if exc::pending() {
            return NONE;
        }
        other = from_iterable(this, other);
        if exc::pending() {
            return NONE;
        }
        heap::push_scoped_root(other);
    }
    let Some(mut iteration) = Iteration::start(other) else {
        return NONE;
    };
    while let Some(elem) = iteration.next_value() {
        let found = ops::binop(ops::OP_IN, elem, this);
        if exc::pending() {
            return NONE;
        }
        let method: &[u8] = if value::truthy(found) { b"discard" } else { b"add" };
        call_method(this, method, &[elem]);
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    this
}

// Sequence ----------------------------------------------------------------

/// CPython's `Sequence.__iter__` is lazy: it asks for `self[0]`, `self[1]`, ...
/// and stops when `__getitem__` raises `IndexError`. Materialising the whole
/// sequence up front would never terminate for a subclass whose `__getitem__`
/// does not signal the end (CPython's `test_userlist.test_getitemoverwriteiter`
/// overrides it to return a value for every key), so the mixin delegates to the
/// runtime's lazy sequence iterator.
fn sequence_iter(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    iter::iter_new_sequence(argument(args, 0))
}

/// Lazy `Sequence.__reversed__`: read `__len__` once, then walk
/// `len - 1 .. 0`, reading each position only when the iterator advances.
fn sequence_reversed(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let length = builtins::len(this);
    if exc::pending() {
        return NONE;
    }
    let Some(length) = value::as_integer(length) else {
        return exc::raise_with_message(
            exc::OVERFLOW_ERROR,
            "Python int too large to convert to C ssize_t",
        );
    };
    iter::iter_new_reversed_sequence(this, length)
}

fn sequence_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let needle = argument(args, 1);
    let Some(mut iteration) = Iteration::start(this) else {
        return NONE;
    };
    while let Some(item) = iteration.next_value() {
        heap::push_scoped_root(needle);
        if container::equals(item, needle) {
            return value::TRUE;
        }
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    value::FALSE
}

fn sequence_count(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let needle = argument(args, 1);
    let Some(mut iteration) = Iteration::start(this) else {
        return NONE;
    };
    let mut count = 0i64;
    while let Some(item) = iteration.next_value() {
        heap::push_scoped_root(needle);
        if container::equals(item, needle) {
            count += 1;
        }
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    ops::int_result(count)
}

fn sequence_index(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let needle = argument(args, 1);
    let Some(length) = as_length(this) else {
        return NONE;
    };
    let mut start = 0i64;
    if let Some(&given) = args.get(2) {
        if given != NONE {
            let Some(raw) = value::as_integer(given) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(given)
                    ),
                );
            };
            start = if raw < 0 { (length + raw).max(0) } else { raw };
        }
    }
    let stop = match args.get(3) {
        Some(&given) if given != NONE => {
            let Some(raw) = value::as_integer(given) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(given)
                    ),
                );
            };
            Some(if raw < 0 { raw + length } else { raw })
        }
        _ => None,
    };
    let mut index = start;
    while stop.is_none_or(|stop| index < stop) {
        let Some(position) = value::encode_int(index) else {
            break;
        };
        let item = container::subscript(this, position);
        if exc::pending() {
            if exc::pending_tag() == INDEX_ERROR as i64 {
                exc::clear();
                break;
            }
            return NONE;
        }
        heap::push_scoped_root(item);
        heap::push_scoped_root(needle);
        if container::equals(item, needle) {
            return ops::int_result(index);
        }
        if exc::pending() {
            return NONE;
        }
        index += 1;
    }
    exc::raise_with_message(VALUE_ERROR, "value is not in sequence")
}

// MutableSequence mixins --------------------------------------------------
//
// CPython implements these in Python on `MutableSequence`; each body is
// expressed through the abstract protocol (`insert`, `__getitem__`,
// `__setitem__`, `__delitem__`, `index`), so a user subclass such as
// `frozenlist.FrozenList` only supplies the abstract methods.

/// `MutableSequence.append(value)`: `self.insert(len(self), value)`.
fn mutablesequence_append(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let value = argument(args, 1);
    let Some(length) = as_length(this) else {
        return NONE;
    };
    let position = ops::int_result(length);
    let roots = heap::root_values(&[position, value]);
    call_method(this, b"insert", &[position, value]);
    heap::release_roots(roots);
    NONE
}

/// `MutableSequence.clear()`: `while True: self.pop()` until `IndexError`.
fn mutablesequence_clear(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    loop {
        call_method(this, b"pop", &[]);
        if exc::pending() {
            if exc::pending_tag() == INDEX_ERROR as i64 {
                exc::clear();
            }
            return NONE;
        }
    }
}

/// `MutableSequence.reverse()`: swap `self[i]` and `self[n-i-1]` in place.
fn mutablesequence_reverse(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let Some(length) = as_length(this) else {
        return NONE;
    };
    let mut index = 0i64;
    while index < length / 2 {
        let left = ops::int_result(index);
        let right = ops::int_result(length - index - 1);
        let positions = heap::root_values(&[left, right]);
        let first = container::subscript(this, left);
        if exc::pending() {
            heap::release_roots(positions);
            return NONE;
        }
        let first_roots = heap::root_values(std::slice::from_ref(&first));
        let second = container::subscript(this, right);
        if exc::pending() {
            heap::release_roots(first_roots);
            heap::release_roots(positions);
            return NONE;
        }
        let second_roots = heap::root_values(std::slice::from_ref(&second));
        container::subscript_set(this, left, second);
        container::subscript_set(this, right, first);
        heap::release_roots(second_roots);
        heap::release_roots(first_roots);
        heap::release_roots(positions);
        if exc::pending() {
            return NONE;
        }
        index += 1;
    }
    NONE
}

/// `MutableSequence.extend(values)`: append each item, snapshotting the
/// iterable when it is the sequence itself.
fn mutablesequence_extend(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let mut values = argument(args, 1);
    if values == this {
        values = builtins::list_from(values);
        if exc::pending() {
            return NONE;
        }
    }
    let values_roots = heap::root_values(std::slice::from_ref(&values));
    let Some(mut iteration) = Iteration::start(values) else {
        heap::release_roots(values_roots);
        return NONE;
    };
    while let Some(item) = iteration.next_value() {
        call_method(this, b"append", &[item]);
        if exc::pending() {
            heap::release_roots(values_roots);
            return NONE;
        }
    }
    heap::release_roots(values_roots);
    NONE
}

/// `MutableSequence.pop(index=-1)`: read `self[index]`, then delete it.
fn mutablesequence_pop(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let index = match args.get(1).copied() {
        Some(given) if given != NONE => given,
        _ => ops::int_result(-1),
    };
    let index_roots = heap::root_values(std::slice::from_ref(&index));
    let value = container::subscript(this, index);
    if exc::pending() {
        heap::release_roots(index_roots);
        return NONE;
    }
    let value_roots = heap::root_values(std::slice::from_ref(&value));
    container::delete_subscript(this, index);
    heap::release_roots(value_roots);
    heap::release_roots(index_roots);
    if exc::pending() {
        NONE
    } else {
        value
    }
}

/// `MutableSequence.remove(value)`: delete the first position equal to `value`.
fn mutablesequence_remove(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    let value = argument(args, 1);
    let value_roots = heap::root_values(std::slice::from_ref(&value));
    let index = call_method(this, b"index", &[value]);
    heap::release_roots(value_roots);
    if exc::pending() {
        return NONE;
    }
    let index_roots = heap::root_values(std::slice::from_ref(&index));
    container::delete_subscript(this, index);
    heap::release_roots(index_roots);
    NONE
}

/// `MutableSequence.__iadd__(values)`: `self.extend(values); return self`.
fn mutablesequence_iadd(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let this = argument(args, 0);
    call_method(this, b"extend", &[argument(args, 1)]);
    if exc::pending() {
        NONE
    } else {
        this
    }
}

// Mapping views -----------------------------------------------------------

fn keysview_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    ops::binop(ops::OP_IN, argument(args, 1), mapping)
}

fn keysview_iter(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    let Some(list) = filtered_list(mapping, None) else {
        return NONE;
    };
    let roots = heap::root_values(std::slice::from_ref(&list));
    let result = iter::iter_new(list);
    heap::release_roots(roots);
    result
}

fn keysview_from_iterable(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    iterable_to_set(argument(args, 1))
}

fn itemsview_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    let item = argument(args, 1);
    let Some((key, value)) = pair_parts(item) else {
        return NONE;
    };
    let expected = container::subscript(mapping, key);
    if exc::pending() {
        if exc::pending_tag() == KEY_ERROR as i64 {
            exc::clear();
            return value::FALSE;
        }
        return NONE;
    }
    heap::push_scoped_root(expected);
    let equal = expected == value || container::equals(expected, value);
    if exc::pending() {
        return NONE;
    }
    value::bool_value(equal)
}

fn itemsview_iter(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    let Some(mut iteration) = Iteration::start(mapping) else {
        return NONE;
    };
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&list));
    while let Some(key) = iteration.next_value() {
        let value = container::subscript(mapping, key);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        heap::push_scoped_root(value);
        let pair = value::tuple_new(vec![key, value]);
        heap::push_scoped_root(pair);
        container::list_append(list, pair);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let result = iter::iter_new(list);
    heap::release_roots(roots);
    result
}

fn itemsview_from_iterable(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    iterable_to_set(argument(args, 1))
}

fn valuesview_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    let needle = argument(args, 1);
    let Some(mut iteration) = Iteration::start(mapping) else {
        return NONE;
    };
    while let Some(key) = iteration.next_value() {
        let value = container::subscript(mapping, key);
        if exc::pending() {
            return NONE;
        }
        heap::push_scoped_root(value);
        heap::push_scoped_root(needle);
        if value == needle || container::equals(value, needle) {
            return value::TRUE;
        }
        if exc::pending() {
            return NONE;
        }
    }
    if exc::pending() {
        return NONE;
    }
    value::FALSE
}

fn valuesview_iter(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let Some(mapping) = view_mapping(argument(args, 0)) else {
        return NONE;
    };
    let Some(mut iteration) = Iteration::start(mapping) else {
        return NONE;
    };
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&list));
    while let Some(key) = iteration.next_value() {
        let value = container::subscript(mapping, key);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        heap::push_scoped_root(value);
        container::list_append(list, value);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let result = iter::iter_new(list);
    heap::release_roots(roots);
    result
}

/// Test probes backing a heap class's abstract methods with a native
/// container stored in `_data`. They exist only under `cfg(test)`: the unit
/// tests build a real `MutableMapping`/`Set`/`Sequence` subclass whose
/// abstract methods dispatch back here.
#[cfg(test)]
fn probe_data(obj: i64) -> i64 {
    if let Some(data) = value::instance_attr(obj, "_data") {
        return data;
    }
    let data = value::dict_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&data));
    value::instance_setattr(obj, "_data".to_string(), data);
    heap::release_roots(roots);
    data
}

#[cfg(test)]
fn probe_getitem(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let data = probe_data(argument(args, 0));
    container::subscript(data, argument(args, 1))
}

#[cfg(test)]
fn probe_setitem(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let data = probe_data(argument(args, 0));
    container::subscript_set(data, argument(args, 1), argument(args, 2))
}

#[cfg(test)]
fn probe_delitem(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let data = probe_data(argument(args, 0));
    container::delete_subscript(data, argument(args, 1))
}

#[cfg(test)]
fn probe_iter(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    iter::iter_new(probe_data(argument(args, 0)))
}

#[cfg(test)]
fn probe_len(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    builtins::len(probe_data(argument(args, 0)))
}

#[cfg(test)]
fn probe_contains(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    ops::binop(ops::OP_IN, argument(args, 1), probe_data(argument(args, 0)))
}

#[cfg(test)]
fn probe_add(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    container::set_add(probe_data(argument(args, 0)), argument(args, 1))
}

#[cfg(test)]
fn probe_discard(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    call_method(probe_data(argument(args, 0)), b"discard", &[argument(args, 1)])
}

/// `__init__(self, iterable)` for the mutable-set probe: stores the elements as
/// a native set, so `_from_iterable`'s `cls(it)` produces a usable instance.
#[cfg(test)]
fn probe_init_set(args: &[i64]) -> i64 {
    let _roots = Roots::capture(args);
    let obj = argument(args, 0);
    let set = value::set_new(Vec::new());
    let marker = heap::root_values(std::slice::from_ref(&set));
    let Some(mut iteration) = Iteration::start(argument(args, 1)) else {
        heap::release_roots(marker);
        return NONE;
    };
    while let Some(item) = iteration.next_value() {
        container::set_add(set, item);
        if exc::pending() {
            heap::release_roots(marker);
            return NONE;
        }
    }
    if exc::pending() {
        heap::release_roots(marker);
        return NONE;
    }
    methods::setattr(obj, b"_data".as_ptr(), 5, set);
    heap::release_roots(marker);
    NONE
}

/// Materialises a `collections.abc` / `_collections_abc` constant.
pub(crate) fn constant(name: &str) -> i64 {
    if is_abc(name) {
        register_builtin_edges();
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
        "_abc_class_getitem" => {
            let origin = args.first().copied().unwrap_or(NONE);
            let item = args.get(1).copied().unwrap_or(NONE);
            crate::modules::typing::generic_alias_of_class(origin, item)
        }
        "_abc_buffer" => buffer_method(args),
        "_abc_buffer_subclasshook" => buffer_subclasshook(args),
        "_abc_collections_subclasshook" => collections_subclasshook(args),
        // Mapping
        "_abc_mapping_get" => mapping_get(args),
        "_abc_mapping_contains" => mapping_contains(args),
        "_abc_mapping_keys" => mapping_keys(args),
        "_abc_mapping_items" => mapping_items(args),
        "_abc_mapping_values" => mapping_values(args),
        "_abc_mapping_eq" => mapping_eq(args),
        "_abc_mapping_ne" => mapping_ne(args),
        // MutableMapping
        "_abc_mutablemapping_pop" => mutablemapping_pop(args),
        "_abc_mutablemapping_popitem" => mutablemapping_popitem(args),
        "_abc_mutablemapping_clear" => mutablemapping_clear(args),
        "_abc_mutablemapping_update" => mutablemapping_update(args),
        "_abc_mutablemapping_setdefault" => mutablemapping_setdefault(args),
        // Set
        "_abc_set_le" => set_le(args),
        "_abc_set_lt" => set_lt(args),
        "_abc_set_gt" => set_gt(args),
        "_abc_set_ge" => set_ge(args),
        "_abc_set_eq" => set_eq(args),
        "_abc_set_ne" => set_ne(args),
        "_abc_set_from_iterable" => set_from_iterable(args),
        "_abc_set_and" => set_and(args),
        "_abc_set_or" => set_or(args),
        "_abc_set_sub" => set_sub(args),
        "_abc_set_rsub" => set_rsub(args),
        "_abc_set_xor" => set_xor(args),
        "_abc_set_isdisjoint" => set_isdisjoint(args),
        // MutableSet
        "_abc_mutableset_remove" => mutableset_remove(args),
        "_abc_mutableset_pop" => mutableset_pop(args),
        "_abc_mutableset_clear" => mutableset_clear(args),
        "_abc_mutableset_ior" => mutableset_ior(args),
        "_abc_mutableset_iand" => mutableset_iand(args),
        "_abc_mutableset_ixor" => mutableset_ixor(args),
        "_abc_mutableset_isub" => mutableset_isub(args),
        // Sequence
        "_abc_sequence_iter" => sequence_iter(args),
        "_abc_sequence_contains" => sequence_contains(args),
        "_abc_sequence_reversed" => sequence_reversed(args),
        "_abc_sequence_index" => sequence_index(args),
        "_abc_sequence_count" => sequence_count(args),
        // MutableSequence
        "_abc_mutablesequence_append" => mutablesequence_append(args),
        "_abc_mutablesequence_clear" => mutablesequence_clear(args),
        "_abc_mutablesequence_reverse" => mutablesequence_reverse(args),
        "_abc_mutablesequence_extend" => mutablesequence_extend(args),
        "_abc_mutablesequence_pop" => mutablesequence_pop(args),
        "_abc_mutablesequence_remove" => mutablesequence_remove(args),
        "_abc_mutablesequence_iadd" => mutablesequence_iadd(args),
        // Mapping views
        "_abc_mappingview_init" => mappingview_init(args),
        "_abc_mappingview_len" => mappingview_len(args),
        "_abc_mappingview_repr" => mappingview_repr(args),
        "_abc_keysview_contains" => keysview_contains(args),
        "_abc_keysview_iter" => keysview_iter(args),
        "_abc_keysview_from_iterable" => keysview_from_iterable(args),
        "_abc_itemsview_contains" => itemsview_contains(args),
        "_abc_itemsview_iter" => itemsview_iter(args),
        "_abc_itemsview_from_iterable" => itemsview_from_iterable(args),
        "_abc_valuesview_contains" => valuesview_contains(args),
        "_abc_valuesview_iter" => valuesview_iter(args),
        #[cfg(test)]
        "_test_probe_getitem" => probe_getitem(args),
        #[cfg(test)]
        "_test_probe_setitem" => probe_setitem(args),
        #[cfg(test)]
        "_test_probe_delitem" => probe_delitem(args),
        #[cfg(test)]
        "_test_probe_iter" => probe_iter(args),
        #[cfg(test)]
        "_test_probe_len" => probe_len(args),
        #[cfg(test)]
        "_test_probe_contains" => probe_contains(args),
        #[cfg(test)]
        "_test_probe_add" => probe_add(args),
        #[cfg(test)]
        "_test_probe_discard" => probe_discard(args),
        #[cfg(test)]
        "_test_probe_init_set" => probe_init_set(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'collections.abc' has no attribute '{function}'"),
        ),
    }
}

/// Keyword dispatch for the native mixin bodies.
///
/// The specs declare every named parameter, so the shared binder has already
/// placed those values into the positional layout; only `update` keeps a
/// `**kwds` tail, which CPython applies after the positional source.
fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "_abc_mutablemapping_update" => mutablemapping_update_keywords(args, keywords),
        _ => {
            if let Some((name, _)) = keywords.first() {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "collections.abc.{function}() got an unexpected keyword argument '{name}'"
                    ),
                )
            } else {
                call(function, args)
            }
        }
    }
}

/// `MutableMapping.update(other, **kwds)`: the keyword tail is inserted after
/// the positional source, key by key.
fn mutablemapping_update_keywords(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let this = argument(args, 0);
    let mut keep = Vec::with_capacity(keywords.len() + 1);
    keep.push(this);
    keep.extend(keywords.iter().map(|(_, item)| *item));
    let roots = heap::root_values(&keep);
    let result = mutablemapping_update(args);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    for (name, value) in keywords {
        let key = value::str_alloc(name.clone());
        heap::push_scoped_root(key);
        container::subscript_set(this, key, *value);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    heap::release_roots(roots);
    result
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant_module: Some(constant_module),
    function_spec: Some(function_spec),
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

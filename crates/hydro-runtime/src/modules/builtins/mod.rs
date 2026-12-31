//! Native `builtins` module.
//!
//! Every name declared by [`hydro_ir::stdlib::BUILTINS`] is either forwarded
//! to the core implementation or served by the attribute-only helpers below.
//! Names covered by [`hydro_ir::Builtin::from_name`] reuse
//! `crate::builtins::call_builtin`, so `builtins.len`, `builtins.print`, ... are
//! the same implementations the compiler calls directly; arity is validated by
//! the central spec before dispatch.
//!
//! ## Explicitly unsupported names
//!
//! Hydro compiles whole modules and has no interpreter frame, no mutable
//! module namespace object and no bytecode object. The following CPython
//! builtins therefore raise a tagged exception instead of returning a
//! placeholder:
//!
//! - `globals()` / `locals()` / `vars()` without an argument: `RuntimeError`
//!   (no frame namespace exists).
//! - `compile()`: `NotImplementedError` (there is no bytecode compiler).
//! - `builtins.__dict__` is a snapshot of the module namespace (the same
//!   mapping `vars(builtins)` returns): the names and values are real, but
//!   mutating the snapshot does not change the module.
//!
//! `vars(instance)` returns the same fresh dict snapshot as `obj.__dict__`;
//! `vars(class)` snapshots the frozen class namespace. Hydro class namespaces
//! are immutable after creation, so no mutation path is exposed.
//!
//! `open` forwards to the runtime's `io.open`, whose positional arguments are
//! `(file, mode, encoding, newline, errors)`.
//!
//! `id()` is implementation-defined: heap values report their address, while
//! immediate values (small ints, `None`, `True`, ...) have no object, so a
//! stable synthetic value is derived from the tagged encoding.

use super::ModuleDef;
use hydro_ir::{stdlib, Builtin};
use num_bigint::BigInt;

use crate::builtins as core_builtins;
use crate::container;
use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, IMPORT_ERROR, NOT_IMPLEMENTED_ERROR, TYPE_ERROR, VALUE_ERROR,
};
use crate::methods;
use crate::modules;
use crate::ops;
use crate::value::{self, NONE, NOT_IMPLEMENTED};

mod specs;
use specs::function_spec;

/// Copies `args`, replacing a leading native scalar subclass instance with the
/// builtin value it wraps.
///
/// The scalar class slots (`__repr__`, `__str__`, `__format__`) dispatch here;
/// unwrapping the receiver keeps them from re-entering the instance renderer
/// (`repr(instance)` → `__scalar_repr__` → `repr(instance)`).
fn scalar_receiver_args(args: &[i64]) -> Vec<i64> {
    let mut call_args = args.to_vec();
    if let Some(first) = call_args.first_mut() {
        if let Some(payload) = value::scalar_payload(*first) {
            *first = payload;
        }
    }
    call_args
}

/// Dispatches an attribute-only builtin. Names present in
/// `Builtin::from_name` are handled first.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    if function == "__import__" {
        return import_from_core(args);
    }
    if function == "open" {
        return modules::io_open(args);
    }
    if let Some(builtin) = Builtin::from_name(function) {
        return core_builtins::call_builtin(builtin, args.len(), args.as_ptr());
    }
    match function {
        // `aiter(obj)` / `anext(aiterator[, default])`: the async builtins
        // (3.10+/3.11+), served by the core iterator helpers.
        "aiter" => {
            if args.len() != 1 {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    &format!("aiter() takes exactly one argument ({} given)", args.len()),
                );
            }
            core_builtins::aiter(args[0])
        }
        "anext" => {
            if args.is_empty() || args.len() > 2 {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    &format!("anext() takes 1 or 2 arguments ({} given)", args.len()),
                );
            }
            core_builtins::anext(
                args[0],
                args.get(1).copied().unwrap_or(value::NONE),
                args.len() == 2,
            )
        }
        "__object_new__" => {
            let class = args.first().copied().unwrap_or_else(value::object_class);
            value::instance_new(class)
        }
        // `object.__init__`: extra arguments are rejected exactly when the
        // receiver's type does not override `object.__new__` (CPython's
        // `tp_new != object_new` test). The allocator of a class that does
        // override it already consumed the arguments.
        "__object_init__" => {
            if let Some(&receiver) = args.first() {
                if args.len() > 1
                    && value::as_instance(receiver).is_some()
                    && !value::class_has_custom_new(value::type_class(receiver))
                {
                    return type_error(
                        "object.__init__() takes exactly one argument (the instance to initialize)",
                    );
                }
            }
            NONE
        }
        "__exception_init__" => match args.split_first() {
            Some((receiver, rest)) => {
                crate::exc::exception_method_call(*receiver, "__init__", rest).unwrap_or(NONE)
            }
            None => NONE,
        },
        // `BaseException.__new__(cls[, *args])`: the allocator a user
        // exception subclass reaches through `super().__new__(...)`.
        "__exception_new__" => match args.split_first() {
            Some((class, rest)) => crate::exc::exception_new_from_class(*class, rest, &[]),
            None => type_error("BaseException.__new__() takes at least 1 argument"),
        },
        "__object_str__" => core_builtins::call_builtin(Builtin::Str, args.len(), args.as_ptr()),
        "__object_repr__" => core_builtins::call_builtin(Builtin::Repr, args.len(), args.as_ptr()),
        "__object_format__" => {
            core_builtins::call_builtin(Builtin::Format, args.len(), args.as_ptr())
        }
        // Identity for plain objects, but a native scalar subclass instance
        // compares as the builtin value it wraps (CPython inherits
        // `int.__eq__`/`str.__eq__` there, not `object.__eq__`).
        "__object_eq__" => {
            let equal = match (args.first(), args.get(1)) {
                (Some(left), Some(right)) => {
                    if value::scalar_payload(*left).is_some()
                        || value::scalar_payload(*right).is_some()
                    {
                        container::equals(*left, *right)
                    } else {
                        left == right
                    }
                }
                _ => false,
            };
            value::bool_value(equal)
        }
        // CPython's `object.__ne__` slot negates the result of `left == right`
        // (full rich dispatch) and reports `NotImplemented` when that
        // comparison declines. A class that stores `__ne__ = object.__ne__`
        // (for example `unittest.mock._Call`) therefore still compares through
        // its own `__eq__`.
        "__object_ne__" => {
            let (Some(left), Some(right)) = (args.first().copied(), args.get(1).copied()) else {
                return NOT_IMPLEMENTED;
            };
            if value::scalar_payload(left).is_some() || value::scalar_payload(right).is_some() {
                return value::bool_value(!container::equals(left, right));
            }
            match ops::instance_comparison(ops::OP_EQ, left, right) {
                Some(result) if result != NOT_IMPLEMENTED => {
                    value::bool_value(!value::truthy(result))
                }
                _ => NOT_IMPLEMENTED,
            }
        }
        "__object_hash__" => {
            // `object.__hash__` is the identity hash; routing through
            // `Builtin::Hash` would re-enter `key_hash`, see the class's
            // inherited `__object_hash__` slot and recurse forever.
            match args.first() {
                Some(receiver) => {
                    // A scalar subclass instance hashes like the scalar it
                    // wraps: `class S(str)` inherits this slot, so the
                    // payload decides instead of the instance address. A
                    // class that defines its own `__hash__` uses that slot
                    // and never reaches this arm.
                    if let Some(payload) = value::scalar_payload(*receiver) {
                        if payload != *receiver {
                            if let Some(result) = container::py_numeric_hash(payload) {
                                return ops::int_result(result);
                            }
                            return ops::int_result((container::key_hash(payload) >> 4) as i64);
                        }
                    }
                    ops::int_result((container::identity_hash(*receiver) >> 4) as i64)
                }
                None => NONE,
            }
        }
        // `frozenset.__hash__` is the content hash; the fold is the same one
        // dict/set membership uses, so equal frozensets always bucket alike
        // regardless of insertion order.
        "__frozenset_hash__" => match args.first() {
            Some(receiver) => ops::int_result((container::key_hash(*receiver) >> 4) as i64),
            None => NONE,
        },
        "__object_dir__" => dir(args),
        // `object.__sizeof__` is the inherited slot for instances; when the
        // receiver is an exact integer (including `bool` and an `int` subclass
        // instance) CPython reports `int.__sizeof__`, and `object.__sizeof__(1)`
        // follows the same rule without crashing.
        "__object_sizeof__" => match args.first().and_then(|arg| methods::int_sizeof(*arg)) {
            Some(size) => ops::int_result(size),
            None => value::encode_int(0).unwrap_or(NONE),
        },
        "__object_reduce_ex__" => NONE,
        // `format(N(3), 'd')` formats the wrapped scalar, not the instance.
        "__scalar_format__" => {
            let call_args = scalar_receiver_args(args);
            core_builtins::call_builtin(Builtin::Format, call_args.len(), call_args.as_ptr())
        }
        "__scalar_repr__" => {
            let call_args = scalar_receiver_args(args);
            core_builtins::call_builtin(Builtin::Repr, call_args.len(), call_args.as_ptr())
        }
        "__scalar_str__" => {
            let call_args = scalar_receiver_args(args);
            core_builtins::call_builtin(Builtin::Str, call_args.len(), call_args.as_ptr())
        }
        // `int.__new__(cls, ...)` (and the same slot on `float`/`str`/
        // `bytes`/`bool`): `args[0]` is the class, so a subclass gets an
        // instance carrying the scalar payload while the exact native class
        // returns the plain value.
        "__scalar_new__" => core_builtins::scalar_new_from_args(args.len(), args.as_ptr()),
        "__object_getattribute__" => {
            if args.len() != 2 {
                return type_error("__getattribute__() takes exactly 2 arguments");
            }
            let Some(name) = value::as_str(args[1]) else {
                return type_error("attribute name must be string");
            };
            crate::core::methods::getattr(args[0], name.as_ptr(), name.len())
        }
        "object" => {
            if args.is_empty() {
                value::instance_new(value::object_class())
            } else {
                type_error(&format!(
                    "object() takes no arguments ({} given)",
                    args.len()
                ))
            }
        }
        "setattr" => setattr(args),
        "delattr" => delattr(args),
        // `pow(base, exp[, mod])`: the two-argument form is the `**` operator
        // and the three-argument form is integer modular exponentiation.
        "pow" => pow_builtin(args),
        "complex" => core_builtins::complex_new(args),
        "slice" => core_builtins::slice_new(args),
        "id" => id_value(args[0]),
        "dir" => dir(args),
        "vars" => vars(args),
        "globals" => core_builtins::call_builtin(Builtin::Globals, args.len(), args.as_ptr()),
        "locals" => core_builtins::call_builtin(Builtin::Locals, args.len(), args.as_ptr()),
        "compile" => core_builtins::call_builtin(Builtin::Compile, args.len(), args.as_ptr()),
        "issubclass" => core_builtins::call_builtin(Builtin::Issubclass, args.len(), args.as_ptr()),
        _ => missing_attribute(function),
    }
}

/// Keyword dispatch for `builtins` functions that accept arbitrary names.
///
/// `dict([source], **kwargs)` layers every keyword over the optional positional
/// source, and `type(name, bases, namespace, **kwds)` forwards the class-header
/// keywords to the metaclass resolved from the bases.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // `map(function, iterable, *iterables, strict=...)`: CPython 3.14's only
    // keyword. The flag is any truthy object, like `zip(strict=...)`.
    if function == "map" {
        let mut strict = false;
        let mut seen = false;
        for (name, item) in keywords {
            if name != "strict" {
                return type_error(&format!(
                    "map() got an unexpected keyword argument '{name}'"
                ));
            }
            if seen {
                return type_error("map() got multiple values for keyword argument 'strict'");
            }
            strict = value::truthy(*item);
            seen = true;
        }
        if args.len() < 2 {
            return type_error(&format!(
                "map() takes at least 2 arguments ({} given)",
                args.len()
            ));
        }
        return core_builtins::map_many_strict(args[0], &args[1..], strict);
    }
    // `zip(*iterables, strict=...)`: same keyword-only flag as `map`.
    if function == "zip" {
        let mut strict = false;
        let mut seen = false;
        for (name, item) in keywords {
            if name != "strict" {
                return type_error(&format!(
                    "zip() got an unexpected keyword argument '{name}'"
                ));
            }
            if seen {
                return type_error("zip() got multiple values for keyword argument 'strict'");
            }
            strict = value::truthy(*item);
            seen = true;
        }
        return core_builtins::zip_strict(args.len(), args.as_ptr(), strict);
    }
    if function == "dict" {
        if args.len() > 1 {
            return type_error(&format!(
                "dict() takes at most 1 argument ({} given)",
                args.len()
            ));
        }
        return core_builtins::dict_build(args.first().copied(), keywords);
    }
    // `builtins.type(name, bases, namespace, **kwds)` forwards the class
    // header keywords to the metaclass resolved from the bases.
    if function == "type" {
        return core_builtins::type_build_keywords(args, keywords);
    }
    type_error(&format!(
        "builtins.{function}() does not accept keyword arguments"
    ))
}

/// Resolves a `builtins` constant.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "None" => NONE,
        "True" => value::TRUE,
        "False" => value::FALSE,
        "NotImplemented" => NOT_IMPLEMENTED,
        "__debug__" => value::TRUE,
        // Hydro has no dedicated ellipsis object kind. A cached instance of a
        // native `ellipsis` class gives the constant stable identity and the
        // right `type()`; only its `repr` (and the absence of an `is`
        // recognizer elsewhere in the runtime) differs from CPython.
        "Ellipsis" => ellipsis_value(),
        // Native instance-backed builtin types. The class values are cached,
        // so `type(x) in (complex, slice)` and `isinstance(x, slice)` compare
        // exact identities.
        "complex" => core_builtins::complex_class(),
        "slice" => core_builtins::slice_class(),
        // Python 3.15's immutable mapping, provided for pydantic 2.14's
        // version-gated import and its handler tables.
        "frozendict" => frozendict_class(),
        _ => {
            // Builtin type spellings (`str`, `int`, ...) denote the same type
            // as their cached native class. Resolving them here keeps module
            // attribute lookups and internal callers on one value per type.
            if let Some(builtin) = hydro_ir::Builtin::from_name(name) {
                if value::is_builtin_type(&builtin) {
                    return value::native_class(builtin.name());
                }
            }
            match exception_tag(name) {
                Some(tag) => exc::exception_class(tag),
                // CPython 3.14 additions without an `ExcKind` tag
                // (`PythonFinalizationError`, `_IncompleteInputError`) are real
                // subclasses of their tagged base, cached in the registry.
                None => match exc::dynamic_exception_class(name) {
                    Some(class) => class,
                    None => missing_attribute(name),
                },
            }
        }
    }
}

// frozendict

/// Instance attribute holding the immutable entry table.
///
/// The value is a flat tuple of alternating keys and values, not a dict:
/// tuples cannot be mutated through the leaked attribute, so the mapping
/// really is immutable once it has been allocated. The attribute name is
/// private by convention; like every Hydro instance, a frozendict still has a
/// normal `__dict__`, but the mapping operations below never write to it.
const FROZENDICT_ITEMS: &str = "__frozendict_items__";

fn native_method(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

/// The cached `frozendict` class value.
///
/// Python 3.15 added `frozendict` as a builtin immutable mapping (pydantic
/// 2.14 imports it behind a version guard). Hydro exposes it as a real native
/// class: instances carry the entries as an immutable tuple, reads and
/// equality work, and every mutating mapping method raises `TypeError`.
///
/// Documented limitations: the constructor accepts one mapping (or `None`)
/// plus keyword entries (no iterable-of-pairs source), the backing tuple is
/// reachable through the private instance attribute, and `hash()`/dict-key
/// use the runtime's identity hash rather than a content hash.
pub(crate) fn frozendict_class() -> i64 {
    if let Some(class) = globals::registry_get("builtins.frozendict") {
        return class;
    }
    let methods: Vec<(String, i64, hydro_ir::MethodKind)> = vec![
            (
                "__len__".to_string(),
                native_method(frozendict_len, 1, "__len__"),
            ),
            (
                "__getitem__".to_string(),
                native_method(frozendict_getitem, 2, "__getitem__"),
            ),
            (
                "__contains__".to_string(),
                native_method(frozendict_contains, 2, "__contains__"),
            ),
            (
                "__iter__".to_string(),
                native_method(frozendict_iter, 1, "__iter__"),
            ),
            (
                "__eq__".to_string(),
                native_method(frozendict_eq, 2, "__eq__"),
            ),
            (
                "__repr__".to_string(),
                native_method(frozendict_repr, 1, "__repr__"),
            ),
            (
                "__str__".to_string(),
                native_method(frozendict_repr, 1, "__str__"),
            ),
            ("get".to_string(), native_method(frozendict_get, 2, "get")),
            (
                "keys".to_string(),
                native_method(frozendict_keys, 1, "keys"),
            ),
            (
                "values".to_string(),
                native_method(frozendict_values, 1, "values"),
            ),
            (
                "items".to_string(),
                native_method(frozendict_items, 1, "items"),
            ),
            // Mutation is rejected: a frozendict is immutable.
            (
                "__setitem__".to_string(),
                native_method(frozendict_setitem, 3, "__setitem__"),
            ),
            (
                "__delitem__".to_string(),
                native_method(frozendict_immutable, 2, "__delitem__"),
            ),
            (
                "update".to_string(),
                native_method(frozendict_immutable, 2, "update"),
            ),
            (
                "pop".to_string(),
                native_method(frozendict_immutable, 2, "pop"),
            ),
            (
                "popitem".to_string(),
                native_method(frozendict_immutable, 1, "popitem"),
            ),
            (
                "clear".to_string(),
                native_method(frozendict_immutable, 1, "clear"),
            ),
    ]
    .into_iter()
    .map(|(name, function)| (name, function, hydro_ir::MethodKind::Normal))
    .collect();
    let class = value::class_new_full(
        "frozendict".to_string(),
        NONE,
        methods,
        vec![(value::NATIVE_FROZENDICT_CLASS_MARKER.to_string(), value::TRUE)],
    );
    globals::registry_set("builtins.frozendict", class);
    class
}

/// Builds a frozendict from an optional mapping source and keyword entries.
///
/// Called by the core class-call paths (positional and keyword forms) before
/// generic instantiation. Keyword entries layer over the positional source,
/// exactly like `dict(mapping, **entries)`.
pub(crate) fn frozendict_instantiate(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 1 {
        return type_error(&format!(
            "frozendict expected at most 1 argument, got {}",
            args.len()
        ));
    }
    let source = args.first().copied().unwrap_or(NONE);
    let entries = if source == NONE {
        Vec::new()
    } else {
        match frozendict_source_pairs(source) {
            Some(entries) => entries,
            None => {
                return type_error(&format!(
                    "frozendict() argument must be a mapping, not {}",
                    value::type_name_of(source)
                ))
            }
        }
    };
    // A temporary dict gives the constructor dict semantics (duplicate keys
    // keep their first position, keywords override the source).
    let data = value::dict_new(entries);
    let roots = crate::heap::root_values(&[data]);
    for (name, item) in keywords {
        let key = value::str_alloc(name.clone());
        container::dict_set(data, key, *item);
    }
    let flat: Vec<i64> = value::as_dict(data)
        .map(|pairs| pairs.iter().flat_map(|(key, item)| [*key, *item]).collect())
        .unwrap_or_default();
    let items = value::tuple_new(flat);
    crate::heap::release_roots(roots);

    // Keep the entries rooted while the cached class (first call) and the
    // instance are allocated.
    let roots = crate::heap::root_values(&[items]);
    let class = frozendict_class();
    let instance = value::instance_new(class);
    let _live = crate::heap::root_values(&[instance]);
    value::instance_setattr(instance, FROZENDICT_ITEMS.to_string(), items);
    crate::heap::release_roots(roots);
    instance
}

/// Copies a mapping source into constructor entries.
fn frozendict_source_pairs(source: i64) -> Option<Vec<(i64, i64)>> {
    if let Some(pairs) = value::as_dict(source) {
        return Some(pairs.to_vec());
    }
    if let Some((pairs, _)) = value::as_defaultdict(source) {
        return Some(pairs.to_vec());
    }
    frozendict_entries(source).map(|items| {
        items
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .collect()
    })
}

/// Borrows the immutable entry table of a frozendict instance.
fn frozendict_entries(obj: i64) -> Option<&'static [i64]> {
    value::instance_attr(obj, FROZENDICT_ITEMS).and_then(value::as_tuple)
}

/// Position of `key` in a flat entry table.
fn frozendict_find(items: &[i64], key: i64) -> Option<usize> {
    items
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| container::equals(pair[0], key))
}

fn frozendict_flat_equal(left: &[i64], right: &[i64]) -> bool {
    left.len() == right.len()
        && left.as_chunks::<2>().0.iter().all(|pair| {
            frozendict_find(right, pair[0])
                .map(|pos| container::equals(pair[1], right[pos * 2 + 1]))
                .unwrap_or(false)
        })
}

fn frozendict_pairs_equal(items: &[i64], right: &[(i64, i64)]) -> bool {
    items.len() == right.len() * 2
        && items.as_chunks::<2>().0.iter().all(|pair| {
            container::dict_find(right, pair[0])
                .map(|pos| container::equals(pair[1], right[pos].1))
                .unwrap_or(false)
        })
}

fn frozendict_repr_text(items: &[i64]) -> String {
    let mut text = String::from("frozendict({");
    for (index, pair) in items.as_chunks::<2>().0.iter().enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        text.push_str(&value::repr(pair[0]));
        text.push_str(": ");
        text.push_str(&value::repr(pair[1]));
    }
    text.push_str("})");
    text
}

extern "C" fn frozendict_len(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let length = frozendict_entries(this).map_or(0, |items| items.len() / 2);
    ops::int_result(length as i64)
}

extern "C" fn frozendict_getitem(argv: *const i64) -> i64 {
    // SAFETY: `__getitem__` receives `self` and the key.
    let this = unsafe { *argv };
    let key = unsafe { *argv.add(1) };
    let Some(items) = frozendict_entries(this) else {
        return type_error("frozendict receiver is not initialized");
    };
    match frozendict_find(items, key) {
        Some(pos) => items[pos * 2 + 1],
        None => exc::raise_key_error(key),
    }
}

extern "C" fn frozendict_get(argv: *const i64) -> i64 {
    // SAFETY: `get` receives `self` and the key.
    let this = unsafe { *argv };
    let key = unsafe { *argv.add(1) };
    frozendict_entries(this)
        .and_then(|items| frozendict_find(items, key).map(|pos| items[pos * 2 + 1]))
        .unwrap_or(NONE)
}

extern "C" fn frozendict_contains(argv: *const i64) -> i64 {
    // SAFETY: `__contains__` receives `self` and the key.
    let this = unsafe { *argv };
    let key = unsafe { *argv.add(1) };
    let present = frozendict_entries(this)
        .map(|items| frozendict_find(items, key).is_some())
        .unwrap_or(false);
    value::bool_value(present)
}

extern "C" fn frozendict_iter(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let Some(items) = frozendict_entries(this) else {
        return type_error("frozendict receiver is not initialized");
    };
    let keys: Vec<i64> = items
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| pair[0])
        .collect();
    let keys = value::list_new(keys);
    let roots = crate::heap::root_values(&[keys]);
    let iterator = crate::iter::iter_new(keys);
    crate::heap::release_roots(roots);
    iterator
}

extern "C" fn frozendict_keys(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let Some(items) = frozendict_entries(this) else {
        return type_error("frozendict receiver is not initialized");
    };
    let keys: Vec<i64> = items
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| pair[0])
        .collect();
    value::list_new(keys)
}

extern "C" fn frozendict_values(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let Some(items) = frozendict_entries(this) else {
        return type_error("frozendict receiver is not initialized");
    };
    let values: Vec<i64> = items
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| pair[1])
        .collect();
    value::list_new(values)
}

extern "C" fn frozendict_items(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let Some(items) = frozendict_entries(this) else {
        return type_error("frozendict receiver is not initialized");
    };
    let result = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[result]);
    for pair in items.as_chunks::<2>().0 {
        let entry = value::tuple_new(vec![pair[0], pair[1]]);
        let entry_roots = crate::heap::root_values(&[entry]);
        if let Some(mut entries) = value::list_items_mut(result) {
            entries.push(entry);
            crate::heap::write_barrier_edge(result, entry);
        }
        crate::heap::release_roots(entry_roots);
    }
    crate::heap::release_roots(roots);
    result
}

extern "C" fn frozendict_eq(argv: *const i64) -> i64 {
    // SAFETY: `__eq__` receives `self` and the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    let Some(items) = frozendict_entries(left) else {
        return value::NOT_IMPLEMENTED;
    };
    if let Some(other) = frozendict_entries(right) {
        return value::bool_value(frozendict_flat_equal(items, other));
    }
    if let Some(other) = value::as_dict(right) {
        return value::bool_value(frozendict_pairs_equal(items, other));
    }
    value::NOT_IMPLEMENTED
}

extern "C" fn frozendict_repr(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let Some(items) = frozendict_entries(this) else {
        return value::str_alloc("frozendict({})".to_string());
    };
    value::str_alloc(frozendict_repr_text(items))
}

extern "C" fn frozendict_setitem(_argv: *const i64) -> i64 {
    type_error("'frozendict' object does not support item assignment")
}

extern "C" fn frozendict_immutable(_argv: *const i64) -> i64 {
    type_error("'frozendict' object is immutable")
}

fn missing_attribute(name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module 'builtins' has no attribute '{name}'"),
    )
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// `pow(base, exp[, mod])`.
///
/// The two-argument form is the `**` operator (integers, floats and complex
/// values follow the binary-power rules). The three-argument form is exact
/// integer modular exponentiation; a negative exponent uses the modular
/// inverse, and the result's sign follows the modulus like CPython's.
fn pow_builtin(args: &[i64]) -> i64 {
    match args {
        [base, exponent] => ops::binop(ops::OP_POW, *base, *exponent),
        // `pow(base, exp, None)` is the documented way to spell the
        // two-argument form through the three-argument signature.
        [base, exponent, modulus] if *modulus == NONE => ops::binop(ops::OP_POW, *base, *exponent),
        [base, exponent, modulus] => modular_pow(*base, *exponent, *modulus),
        _ => type_error(&format!(
            "pow() takes 2 or 3 arguments ({} given)",
            args.len()
        )),
    }
}

/// Integer `pow(base, exp, mod)`.
fn modular_pow(base: i64, exponent: i64, modulus: i64) -> i64 {
    let (Some(base), Some(exponent), Some(modulus)) = (
        value::to_bigint(base),
        value::to_bigint(exponent),
        value::to_bigint(modulus),
    ) else {
        return type_error("pow() 3rd argument not allowed unless all arguments are integers");
    };
    let zero = BigInt::from(0);
    if modulus == zero {
        return exc::raise_with_message(VALUE_ERROR, "pow() 3rd argument cannot be 0");
    }
    let negative_modulus = modulus < zero;
    let modulus = if negative_modulus { -modulus } else { modulus };
    // Normalise the base into `[0, modulus)`; BigInt's `%` keeps the
    // dividend's sign.
    let mut base = base % &modulus;
    if base < zero {
        base += &modulus;
    }
    let result = if exponent < zero {
        let Some(inverse) = modular_inverse(&base, &modulus) else {
            return exc::raise_with_message(
                VALUE_ERROR,
                "base is not invertible for the given modulus",
            );
        };
        inverse.modpow(&-exponent, &modulus)
    } else {
        base.modpow(&exponent, &modulus)
    };
    // CPython reports the residue with the modulus' sign: `pow(2, 3, -5)` is
    // `-2`, not `3`.
    let result = if negative_modulus && result != zero {
        result - modulus
    } else {
        result
    };
    value::bigint_new(result)
}

/// Multiplicative inverse of `value` modulo `modulus` (`modulus > 0`), or
/// `None` when the two are not coprime.
fn modular_inverse(value: &BigInt, modulus: &BigInt) -> Option<BigInt> {
    let (mut old_r, mut r) = (value.clone(), modulus.clone());
    let (mut old_s, mut s) = (BigInt::from(1), BigInt::from(0));
    while r != BigInt::from(0) {
        let quotient = &old_r / &r;
        let next_r = &old_r - &quotient * &r;
        old_r = std::mem::replace(&mut r, next_r);
        let next_s = &old_s - &quotient * &s;
        old_s = std::mem::replace(&mut s, next_s);
    }
    if old_r != BigInt::from(1) {
        return None;
    }
    let mut inverse = old_s % modulus;
    if inverse < BigInt::from(0) {
        inverse += modulus;
    }
    Some(inverse)
}

/// Maps a builtin exception name to the runtime taxonomy tag.
fn exception_tag(name: &str) -> Option<u32> {
    Some(match name {
        "BaseException" => exc::BASE_EXCEPTION,
        "Exception" => exc::EXCEPTION,
        "ArithmeticError" => exc::ARITHMETIC_ERROR,
        "AssertionError" => exc::ASSERTION_ERROR,
        "AttributeError" => exc::ATTRIBUTE_ERROR,
        "BaseExceptionGroup" => exc::BASE_EXCEPTION_GROUP,
        "BlockingIOError" => exc::BLOCKING_IO_ERROR,
        "BrokenPipeError" => exc::BROKEN_PIPE_ERROR,
        "BufferError" => exc::BUFFER_ERROR,
        "BytesWarning" => exc::BYTES_WARNING,
        "ChildProcessError" => exc::CHILD_PROCESS_ERROR,
        "ConnectionAbortedError" => exc::CONNECTION_ABORTED_ERROR,
        "ConnectionError" => exc::CONNECTION_ERROR,
        "ConnectionRefusedError" => exc::CONNECTION_REFUSED_ERROR,
        "ConnectionResetError" => exc::CONNECTION_RESET_ERROR,
        "DeprecationWarning" => exc::DEPRECATION_WARNING,
        "EOFError" => exc::EOF_ERROR,
        "ExceptionGroup" => exc::EXCEPTION_GROUP,
        "FileExistsError" => exc::FILE_EXISTS_ERROR,
        "FileNotFoundError" => exc::FILE_NOT_FOUND_ERROR,
        "FloatingPointError" => exc::FLOATING_POINT_ERROR,
        "FutureWarning" => exc::FUTURE_WARNING,
        "GeneratorExit" => exc::GENERATOR_EXIT,
        "ImportError" => exc::IMPORT_ERROR,
        "ImportWarning" => exc::IMPORT_WARNING,
        "IndentationError" => exc::INDENTATION_ERROR,
        "IndexError" => exc::INDEX_ERROR,
        "InterruptedError" => exc::INTERRUPTED_ERROR,
        "IsADirectoryError" => exc::IS_A_DIRECTORY_ERROR,
        "KeyError" => exc::KEY_ERROR,
        "KeyboardInterrupt" => exc::KEYBOARD_INTERRUPT,
        "LookupError" => exc::LOOKUP_ERROR,
        "MemoryError" => exc::MEMORY_ERROR,
        "ModuleNotFoundError" => exc::MODULE_NOT_FOUND_ERROR,
        "NameError" => exc::NAME_ERROR,
        // A distinct tag so `builtins.UnboundLocalError` has its own class
        // object and name while inheriting `NameError`.
        "UnboundLocalError" => exc::UNBOUND_LOCAL_ERROR,
        "NotADirectoryError" => exc::NOT_A_DIRECTORY_ERROR,
        "NotImplementedError" => exc::NOT_IMPLEMENTED_ERROR,
        "OSError" => exc::OS_ERROR,
        // `IOError` is CPython's historical alias of `OSError`.
        "IOError" => exc::OS_ERROR,
        "OverflowError" => exc::OVERFLOW_ERROR,
        "PendingDeprecationWarning" => exc::PENDING_DEPRECATION_WARNING,
        "PermissionError" => exc::PERMISSION_ERROR,
        "ProcessLookupError" => exc::PROCESS_LOOKUP_ERROR,
        "RecursionError" => exc::RECURSION_ERROR,
        "ReferenceError" => exc::REFERENCE_ERROR,
        "ResourceWarning" => exc::RESOURCE_WARNING,
        "RuntimeError" => exc::RUNTIME_ERROR,
        "RuntimeWarning" => exc::RUNTIME_WARNING,
        "StopAsyncIteration" => exc::STOP_ASYNC_ITERATION,
        "StopIteration" => exc::STOP_ITERATION,
        "SyntaxError" => exc::SYNTAX_ERROR,
        "SyntaxWarning" => exc::SYNTAX_WARNING,
        "SystemError" => exc::SYSTEM_ERROR,
        "SystemExit" => exc::SYSTEM_EXIT,
        "TabError" => exc::TAB_ERROR,
        "TimeoutError" => exc::TIMEOUT_ERROR,
        "TypeError" => exc::TYPE_ERROR,
        "UnicodeDecodeError" => exc::UNICODE_DECODE_ERROR,
        "UnicodeEncodeError" => exc::UNICODE_ENCODE_ERROR,
        "UnicodeError" => exc::UNICODE_ERROR,
        "UnicodeTranslateError" => exc::UNICODE_TRANSLATE_ERROR,
        "UnicodeWarning" => exc::UNICODE_WARNING,
        "UserWarning" => exc::USER_WARNING,
        "ValueError" => exc::VALUE_ERROR,
        "Warning" => exc::WARNING,
        "ZeroDivisionError" => exc::ZERO_DIVISION_ERROR,
        // Runtime-internal `CancelledError`/`Skipped`/`XFailed` keep their
        // tags but are not builtins constants: `asyncio` exposes
        // `CancelledError` and `unittest` exposes the other two.
        _ => return None,
    })
}

fn ellipsis_value() -> i64 {
    // `...` and `Ellipsis` are the same singleton; codegen materialises the
    // same immediate, so identity holds (`... is Ellipsis`).
    value::ELLIPSIS
}

fn setattr(args: &[i64]) -> i64 {
    let Some(name) = value::as_str(args[1]) else {
        return type_error(&format!(
            "attribute name must be string, not '{}'",
            value::type_name(args[1])
        ));
    };
    methods::setattr(args[0], name.as_ptr(), name.len(), args[2])
}

fn delattr(args: &[i64]) -> i64 {
    let Some(name) = value::as_str(args[1]) else {
        return type_error(&format!(
            "attribute name must be string, not '{}'",
            value::type_name(args[1])
        ));
    };
    methods::delete_attr(args[0], name.as_ptr(), name.len())
}

fn id_value(v: i64) -> i64 {
    if value::is_heap(v) {
        // Heap values are their own identity; the tag bits are masked off.
        return ops::int_result(v & !value::TAG_MASK);
    }
    // Immediates are plain tagged integers/specials, not objects. XOR with a
    // constant whose low bits are `0b111` keeps the result injective over
    // immediates and away from the heap tag (`0b010`), so it can never equal a
    // heap object's id.
    ops::int_result((v as u64 ^ 0x9e37_79b9_7f4a_7c17u64) as i64)
}

/// `dir()`.
///
/// Classes, instances and native modules have enumerable namespaces; every
/// other value raises `NotImplementedError` because this runtime has no
/// reflection table of builtin type methods.
fn dir(args: &[i64]) -> i64 {
    if args.is_empty() {
        // `dir()` is `sorted(locals())` of the calling frame; the runtime
        // entry is reachable through a first-class value, so recover the
        // innermost activation instead of the codegen-materialized statics.
        let Some(frame) = crate::exc::frame_at(0) else {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "dir() without arguments is not supported: Hydro has no frame namespace",
            );
        };
        let locals = crate::exc::frame_locals(&frame);
        let mut names: Vec<&str> = value::as_dict(locals)
            .map(|pairs| {
                pairs
                    .iter()
                    .filter_map(|(name, _)| value::as_str(*name))
                    .collect()
            })
            .unwrap_or_default();
        names.sort_unstable();
        return value::list_new(
            names
                .into_iter()
                .map(|name| value::str_alloc(name.to_string()))
                .collect(),
        );
    }
    let object = args[0];
    let mut names: Vec<String> = Vec::new();
    if let Some(state) = value::as_instance(object) {
        names.push("__class__".to_string());
        if value::class_has_instance_dict(state.class) {
            names.push("__dict__".to_string());
        }
        names.extend(
            state
                .attrs
                .snapshot()
                .into_iter()
                .filter(|(name, _)| !name.starts_with('\0'))
                .map(|(name, _)| name),
        );
        collect_class_names(state.class, &mut names);
        for ancestor in value::class_mro(state.class) {
            if let Some(class_state) = value::as_class(ancestor) {
                names.extend(
                    class_state
                        .slots
                        .iter()
                        .filter(|slot| slot.as_str() != "__dict__" && slot.as_str() != "__weakref__")
                        .cloned(),
                );
            }
        }
    } else if value::as_class(object).is_some() {
        names.push("__name__".to_string());
        names.push("__class__".to_string());
        collect_class_names(object, &mut names);
    } else if let Some(module) = value::as_module(object) {
        let module_name = module.name().to_string();
        if module_name == "errno" {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "dir() cannot enumerate 'errno': its names are resolved on demand",
            );
        }
        names.push("__name__".to_string());
        match stdlib::module(&module_name) {
            Some(spec) => {
                names.extend(spec.functions.iter().map(|f| f.name.to_string()));
                names.extend(spec.constants.iter().map(|c| c.name.to_string()));
            }
            None => {
                return exc::raise_with_message(
                    NOT_IMPLEMENTED_ERROR,
                    &format!(
                        "dir() cannot enumerate user module '{module_name}': Hydro keeps globals in a side store"
                    ),
                )
            }
        }
    } else if let Some(pairs) = value::as_namespace(object) {
        // A compiled module's namespace (or an `argparse.Namespace`) is a
        // native attribute bag; `dir()` lists its bound names.
        names.push("__class__".to_string());
        names.push("__dict__".to_string());
        names.extend(pairs.iter().map(|(name, _)| name.clone()));
    } else if value::exception_data(object).is_some() {
        return core_builtins::dir_value(object);
    } else if matches!(
        value::type_name(object),
        "NoneType" | "NotImplementedType"
    ) {
        // `None`/`NotImplemented` inherit the object protocol; `dir()` reports
        // it (plus their own `__bool__`) instead of raising.
        names.extend(
            core_builtins::OBJECT_PROTOCOL_NAMES
                .iter()
                .map(|name| (*name).to_string()),
        );
        names.push("__bool__".to_string());
    } else {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            &format!(
                "dir() is not supported for '{}' objects in Hydro",
                value::type_name(object)
            ),
        );
    }
    names.sort_unstable();
    names.dedup();
    // Append each name as it is allocated: a plain `Vec` buffer is invisible
    // to the conservative stack scan, so batching the allocations could let an
    // earlier name be collected.
    let result = value::list_new(Vec::new());
    for name in names {
        let text = value::str_alloc(name);
        let roots = crate::heap::root_values(&[text]);
        crate::container::list_append(result, text);
        crate::heap::release_roots(roots);
    }
    result
}

/// Appends the method/attribute names of `class` and its bases.
fn collect_class_names(class: i64, names: &mut Vec<String>) {
    let mut current = class;
    for _ in 0..1024 {
        let Some(state) = value::as_class(current) else {
            return;
        };
        names.extend(state.methods.iter().map(|(name, _, _)| name.clone()));
        names.extend(state.attrs.iter().map(|(name, _)| name.clone()));
        if state.base == NONE {
            return;
        }
        current = state.base;
    }
}

/// `vars([object])`: the instance/class attribute table, or a function value's
/// live `__dict__`. Module and builtin namespaces have no real mapping, so they
/// raise `TypeError` like CPython's "argument must have `__dict__`" path.
fn vars(args: &[i64]) -> i64 {
    if args.is_empty() {
        // `vars()` without an argument is `locals()` of the calling frame.
        return match crate::exc::frame_at(0) {
            Some(frame) => crate::exc::frame_locals(&frame),
            None => exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "vars() without arguments is not supported: Hydro has no frame namespace",
            ),
        };
    }
    let object = args[0];
    let pairs: Vec<(String, i64)> = if value::as_instance(object).is_some() {
        // `vars(obj)` reads `obj.__dict__`, so a class-level data descriptor
        // named `__dict__` (a property) participates.
        let mapping = crate::core::methods::getattr(object, b"__dict__".as_ptr(), 8);
        if exc::pending() {
            if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
                exc::clear();
                return type_error("vars() argument must have __dict__ attribute");
            }
            return NONE;
        }
        return mapping;
    } else if let Some(state) = value::as_class(object) {
        let mut pairs = Vec::with_capacity(state.methods.len() + state.attrs.len());
        pairs.extend(
            state
                .methods
                .iter()
                .map(|(name, function, _)| (name.clone(), *function)),
        );
        pairs.extend(state.attrs.iter().cloned());
        pairs
    } else if value::exception_data(object).is_some() {
        return crate::core::methods::getattr(object, b"__dict__".as_ptr(), 8);
    } else if value::function_has_attributes(object) {
        // Function values have a real `__dict__`; `vars(f)` is that live
        // mapping, like CPython, not a snapshot.
        return value::function_dict(object).unwrap_or_else(|| value::dict_new(Vec::new()));
    } else {
        return type_error(&format!(
            "vars() argument must have __dict__ attribute, not '{}'",
            value::type_name(object)
        ));
    };
    // Insert one entry at a time and root the freshly allocated key until the
    // dict owns it (see the comment in `dir`).
    let namespace = value::dict_new(Vec::new());
    for (name, item) in pairs {
        let key = value::str_alloc(name);
        let roots = crate::heap::root_values(&[key, item]);
        crate::container::dict_set(namespace, key, item);
        crate::heap::release_roots(roots);
    }
    namespace
}

/// Reads `name` from a globals mapping value without raising on a miss.
///
/// The runtime spells a module namespace as either a `dict` (`globals()` and
/// the compiler's direct `__import__` lowering) or a namespace pair list
/// (native module snapshots), so both are consulted.
fn mapping_get(mapping: i64, name: &str) -> Option<i64> {
    if let Some(entries) = value::as_dict(mapping) {
        return entries
            .iter()
            .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item));
    }
    value::as_namespace(mapping)?
        .iter()
        .find_map(|(key, item)| (key.as_str() == name).then_some(*item))
}

/// Package context for a relative `__import__`, mirroring CPython's
/// `_calc___package__`: the caller's `globals["__package__"]` wins, otherwise
/// the innermost running frame's module supplies its package.
///
/// The frame fallback reads `__package__` from the module's global store and,
/// when that is absent, treats a module carrying `__path__` as its own package
/// and every other module as living in its parent package. `None` means no
/// package could be determined.
fn import_package(globals_arg: i64) -> Result<Option<String>, i64> {
    if let Some(package) = mapping_get(globals_arg, "__package__") {
        return match value::as_str(package) {
            Some("") => Ok(None),
            Some(name) => Ok(Some(name.to_string())),
            None if package == NONE => Ok(None),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                "__package__ not set to a string",
            )),
        };
    }
    let Some(module) = (0..exc::frame_depth()).find_map(exc::frame_module_at) else {
        return Ok(None);
    };
    if let Some(package) = globals::lookup(&module, "__package__") {
        return match value::as_str(package) {
            Some("") => Ok(None),
            Some(name) => Ok(Some(name.to_string())),
            None if package == NONE => Ok(None),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                "__package__ not set to a string",
            )),
        };
    }
    // A package's `__package__` is its own name; only packages carry
    // `__path__`, so that read distinguishes them from plain modules.
    if globals::lookup(&module, "__path__").is_some() {
        return Ok(Some(module));
    }
    Ok(module.rsplit_once('.').map(|(parent, _)| parent.to_string()))
}

/// Imports an already-absolute `name` and applies CPython's `__import__`
/// binding rule.
///
/// `fromlist` requests the submodule instead of its top-level package. Its
/// truthiness follows Python's, so a list, tuple or string with any element
/// selects the full dotted module and an empty one the top-level package.
fn import_absolute(name: &str, name_value: i64, fromlist: i64) -> i64 {
    // CPython refuses to import over an explicit `None` entry: a name removed
    // through `sys.modules[name] = None` (as `import_fresh_module` does to
    // force a fresh load) makes the import raise `ImportError` instead of
    // binding `None`.
    if modules::registry_lookup(name) == Some(NONE) {
        return modules::importlib_util::raise_module_not_found(
            &format!("import of {name} halted; None in sys.modules"),
            name,
        );
    }
    let want_full = fromlist != NONE && value::truthy(fromlist);
    if !want_full {
        if let Some((top, _)) = name.split_once('.') {
            if modules::registry_lookup(top) == Some(NONE) {
                return modules::importlib_util::raise_module_not_found(
                    &format!("import of {top} halted; None in sys.modules"),
                    top,
                );
            }
            if let Some(module) = modules::registry_lookup(top) {
                // `import a.b` binds `a` but still imports and registers the
                // `a.b` submodule in `sys.modules`, exactly like CPython.
                if modules::registry_lookup(name).is_none() {
                    modules::importlib::call("import_module", &[name_value]);
                    if exc::pending() {
                        return NONE;
                    }
                }
                return module;
            }
        }
    }
    if let Some(module) = modules::registry_lookup(name) {
        return module;
    }
    // Defer to the import machinery for the exact `ModuleNotFoundError`, then
    // prefer the registered module value: `importlib.import_module` may build a
    // temporary namespace object that does not answer `getattr`.
    let imported = modules::importlib::call("import_module", &[name_value]);
    if exc::pending() {
        return NONE;
    }
    modules::registry_lookup(name).unwrap_or(imported)
}

/// `__import__(name, globals=None, locals=None, fromlist=(), level=0)`.
///
/// The entry point for both call shapes: `builtins.__import__(...)` (through
/// [`call`]), the compiler's direct `__import__` lowering and the runtime
/// keyword binder all reach it with a positional five-slot vector. Missing
/// optional slots are `None`, which is how the defaults (`globals=None`,
/// `locals=None`, `fromlist=()`, `level=0`) are spelled.
///
/// A positive `level` is a relative import: the package comes from the
/// `globals` mapping's `__package__`, falling back to the innermost running
/// frame's module. The name is resolved with
/// `importlib._bootstrap._resolve_name`'s dot rules and then imported exactly
/// like the equivalent absolute name.
///
/// Resolution is registry-based, matching `importlib.import_module`: names the
/// program cannot see statically still resolve to their already-loaded module
/// value, and unknown names raise `ModuleNotFoundError`.
pub(crate) fn import_from_core(args: &[i64]) -> i64 {
    if args.len() > 5 {
        return type_error(&format!(
            "__import__() takes at most 5 arguments ({} given)",
            args.len()
        ));
    }
    let Some(name_value) = args.first().copied() else {
        return type_error("__import__() missing required argument 'name' (pos 1)");
    };
    let Some(name) = value::as_str(name_value) else {
        return type_error(&format!(
            "__import__() argument 1 must be str, not '{}'",
            value::type_name(name_value)
        ));
    };
    let mut name = name.to_string();
    let level_arg = args.get(4).copied().unwrap_or(NONE);
    let level = match value::as_integer(level_arg) {
        Some(level) => level,
        None if value::truthy(level_arg) => {
            return type_error(&format!(
                "__import__() argument 5 must be int, not '{}'",
                value::type_name(level_arg)
            ));
        }
        None => 0,
    };
    if level < 0 {
        return exc::raise_with_message(VALUE_ERROR, "level must be >= 0");
    }
    let mut name_value = name_value;
    if level != 0 {
        let package = match import_package(args.get(1).copied().unwrap_or(NONE)) {
            Ok(Some(package)) => package,
            Ok(None) => {
                return exc::raise_with_message(
                    IMPORT_ERROR,
                    "attempted relative import with no known parent package",
                );
            }
            Err(raised) => return raised,
        };
        // `_resolve_name` strips `level - 1` components from the package, so a
        // level beyond the package's depth escapes the top-level package.
        // Bounding it here also keeps the synthesized dot prefix small.
        let parts = package.split('.').filter(|part| !part.is_empty()).count();
        let level = usize::try_from(level).unwrap_or(usize::MAX);
        if level > parts {
            return exc::raise_with_message(
                IMPORT_ERROR,
                "attempted relative import beyond top-level package",
            );
        }
        let package_value = value::str_alloc(package);
        let roots = crate::heap::root_values(&[package_value]);
        let dotted = format!("{}{name}", ".".repeat(level));
        let resolved = modules::importlib::resolve_relative(&dotted, package_value);
        crate::heap::release_roots(roots);
        match resolved {
            Ok(resolved) => {
                name = resolved;
                name_value = value::str_alloc(name.clone());
            }
            Err(raised) => return raised,
        }
    }
    let roots = crate::heap::root_values(&[name_value]);
    let result = import_absolute(&name, name_value, args.get(3).copied().unwrap_or(NONE));
    crate::heap::release_roots(roots);
    result
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(builtins_dispatch),
    call_kw: Some(builtins_dispatch_kw),
    constant: Some(constant_hook),
    getattr: Some(attribute),
    names: Some(names),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// `builtins` positional dispatch plus the runtime-only shape `format(value)`
/// (CPython's `format_spec` defaults to the empty string).
fn builtins_dispatch(function: &str, args: &[i64]) -> i64 {
    // `types.CodeType.__init__` (the wrapper descriptor mock.py inspects):
    // code objects are immutable, so the initializer is a no-op.
    if function == "__code_init__" {
        return NONE;
    }
    if function == "format" && args.len() == 1 {
        let argv = [args[0], value::str_from_bytes(b"")];
        return core_builtins::call_builtin(Builtin::Format, 2, argv.as_ptr());
    }
    call(function, args)
}

/// Keyword dispatch for `builtins`.
///
/// The generic binder moves declared leading parameters into their positional
/// slots, so an empty keyword list means "call the positional implementation".
/// The remaining names are either duplicate spellings of a declared parameter
/// or the keyword-only `compile(..., _feature_version=...)`.
fn builtins_dispatch_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if keywords.is_empty() {
        return builtins_dispatch(function, args);
    }
    let mut bound = args.to_vec();
    for (name, item) in keywords {
        let slot = match (function, name.as_str()) {
            ("enumerate", "start") => 1,
            // `pow(base, exp, mod=None)` binds all three by name.
            ("pow", "base") => 0,
            ("pow", "exp") => 1,
            ("pow", "mod") => 2,
            ("format", "value") => 0,
            ("format", "format_spec") => 1,
            // `exec(source, globals=None, locals=None, /, *, closure=None)`:
            // the keyword-only closure slot. The frontend usually binds it
            // positionally already; this covers dynamic calls.
            ("exec", "closure") => 3,
            // `compile`'s only keyword-only parameter; the compiler accepts
            // any feature version and ignores it. Every other parameter was
            // already bound to its positional slot.
            ("compile", "_feature_version") => continue,
            // `dict(**kwargs)` and `type(name, bases, ns, **kwds)` keep their
            // dynamic names for the module's keyword dispatcher; for any
            // other builtin it reports the unexpected name.
            _ => return call_kw(function, args, keywords),
        };
        while bound.len() <= slot {
            bound.push(NONE);
        }
        if bound[slot] != NONE {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}() got multiple values for argument '{name}'"),
            );
        }
        bound[slot] = *item;
    }
    builtins_dispatch(function, &bound)
}

/// Constant adapter for the legacy `constant_value` arms.
fn constant_hook(name: &str) -> Option<i64> {
    if name == "EncodingWarning" {
        return Some(crate::modules::warnings::constant("EncodingWarning"));
    }
    Some(constant(name))
}

/// Materialises builtin type values the central spec names as functions.
///
/// `complex` and `slice` are cached class objects in the runtime, so the
/// module attribute must be the class itself (`type(1j) is builtins.complex`
/// and `isinstance(1j, builtins.complex)`); the callable spec remains the
/// construction path. `object` and the runtime-only `eval`/`exec` function
/// values are also served here.
fn attribute(name: &str) -> Option<i64> {
    // The compiler's canonical builtin-function singletons: `pickle` resolves
    // `iter` by identity (`builtins.iter`), and CPython's builtins are
    // singletons. Type spellings keep their dedicated values below.
    if let Some(builtin) = Builtin::from_name(name) {
        if name != "object" {
            return Some(value::builtin_function_new(builtin));
        }
    }
    match name {
        "object" => Some(value::object_class()),
        "complex" => Some(core_builtins::complex_class()),
        "slice" => Some(core_builtins::slice_class()),
        "eval" => Some(value::builtin_function_new(Builtin::Eval)),
        "exec" => Some(value::builtin_function_new(Builtin::Exec)),
        // Native exception slots installed on every exception class. Method
        // binding resolves their `builtins` module spelling through this
        // table, so `super().__new__(...)` and `__init__` stay callable.
        "__exception_new__" => Some(value::native_function_new(
            "builtins",
            "__exception_new__",
            usize::MAX,
        )),
        "__exception_init__" => Some(value::native_function_new(
            "builtins",
            "__exception_init__",
            usize::MAX,
        )),
        // The CPython 3.14 exception additions are not in the central spec
        // (no `ExcKind` tag); serve them as derived class values so
        // `getattr(builtins, name)` and `dir(builtins)` observe them.
        _ => exc::dynamic_exception_class(name),
    }
}

/// Extra names `vars(builtins)` lists beyond the central spec.
fn names() -> &'static [&'static str] {
    &[
        "eval",
        "exec",
        "PythonFinalizationError",
        "_IncompleteInputError",
    ]
}

#[cfg(test)]
mod tests;

/// `object.__init__` arity: extra arguments are tolerated only when the
/// receiver's type overrides `object.__new__` (CPython's `tp_new != object_new`
/// test), because that allocator already consumed them.
#[cfg(test)]
mod object_init_tests {
    use super::*;

    #[test]
    fn object_init_rejects_extra_arguments_without_a_custom_new() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let class = value::class_new("Plain".to_string(), NONE, Vec::new());
        let instance = value::instance_new(class);
        let extra = value::encode_int(1).expect("representable");
        assert_eq!(call("__object_init__", &[instance, extra]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "object.__init__() takes exactly one argument (the instance to initialize)"
        );

        // A class that supplies its own allocator already consumed the extra
        // arguments, so the inherited initializer accepts them.
        exc::init();
        let new = value::function_new(1, 1, "__new__".to_string());
        let custom = value::class_new(
            "Custom".to_string(),
            NONE,
            vec![("__new__".to_string(), new)],
        );
        let instance = value::instance_new(custom);
        assert_eq!(call("__object_init__", &[instance, extra]), NONE);
        assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    }
}

#[cfg(test)]
mod sizeof_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    #[test]
    fn object_sizeof_of_an_int_matches_int_layout() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // `object.__sizeof__(1)` (GH-117195) must not crash and reports the
        // same size as `int.__sizeof__`.
        assert_eq!(call("__object_sizeof__", &[int(0)]), int(36));
        assert_eq!(call("__object_sizeof__", &[int(1)]), int(36));
        let power = value::bigint_new(BigInt::from(1) << 30usize);
        assert_eq!(call("__object_sizeof__", &[power]), int(40));
        assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    fn string(text: &str) -> i64 {
        value::str_from_bytes(text.as_bytes())
    }

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    #[test]
    fn relative_import_resolves_against_the_globals_package() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let globals = value::dict_new(vec![(string("__package__"), string("os"))]);
        let args = [
            string("path"),
            globals,
            NONE,
            value::tuple_new(vec![string("path")]),
            int(1),
        ];
        let module = import_from_core(&args);
        assert!(
            !exc::pending(),
            "unexpected exception: {}",
            value::to_string(exc::pending_value())
        );
        assert_eq!(
            module,
            modules::registry_lookup("os.path").expect("os.path is registered")
        );
    }

    #[test]
    fn relative_import_without_a_package_reports_cpython_message() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let args = [
            string(".x"),
            value::dict_new(Vec::new()),
            NONE,
            value::tuple_new(Vec::new()),
            int(1),
        ];
        assert_eq!(import_from_core(&args), NONE);
        assert_eq!(exc::pending_tag(), IMPORT_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "attempted relative import with no known parent package"
        );
    }

    #[test]
    fn relative_import_beyond_top_level_package_is_rejected() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let globals = value::dict_new(vec![(string("__package__"), string("os"))]);
        let args = [
            string("path"),
            globals,
            NONE,
            value::tuple_new(vec![string("path")]),
            int(2),
        ];
        assert_eq!(import_from_core(&args), NONE);
        assert_eq!(exc::pending_tag(), IMPORT_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "attempted relative import beyond top-level package"
        );
    }
}

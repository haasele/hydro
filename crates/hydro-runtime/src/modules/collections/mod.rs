//! `collections.defaultdict`.
//!
//! The container keeps insertion-ordered `(key, value)` pairs like `dict`,
//! plus a `default_factory` value. Missing-key subscripting invokes the
//! factory once, inserts the result and returns it. A `None` factory raises
//! `KeyError`, matching CPython.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::container;
use crate::core::globals;
use crate::core::iter;
use crate::core::methods;
use crate::core::ops;
use crate::exc::{self, ATTRIBUTE_ERROR, INDEX_ERROR, KEY_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::value::{self, FunctionBody, ParamMeta, FALSE, NONE};
use hydro_ir::{stdlib, MethodKind, ParamKind};

use super::ModuleDef;
use super::*;

/// State of a `collections.defaultdict`.
pub(crate) struct DefaultDictState {
    pub(crate) factory: i64,
    /// Insertion-ordered entries with the same hashed index as `dict`, so
    /// lookups, inserts and deletes stay O(1) even for large defaults.
    pub(crate) pairs: container::DictData,
}

/// Instance attribute holding a `defaultdict` subclass instance's factory.
///
/// CPython's `defaultdict` is a `dict` subclass, so a user subclass keeps its
/// `default_factory` slot and inherits the whole mapping surface. Hydro
/// represents the subclass instance as an attribute bag whose mapping lives in
/// the native-`dict`-subclass storage; this attribute carries the factory that
/// `__missing__` consults.
const DEFAULTDICT_FACTORY_ATTR: &str = "default_factory";

/// `defaultdict.__init__(self, default_factory=None, /)` for subclass
/// instances. The plain `collections.defaultdict` constructor is the native
/// builder (`defaultdict_construct`); this entry runs only through a user
/// subclass's inherited `__init__`.
pub(crate) extern "C" fn defaultdict_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, default_factory)`.
    let (instance, factory) = unsafe { (*argv, *argv.add(1)) };
    if value::instance_class_value(instance).is_none() {
        return type_error("defaultdict.__init__() called on a non-instance");
    }
    let roots = heap::root_values(&[instance, factory]);
    value::instance_setattr(instance, DEFAULTDICT_FACTORY_ATTR.to_string(), factory);
    // Materialise the mapping storage eagerly, exactly like CPython's dict
    // base: reading the instance as a mapping never has to create it later.
    let _ = value::native_dict_data(instance, true);
    heap::release_roots(roots);
    NONE
}

/// `defaultdict.__missing__(self, key)` for subclass instances: run the
/// factory, store the result and return it. A `None` factory raises the same
/// `KeyError` the plain constructor raises.
pub(crate) extern "C" fn defaultdict_missing_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, key)`.
    let (instance, key) = unsafe { (*argv, *argv.add(1)) };
    let roots = heap::root_values(&[instance, key]);
    let Some(storage) = value::native_dict_data(instance, true) else {
        heap::release_roots(roots);
        return type_error("descriptor '__missing__' requires a 'defaultdict' object");
    };
    let factory = value::instance_attr(instance, DEFAULTDICT_FACTORY_ATTR).unwrap_or(NONE);
    if factory == NONE {
        heap::release_roots(roots);
        return exc::raise_key_error(key);
    }
    let default = factory_value(factory);
    if !exc::pending() {
        container::dict_set(storage, key, default);
    }
    heap::release_roots(roots);
    if exc::pending() {
        NONE
    } else {
        default
    }
}

/// The native `defaultdict` class as `type()` reports it.
///
/// Derives from `dict` so a user subclass is a native-`dict` subclass instance:
/// the mapping protocol (`__getitem__`, `keys`, `values`, ...) is inherited and
/// a miss reaches the subclass's `__missing__`, whose `super()` call runs
/// [`defaultdict_missing_entry`].
pub(crate) fn defaultdict_native_class() -> i64 {
    let base = value::dict_class();
    let base_roots = heap::root_values(std::slice::from_ref(&base));
    let init = value::native_function_new("collections", "defaultdict.__init__", 2);
    let missing = value::native_function_new("collections", "defaultdict.__missing__", 2);
    let roots = heap::root_values(&[init, missing]);
    value::function_set_signature(
        init,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "default_factory".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(init, defaultdict_init_entry as *const () as usize);
    value::function_set_signature(
        missing,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "key".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(missing, defaultdict_missing_entry as *const () as usize);
    let class = value::class_new_multi(
        "defaultdict".to_string(),
        vec![base],
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("__missing__".to_string(), missing, MethodKind::Normal),
        ],
        vec![
            (
                "__module__".to_string(),
                value::str_alloc("collections".to_string()),
            ),
            (
                value::NATIVE_DEFAULTDICT_CLASS_MARKER.to_string(),
                value::TRUE,
            ),
        ],
    );
    heap::release_roots(roots);
    heap::release_roots(base_roots);
    class
}


fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// Moves a class's `__repr__` out of the method table and into the class
/// attributes.
///
/// `pprint` keys its dispatch table by `type(obj).__repr__` and by
/// `_collections.<Class>.__repr__`; both must be the *same object*. A method
/// entry returns a fresh bound-method value on every read, while a plain class
/// attribute returns the stored function itself, so the two lookups agree
/// (and the function still binds its receiver because it carries a `self`
/// signature and a full-argv entry).
fn take_repr(
    methods: &mut Vec<(String, i64, MethodKind)>,
) -> Vec<(String, i64)> {
    match methods.iter().position(|(name, _, _)| name == "__repr__") {
        Some(index) => {
            let (_, function, _) = methods.remove(index);
            vec![("__repr__".to_string(), function)]
        }
        None => Vec::new(),
    }
}

/// Installs the receiver-binding signature on a stored `__repr__` attribute.
fn repr_attr_signature(function: i64, entry: usize) {
    value::function_set_signature(
        function,
        vec![ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        }],
    );
    value::function_set_full_entry(function, entry);
}

fn attribute_error(name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'defaultdict' object has no attribute '{name}'"),
    )
}

/// Collects `source` into insertion-ordered pairs, last value winning for a
/// duplicate key, exactly like `dict(source)`.
///
/// The pairs live only in Rust memory that the collector does not scan, so the
/// caller takes a root marker first and keeps it until
/// [`value::defaultdict_new`] makes the result own every value. This function
/// roots each pair it appends.
fn defaultdict_collect(source: i64) -> Result<Vec<(i64, i64)>, i64> {
    if let Some(pairs) = value::as_dict(source) {
        return Ok(pairs.to_vec());
    }
    if let Some((data, _)) = value::defaultdict_data(source) {
        return Ok(data.live_entries().collect());
    }
    let iterator = iter::iter_of(source);
    if exc::pending() {
        return Err(NONE);
    }
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    let mut index = 0usize;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        let Some(items) = value::as_list(item).or_else(|| value::as_tuple(item)) else {
            return Err(type_error(&format!(
                "cannot convert dictionary update sequence element #{index} to a sequence"
            )));
        };
        if items.len() != 2 {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "dictionary update sequence element #{index} has length {}; 2 is required",
                    items.len()
                ),
            ));
        }
        let (key, entry) = (items[0], items[1]);
        if let Some(name) = container::unhashable_name(key) {
            return Err(type_error(&container::unhashable_message(name)));
        }
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = entry,
            None => {
                heap::root_values(&[key, entry]);
                pairs.push((key, entry));
            }
        }
        index += 1;
    }
    Ok(pairs)
}

fn is_callable_value(v: i64) -> bool {
    // A class object is callable (`defaultdict(deque)` is the common idiom),
    // so share the `callable()` predicate instead of only accepting function
    // values and instance `__call__` classes.
    value::truthy(crate::core::builtins::callable(v))
}

/// `defaultdict(default_factory=None, /, initial=(), **kwargs)`: the factory
/// must be callable or `None`, the optional second positional argument is a
/// mapping or an iterable of key/value pairs, and every keyword is a data key
/// (the factory name is positional-only in CPython).
fn defaultdict_construct(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let factory = args.first().copied().unwrap_or(NONE);
    if factory != NONE && !is_callable_value(factory) {
        return type_error(&format!(
            "defaultdict() first argument must be callable or None, not {}",
            value::type_name(factory)
        ));
    }
    if args.len() > 2 {
        return type_error(&format!(
            "dict expected at most 1 argument, got {}",
            args.len() - 1
        ));
    }
    let mark = heap::root_values(std::slice::from_ref(&factory));
    let mut pairs = match args.get(1).copied() {
        Some(source) => match defaultdict_collect(source) {
            Ok(pairs) => pairs,
            Err(error) => {
                heap::release_roots(mark);
                return error;
            }
        },
        None => Vec::new(),
    };
    for (name, value) in keywords {
        let key = value::str_alloc(name.clone());
        heap::root_values(&[key, *value]);
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = *value,
            None => pairs.push((key, *value)),
        }
    }
    let result = value::defaultdict_new(factory, pairs);
    heap::release_roots(mark);
    result
}

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    if let Some(method) = function.strip_prefix("OrderedDict.") {
        return ordereddict_method(method, args);
    }
    if let Some(method) = function.strip_prefix("UserDict.") {
        return userdict_method(method, args);
    }
    if let Some(method) = function.strip_prefix("UserList.") {
        return userlist_method(method, args);
    }
    if let Some(method) = function.strip_prefix("UserString.") {
        return userstring_method(method, args);
    }
    if let Some(op) = function.strip_prefix("deque.").and_then(deque_op) {
        return deque_call(op, args);
    }
    if let Some(method) = function.strip_prefix("Counter.") {
        return counter_method(method, args);
    }
    match function {
        "OrderedDict" => ordereddict_new(args, &[]),
        "Counter" => counter_new(args, &[]),
        "defaultdict" => defaultdict_construct(args, &[]),
        "namedtuple" => namedtuple(args),
        // The frontend synthesizes the class-form `typing.NamedTuple` as a
        // plain class with `_fields`; this installs the generated record
        // methods (`__repr__`, `_make`, `_replace`, ...) on it.
        "_install_namedtuple" => install_namedtuple(args),
        // `namedtuple.__new__` is implicitly a static method: the class comes
        // from the caller (directly or through a `super().__new__` value), not
        // from a bound receiver.
        "_namedtuple_new" | "_namedtuple_class_new" => {
            let Some(&class) = args.first() else {
                return type_error("__new__() missing required argument 'cls'");
            };
            let required = if value::as_class(class).is_some() {
                1 + field_names(class).len()
            } else {
                1
            };
            if args.len() < required {
                return type_error(&format!(
                    "__new__() takes at least {required} positional arguments ({} given)",
                    args.len()
                ));
            }
            if function == "_namedtuple_class_new" {
                class_form_new_entry(args.as_ptr())
            } else {
                namedtuple_new_entry(args.as_ptr())
            }
        }
        "_count_elements" => count_elements(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'collections' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch: `defaultdict(list, a=1)` stores the keyword names
/// as keys, `OrderedDict(**items)` keeps the keyword names as keys and
/// `Counter(**kwds)` counts them. No other `collections` constructor accepts
/// dynamic keywords.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // The shared binder moves every declared parameter name into the
    // positional vector first. A call whose keywords were all declared
    // (`namedtuple(..., module="m")`) therefore reaches this dispatcher with
    // none left and follows the positional path.
    if keywords.is_empty() {
        return call(function, args);
    }
    match function {
        "defaultdict" => defaultdict_construct(args, keywords),
        "OrderedDict" => ordereddict_new(args, keywords),
        "Counter" => counter_new(args, keywords),
        "Counter.update" | "Counter.subtract" => {
            counter_method_keywords(args, keywords, function == "Counter.subtract")
        }
        _ => type_error(&format!(
            "collections.{function}() does not accept keyword arguments"
        )),
    }
}

/// Identity-stable `defaultdict` native function shared by `collections` and
/// `_collections`.
///
/// `module_get_named` normally allocates a fresh native function per access;
/// `collections.defaultdict is _collections.defaultdict` is observable, so the
/// alias must be one value. The cache lives in the globals registry, which
/// roots it for the collector.
pub(crate) fn defaultdict_function() -> i64 {
    if let Some(cached) = globals::registry_get("collections.defaultdict") {
        return cached;
    }
    let function = value::native_function_new("collections", "defaultdict", 1);
    globals::registry_set("collections.defaultdict", function);
    function
}

/// Produces the value stored for a missing key. The caller checks that the
/// factory is not `None`.
fn factory_value(factory: i64) -> i64 {
    let Some(function) = value::as_function(factory) else {
        if !is_callable_value(factory) {
            return type_error("default_factory is not callable");
        }
        return crate::builtins::call(factory, 0, std::ptr::null());
    };
    if let FunctionBody::Builtin(builtin) = &function.body {
        match builtin {
            hydro_ir::Builtin::Int => return value::encode_int(0).unwrap_or(NONE),
            hydro_ir::Builtin::Float => return value::float_new(0.0),
            hydro_ir::Builtin::Str => return value::str_alloc(String::new()),
            hydro_ir::Builtin::List => return value::list_new(Vec::new()),
            hydro_ir::Builtin::Dict => return value::dict_new(Vec::new()),
            hydro_ir::Builtin::Set => return value::set_new(Vec::new()),
            _ => {}
        }
    }
    crate::builtins::call(factory, 0, std::ptr::null())
}

/// `dd[key]`: returns the stored value, or inserts and returns the default.
pub(crate) fn getitem(dd: i64, key: i64) -> i64 {
    if let Some(name) = container::unhashable_name(key) {
        return type_error(&container::unhashable_message(name));
    }
    let pending_before = exc::pending();
    let hash = container::key_hash(key);
    if !pending_before && exc::pending() {
        return NONE;
    }
    let (factory, existing) = {
        let Some((data, factory)) = value::defaultdict_data(dd) else {
            return type_error("'defaultdict' object is not subscriptable");
        };
        let existing = data.get_hashed(hash, key);
        if !pending_before && exc::pending() {
            return NONE;
        }
        (factory, existing)
    };
    if let Some(existing) = existing {
        return existing;
    }
    if factory == NONE {
        return exc::raise_key_error(key);
    }
    let default = factory_value(factory);
    if exc::pending() {
        return NONE;
    }
    // Re-check after the factory call: the factory may allocate and collect.
    let roots = heap::root_values(&[key, default]);
    let result = match value::defaultdict_state_mut(dd) {
        Some(mut state) => {
            let pending_before = exc::pending();
            match state.pairs.get_hashed(hash, key) {
                Some(existing) => {
                    if !pending_before && exc::pending() {
                        heap::release_roots(roots);
                        return NONE;
                    }
                    existing
                }
                None => {
                    if !pending_before && exc::pending() {
                        heap::release_roots(roots);
                        return NONE;
                    }
                    container::dict_insert_barrier_hashed(
                        dd,
                        &mut state.pairs,
                        hash,
                        key,
                        default,
                    );
                    if exc::pending() {
                        heap::release_roots(roots);
                        return NONE;
                    }
                    default
                }
            }
        }
        None => default,
    };
    heap::release_roots(roots);
    result
}

/// `dd[key] = value`.
pub(crate) fn setitem(dd: i64, key: i64, new_value: i64) -> i64 {
    if let Some(name) = container::unhashable_name(key) {
        return type_error(&container::unhashable_message(name));
    }
    if let Some(mut state) = value::defaultdict_state_mut(dd) {
        container::dict_insert_barrier(dd, &mut state.pairs, key, new_value);
    }
    NONE
}

/// `del dd[key]`: removes the entry. A missing key raises `KeyError` with the
/// key's `repr` and unhashable keys raise `TypeError`.
pub(crate) fn delitem(dd: i64, key: i64) -> i64 {
    if let Some(name) = container::unhashable_name(key) {
        return type_error(&container::unhashable_message(name));
    }
    let pending_before = exc::pending();
    let hash = container::key_hash(key);
    if !pending_before && exc::pending() {
        return NONE;
    }
    let mut state = match value::defaultdict_state_mut(dd) {
        Some(state) => state,
        None => return type_error("'defaultdict' object does not support item deletion"),
    };
    match state.pairs.remove_hashed(hash, key) {
        Some(_) => {
            // `as_defaultdict` hands out the dense entry slice, so keep the
            // backing store free of interior tombstones after a delete.
            if state.pairs.has_tombstones() {
                state.pairs.compact();
            }
            NONE
        }
        None => {
            if !pending_before && exc::pending() {
                return NONE;
            }
            drop(state);
            exc::raise_key_error(key)
        }
    }
}

fn check_arity(method: &str, argc: usize, min: usize, max: usize) -> Option<i64> {
    if argc >= min && argc <= max {
        return None;
    }
    let message = if min == max {
        format!("defaultdict.{method}() takes {min} argument(s) ({argc} given)")
    } else {
        format!("defaultdict.{method}() takes {min} to {max} arguments ({argc} given)")
    };
    Some(type_error(&message))
}

fn check_hashable(key: i64) -> Option<i64> {
    container::unhashable_name(key).map(|name| type_error(&container::unhashable_message(name)))
}

/// Builds the `keys()`/`values()`/`items()` result from a pair snapshot.
fn view_list(method: &str, pairs: Vec<(i64, i64)>) -> i64 {
    match method {
        "items" => {
            let result = value::list_new(Vec::new());
            for (key, item) in pairs {
                let pair = value::tuple_new(vec![key, item]);
                if let Some(mut items) = value::list_items_mut(result) {
                    items.push(pair);
                    crate::heap::write_barrier_edge(result, pair);
                }
            }
            result
        }
        "keys" => value::list_new(pairs.into_iter().map(|(key, _)| key).collect()),
        _ => value::list_new(pairs.into_iter().map(|(_, item)| item).collect()),
    }
}

// -------------------------------------------------------------------------
// collections.UserDict
// -------------------------------------------------------------------------

/// Attribute holding a `UserDict`'s backing `dict`. CPython's class exposes the
/// backing store as the public `data` attribute, and `pprint` formats through
/// exactly that name.
const USERDICT_DATA_ATTR: &str = "data";

/// Whether `obj` is a `UserDict` (or subclass) instance.
fn userdict_instance(obj: i64) -> bool {
    value::instance_class_value(obj)
        .is_some_and(|class| value::is_subclass_of(class, userdict_class()))
}

/// Snapshot of the backing pairs; a missing store reads as empty.
fn userdict_pairs(obj: i64) -> Vec<(i64, i64)> {
    value::instance_attr(obj, USERDICT_DATA_ATTR)
        .and_then(value::as_dict)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default()
}

/// The pairs of a `|`/`|=` operand: another `UserDict` or a real `dict`.
fn userdict_mapping_operand(other: i64) -> Option<Vec<(i64, i64)>> {
    if userdict_instance(other) {
        return Some(userdict_pairs(other));
    }
    value::as_dict(other).map(|pairs| pairs.to_vec())
}

/// Replaces the backing store with `pairs`.
fn userdict_store(obj: i64, pairs: Vec<(i64, i64)>) {
    let data = value::dict_new(pairs);
    value::instance_setattr(obj, USERDICT_DATA_ATTR.to_string(), data);
}

/// Collects a constructor/update source into pairs. A `UserDict` source keeps
/// its mapping semantics (its backing dict), not its key iteration.
fn userdict_collect(source: i64) -> Result<Vec<(i64, i64)>, i64> {
    if userdict_instance(source) {
        return Ok(userdict_pairs(source));
    }
    ordereddict_collect(source)
}

/// `self` of a `UserDict` method, validated like CPython's descriptors.
fn userdict_receiver(method: &str, args: &[i64]) -> Result<i64, i64> {
    let Some(&obj) = args.first() else {
        return Err(type_error(&format!(
            "UserDict.{method}() missing required argument 'self'"
        )));
    };
    if !userdict_instance(obj) {
        return Err(type_error(&format!(
            "descriptor '{method}' for 'UserDict' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        )));
    }
    Ok(obj)
}

/// `UserDict.__init__(self, dict=None, /, **kwargs)`.
extern "C" fn userdict_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, dict, kwargs)`.
    userdict_init(unsafe { *argv }, unsafe { *argv.add(1) }, unsafe {
        *argv.add(2)
    })
}

fn userdict_init(instance: i64, source: i64, keywords: i64) -> i64 {
    if !userdict_instance(instance) {
        return type_error("UserDict.__init__() called on a non-UserDict instance");
    }
    let mark = heap::root_values(&[]);
    let mut pairs = if source == NONE {
        Vec::new()
    } else {
        match userdict_collect(source) {
            Ok(pairs) => pairs,
            Err(error) => {
                heap::release_roots(mark);
                return error;
            }
        }
    };
    for (key, item) in keywords_of(keywords) {
        heap::root_values(&[key, item]);
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = item,
            None => pairs.push((key, item)),
        }
    }
    userdict_store(instance, pairs);
    heap::release_roots(mark);
    NONE
}

/// `(key, value)` pairs of the `**kwargs` dict the binder materialised.
fn keywords_of(item: i64) -> Vec<(i64, i64)> {
    value::as_dict(item)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default()
}

/// `UserDict[key] = value` into the backing dict.
fn userdict_set(obj: i64, key: i64, item: i64) {
    if let Some(data) = value::instance_attr(obj, USERDICT_DATA_ATTR) {
        if let Some(mut pairs) = value::dict_pairs_mut(data) {
            container::dict_insert_barrier(data, &mut *pairs, key, item);
            return;
        }
    }
    userdict_store(obj, vec![(key, item)]);
}

/// Calls a subclass's `__missing__` hook for a missing key, binding `self`
/// through the shared method binder. The hook lives on the class (not the
/// instance dictionary), matching `UserDict.__getitem__`'s
/// `self.__class__.__missing__(self, key)`.
fn userdict_missing(obj: i64, key: i64) -> Option<i64> {
    let class = value::instance_class_value(obj)?;
    let (kind, function) = match value::class_lookup(class, "__missing__")? {
        value::ClassEntry::Method(kind, function) => (kind, function),
        value::ClassEntry::Attr(function) if value::as_function(function).is_some() => {
            (MethodKind::Normal, function)
        }
        value::ClassEntry::Attr(_) => return None,
    };
    Some(crate::core::methods::call_user_method(
        obj,
        class,
        kind,
        function,
        "__missing__",
        &[key],
        &[],
    ))
}

/// `UserDict.__repr__`: the backing dict's rendering.
extern "C" fn userdict_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one slot (`self`).
    userdict_method("__repr__", unsafe { std::slice::from_raw_parts(argv, 1) })
}

/// `UserDict.update(self, other=(), /, **kwargs)`.
extern "C" fn userdict_update_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, other, kwargs)`.
    userdict_update(unsafe { std::slice::from_raw_parts(argv, 3) })
}

/// `UserDict.fromkeys(cls, iterable, value=None)`.
extern "C" fn userdict_fromkeys_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(cls, iterable, value)`.
    userdict_fromkeys(unsafe { std::slice::from_raw_parts(argv, 3) })
}

fn userdict_fromkeys(args: &[i64]) -> i64 {
    let Some(&class) = args.first() else {
        return type_error("UserDict.fromkeys() missing required argument 'cls'");
    };
    let Some(&iterable) = args.get(1) else {
        return type_error("UserDict.fromkeys() missing required argument 'iterable'");
    };
    let default = args.get(2).copied().unwrap_or(NONE);
    let iterator = iter::iter_of(iterable);
    if exc::pending() {
        return NONE;
    }
    let mark = heap::root_values(&[]);
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    loop {
        let mut key = NONE;
        let status = iter::iter_next(iterator, &mut key);
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        if status == 0 {
            break;
        }
        heap::root_values(&[key, default]);
        if container::dict_find(&pairs, key).is_none() {
            pairs.push((key, default));
        }
    }
    let instance = value::instance_new(class);
    userdict_store(instance, pairs);
    heap::release_roots(mark);
    instance
}

/// Merges `source` and the binder's `**kwargs` dict into `UserDict`.
fn userdict_update(args: &[i64]) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("UserDict.update() missing required argument 'self'");
    };
    if !userdict_instance(obj) {
        return type_error("UserDict.update() called on a non-UserDict instance");
    }
    let source = args.get(1).copied().unwrap_or(NONE);
    let keywords = args.get(2).copied().unwrap_or(NONE);
    let mark = heap::root_values(&[]);
    let mut pairs = userdict_pairs(obj);
    if source != NONE {
        match userdict_collect(source) {
            Ok(incoming) => {
                for (key, item) in incoming {
                    heap::root_values(&[key, item]);
                    match container::dict_find(&pairs, key) {
                        Some(position) => pairs[position].1 = item,
                        None => pairs.push((key, item)),
                    }
                }
            }
            Err(error) => {
                heap::release_roots(mark);
                return error;
            }
        }
    }
    for (key, item) in keywords_of(keywords) {
        heap::root_values(&[key, item]);
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = item,
            None => pairs.push((key, item)),
        }
    }
    userdict_store(obj, pairs);
    heap::release_roots(mark);
    NONE
}

/// Implements the native `UserDict` method bodies. CPython's `UserDict`
/// implements `MutableMapping` on top of `self.data`; the methods here operate
/// on the same real `dict` so `data`, `repr`, insertion order and equality all
/// agree with the stdlib class.
fn userdict_method(name: &str, args: &[i64]) -> i64 {
    if name == "fromkeys" {
        return userdict_fromkeys(args);
    }
    let obj = match userdict_receiver(name, args) {
        Ok(obj) => obj,
        Err(error) => return error,
    };
    match name {
        "__len__" => value::encode_int(userdict_pairs(obj).len() as i64).unwrap_or(NONE),
        "__getitem__" => {
            let Some(&key) = args.get(1) else {
                return type_error("UserDict.__getitem__() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let pairs = userdict_pairs(obj);
            if let Some(position) = container::dict_find(&pairs, key) {
                return pairs[position].1;
            }
            // CPython's `UserDict.__getitem__` consults the *class* hook, so a
            // subclass `__missing__` runs and an instance attribute of the same
            // name has no effect.
            if let Some(result) = userdict_missing(obj, key) {
                return result;
            }
            exc::raise_key_error(key)
        }
        "__setitem__" => {
            let (Some(&key), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("UserDict.__setitem__() requires a key and a value");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            userdict_set(obj, key, item);
            NONE
        }
        "__delitem__" => {
            let Some(&key) = args.get(1) else {
                return type_error("UserDict.__delitem__() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let mut pairs = userdict_pairs(obj);
            match container::dict_find(&pairs, key) {
                Some(position) => {
                    pairs.remove(position);
                    userdict_store(obj, pairs);
                    NONE
                }
                None => exc::raise_key_error(key),
            }
        }
        "__iter__" => {
            let keys: Vec<i64> = userdict_pairs(obj)
                .into_iter()
                .map(|(key, _)| key)
                .collect();
            iter::iter_new(value::list_new(keys))
        }
        "__contains__" => {
            let Some(&key) = args.get(1) else {
                return value::bool_value(false);
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let pairs = userdict_pairs(obj);
            value::bool_value(container::dict_find(&pairs, key).is_some())
        }
        "__eq__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            if other == obj {
                return value::TRUE;
            }
            let right = if userdict_instance(other) {
                userdict_pairs(other)
            } else if let Some(pairs) = value::as_dict(other) {
                pairs.to_vec()
            } else {
                return value::NOT_IMPLEMENTED;
            };
            let left_pairs = userdict_pairs(obj);
            let equal = left_pairs.len() == right.len()
                && left_pairs.iter().all(|(key, item)| {
                    container::dict_find(&right, *key)
                        .is_some_and(|position| container::equals(*item, right[position].1))
                });
            value::bool_value(equal)
        }
        // PEP 584 for `UserDict`: `|` returns the receiver's class, `|=`
        // updates in place and keeps the factory/data identity, and a
        // non-mapping operand declines so Python raises instead of building
        // an empty result.
        "__or__" | "__ror__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(other_pairs) = userdict_mapping_operand(other) else {
                return value::NOT_IMPLEMENTED;
            };
            let mut pairs = if name == "__or__" {
                userdict_pairs(obj)
            } else {
                other_pairs.clone()
            };
            let incoming = if name == "__or__" {
                other_pairs
            } else {
                userdict_pairs(obj)
            };
            for (key, item) in incoming {
                match container::dict_find(&pairs, key) {
                    Some(position) => pairs[position].1 = item,
                    None => {
                        heap::root_values(&[key, item]);
                        pairs.push((key, item));
                    }
                }
            }
            let class = value::instance_class_value(obj).unwrap_or_else(userdict_class);
            let instance = value::instance_new(class);
            userdict_store(instance, pairs);
            instance
        }
        "__ior__" => {
            let Some(&other) = args.get(1) else {
                return type_error("UserDict.__ior__() missing required argument 'other'");
            };
            let Some(incoming) = userdict_mapping_operand(other) else {
                return type_error(&format!(
                    "unsupported operand type(s) for |=: '{}' and '{}'",
                    value::type_name(obj),
                    value::type_name(other)
                ));
            };
            let mark = heap::root_values(&[]);
            let mut pairs = userdict_pairs(obj);
            for (key, item) in incoming {
                heap::root_values(&[key, item]);
                match container::dict_find(&pairs, key) {
                    Some(position) => pairs[position].1 = item,
                    None => pairs.push((key, item)),
                }
            }
            userdict_store(obj, pairs);
            heap::release_roots(mark);
            obj
        }
        "__repr__" => match value::instance_attr(obj, USERDICT_DATA_ATTR) {
            Some(data) => value::str_alloc(value::repr(data)),
            None => value::str_alloc("{}".to_string()),
        },
        "get" => {
            let Some(&key) = args.get(1) else {
                return type_error("UserDict.get() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let default = args.get(2).copied().unwrap_or(NONE);
            let pairs = userdict_pairs(obj);
            match container::dict_find(&pairs, key) {
                Some(position) => pairs[position].1,
                None => default,
            }
        }
        "keys" | "values" | "items" => view_list(name, userdict_pairs(obj)),
        "update" => userdict_update(args),
        "pop" => {
            let Some(&key) = args.get(1) else {
                return type_error("UserDict.pop() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let mut pairs = userdict_pairs(obj);
            match container::dict_find(&pairs, key) {
                Some(position) => {
                    let (_, item) = pairs.remove(position);
                    userdict_store(obj, pairs);
                    item
                }
                None => match args.get(2) {
                    Some(&default) => default,
                    None => exc::raise_key_error(key),
                },
            }
        }
        "popitem" => {
            // Native arity metadata is not enforced on method dispatch, so
            // reject extra positional arguments here: `MutableMapping.popitem()`
            // takes only `self`.
            if args.len() > 1 {
                return type_error("popitem() takes no arguments");
            }
            // `MutableMapping.popitem()` pops the first key, unlike `dict`.
            let mut pairs = userdict_pairs(obj);
            if pairs.is_empty() {
                return exc::raise_with_message(KEY_ERROR, "");
            }
            let (key, item) = pairs.remove(0);
            userdict_store(obj, pairs);
            value::tuple_new(vec![key, item])
        }
        "setdefault" => {
            let Some(&key) = args.get(1) else {
                return type_error("UserDict.setdefault() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let default = args.get(2).copied().unwrap_or(NONE);
            let pairs = userdict_pairs(obj);
            match container::dict_find(&pairs, key) {
                Some(position) => pairs[position].1,
                None => {
                    userdict_set(obj, key, default);
                    default
                }
            }
        }
        "clear" => {
            userdict_store(obj, Vec::new());
            NONE
        }
        "copy" => {
            let class = value::instance_class_value(obj).unwrap_or_else(userdict_class);
            let instance = value::instance_new(class);
            userdict_store(instance, userdict_pairs(obj));
            instance
        }
        _ => attribute_error(name),
    }
}

/// Identity-stable `collections.UserDict` class.
///
/// A real instance class whose backing store is the public `data` dict, so
/// `pprint`'s `_dispatch[_collections.UserDict.__repr__]` lookup, `vars()`,
/// `isinstance` and subclassing all observe the stdlib shape.
pub(crate) fn userdict_class() -> i64 {
    const KEY: &str = "collections.UserDict.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // Root each native function as it is allocated; the `methods` vector is
    // invisible to the collector until the class owns it (see
    // [`userstring_class`]).
    let roots = heap::root_values(&[]);
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(18);
    // `__init__(self, dict=None, /, **kwargs)` needs a real signature so the
    // class call path binds its keyword entries and the positional-only dict.
    let init = value::native_function_new("collections", "UserDict.__init__", usize::MAX);
    heap::root_values(std::slice::from_ref(&init));
    value::function_set_signature(
        init,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "dict".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(NONE),
            },
            ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(init, userdict_init_entry as *const () as usize);
    methods.push(("__init__".to_string(), init, MethodKind::Normal));
    for (name, arity) in [
        ("__getitem__", 2),
        ("__setitem__", 3),
        ("__delitem__", 2),
        ("__iter__", 1),
        ("__len__", 1),
        ("__contains__", 2),
        ("__eq__", 2),
        ("__repr__", 1),
        ("__or__", 2),
        ("__ror__", 2),
        ("__ior__", 2),
        ("get", 3),
        ("keys", 1),
        ("values", 1),
        ("items", 1),
        ("update", 3),
        ("pop", 3),
        ("popitem", 2),
        ("setdefault", 3),
        ("copy", 1),
        ("clear", 1),
    ] {
        let qualified = match name {
            "__getitem__" => "UserDict.__getitem__",
            "__setitem__" => "UserDict.__setitem__",
            "__delitem__" => "UserDict.__delitem__",
            "__iter__" => "UserDict.__iter__",
            "__len__" => "UserDict.__len__",
            "__contains__" => "UserDict.__contains__",
            "__eq__" => "UserDict.__eq__",
            "__repr__" => "UserDict.__repr__",
            "__or__" => "UserDict.__or__",
            "__ror__" => "UserDict.__ror__",
            "__ior__" => "UserDict.__ior__",
            "get" => "UserDict.get",
            "keys" => "UserDict.keys",
            "values" => "UserDict.values",
            "items" => "UserDict.items",
            "update" => "UserDict.update",
            "pop" => "UserDict.pop",
            "popitem" => "UserDict.popitem",
            "setdefault" => "UserDict.setdefault",
            "copy" => "UserDict.copy",
            "clear" => "UserDict.clear",
            _ => unreachable!(),
        };
        let function = value::native_function_new("collections", qualified, arity);
        heap::root_values(std::slice::from_ref(&function));
        match name {
            "__repr__" => repr_attr_signature(
                function,
                userdict_repr_entry as *const () as usize,
            ),
            // `update(other=(), /, **kwargs)` binds its trailing keyword data
            // entries through the signature; the entry receives the `**kwargs`
            // dict the binder materialises.
            "update" => {
                value::function_set_signature(
                    function,
                    vec![
                        ParamMeta {
                            name: "self".to_string(),
                            kind: ParamKind::Positional,
                            default: None,
                        },
                        ParamMeta {
                            name: "other".to_string(),
                            kind: ParamKind::PosOnly,
                            default: Some(NONE),
                        },
                        ParamMeta {
                            name: "kwargs".to_string(),
                            kind: ParamKind::KwArg,
                            default: Some(NONE),
                        },
                    ],
                );
                value::function_set_full_entry(
                    function,
                    userdict_update_entry as *const () as usize,
                );
            }
            _ => {}
        }
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    let fromkeys = value::native_function_new("collections", "UserDict.fromkeys", 3);
    heap::root_values(std::slice::from_ref(&fromkeys));
    value::function_set_signature(
        fromkeys,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            ParamMeta {
                name: "value".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(fromkeys, userdict_fromkeys_entry as *const () as usize);
    methods.push(("fromkeys".to_string(), fromkeys, MethodKind::Classmethod));
    let repr_attrs = take_repr(&mut methods);
    let base = crate::modules::collections_abc::constant("MutableMapping");
    let base_roots = heap::root_values(&[base]);
    let class = value::class_new_full("UserDict".to_string(), base, methods, repr_attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(base_roots);
    heap::release_roots(roots);
    class
}

// -------------------------------------------------------------------------
// collections.UserList
// -------------------------------------------------------------------------

/// Attribute holding a `UserList`'s backing list (`pprint` reads `object.data`).
const USERLIST_DATA_ATTR: &str = "data";

fn userlist_instance(obj: i64) -> bool {
    value::instance_class_value(obj)
        .is_some_and(|class| value::is_subclass_of(class, userlist_class()))
}

fn userlist_data(obj: i64) -> Option<i64> {
    userlist_instance(obj).then(|| value::instance_attr(obj, USERLIST_DATA_ATTR))?
}

fn userlist_items(obj: i64) -> Vec<i64> {
    userlist_data(obj)
        .and_then(value::as_list)
        .map(|items| items.to_vec())
        .unwrap_or_default()
}

fn userlist_from_items(items: Vec<i64>) -> i64 {
    let instance = value::instance_new(userlist_class());
    let list = value::list_new(items);
    value::instance_setattr(instance, USERLIST_DATA_ATTR.to_string(), list);
    instance
}

/// Like [`userlist_from_items`] but keeps the receiver's class, which is what
/// CPython's `UserList` does for slices, `copy()` and the arithmetic results.
fn userlist_from_items_of(obj: i64, items: Vec<i64>) -> i64 {
    let class = value::instance_class_value(obj).unwrap_or_else(userlist_class);
    let instance = value::instance_new(class);
    let list = value::list_new(items);
    let roots = heap::root_values(&[instance, list]);
    value::instance_setattr(instance, USERLIST_DATA_ATTR.to_string(), list);
    heap::release_roots(roots);
    instance
}

/// Whether `v` is a builtin `slice` object.
fn is_slice_value(v: i64) -> bool {
    value::instance_class_value(v) == Some(crate::builtins::slice_class())
}

/// `(start, stop, step)` of a `slice` object, or `None` for another index type.
fn slice_value_bounds(v: i64) -> Option<(i64, i64, i64)> {
    if !is_slice_value(v) {
        return None;
    }
    Some((
        value::instance_attr(v, "start").unwrap_or(NONE),
        value::instance_attr(v, "stop").unwrap_or(NONE),
        value::instance_attr(v, "step").unwrap_or(NONE),
    ))
}

/// Normalises a list index, returning `None` when it is out of range.
fn user_sequence_index(length: usize, raw: i64) -> Option<usize> {
    let len = i64::try_from(length).ok()?;
    let adjusted = if raw < 0 { raw.checked_add(len)? } else { raw };
    usize::try_from(adjusted)
        .ok()
        .filter(|&index| index < length)
}

/// Elements of a `UserList`/list/iterable source.
fn userlist_collect(source: i64) -> Result<Vec<i64>, i64> {
    if userlist_instance(source) {
        return Ok(userlist_items(source));
    }
    if let Some(items) = value::as_list(source) {
        return Ok(items.to_vec());
    }
    let iterator = iter::iter_of(source);
    if exc::pending() {
        return Err(NONE);
    }
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            return Ok(items);
        }
        heap::root_values(&[item]);
        items.push(item);
    }
}

fn userlist_receiver(method: &str, args: &[i64]) -> Result<i64, i64> {
    let Some(&obj) = args.first() else {
        return Err(type_error(&format!(
            "UserList.{method}() missing required argument 'self'"
        )));
    };
    if !userlist_instance(obj) {
        return Err(type_error(&format!(
            "descriptor '{method}' for 'UserList' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        )));
    }
    Ok(obj)
}

/// CPython's `UserList.__cast`: a `UserList` operand is replaced by its
/// backing list, any other operand compares as itself, so a plain list on
/// either side takes part in the comparison too. `None` means the operand is
/// a `UserList` whose `__init__` never ran.
fn userlist_compare_operand(other: i64) -> Option<i64> {
    if userlist_instance(other) {
        userlist_data(other)
    } else {
        Some(other)
    }
}

/// `UserList.__lt__`/`__le__`/`__gt__`/`__ge__`.
///
/// CPython's `UserList` compares lexicographically through its backing list
/// (`self.data < self.__cast(other)`), which is also what makes two wrappers
/// whose data contain each other raise `RecursionError` (the runtime's
/// sequence-ordering guard) instead of descending forever.
fn userlist_order(args: &[i64], op: u32) -> i64 {
    let name = match op {
        ops::OP_LT => "__lt__",
        ops::OP_LE => "__le__",
        ops::OP_GT => "__gt__",
        _ => "__ge__",
    };
    let obj = match userlist_receiver(name, args) {
        Ok(obj) => obj,
        Err(error) => return error,
    };
    let Some(data) = userlist_data(obj) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(&other) = args.get(1) else {
        return value::NOT_IMPLEMENTED;
    };
    match userlist_compare_operand(other) {
        Some(other) => ops::binop(op, data, other),
        None => value::NOT_IMPLEMENTED,
    }
}

/// `UserList.__repr__`: the backing list's rendering.
extern "C" fn userlist_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one slot (`self`).
    userlist_method("__repr__", unsafe { std::slice::from_raw_parts(argv, 1) })
}

/// `UserList.__init__(self, initlist=None)`.
extern "C" fn userlist_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes the signature's two slots.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    userlist_init(args)
}

fn userlist_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("UserList.__init__() missing required argument 'self'");
    };
    if !userlist_instance(instance) {
        return type_error("UserList.__init__() called on a non-UserList instance");
    }
    let items = match args.get(1).copied() {
        None | Some(NONE) => Vec::new(),
        Some(source) => match userlist_collect(source) {
            Ok(items) => items,
            Err(error) => return error,
        },
    };
    let list = value::list_new(items);
    value::instance_setattr(instance, USERLIST_DATA_ATTR.to_string(), list);
    NONE
}

/// In-place mutation of the backing list (so aliases of `.data` observe it).
fn userlist_mutate(obj: i64, mutate: impl FnOnce(&mut Vec<i64>)) -> bool {
    let Some(data) = userlist_data(obj) else {
        return false;
    };
    let Some(mut items) = value::list_items_mut(data) else {
        return false;
    };
    mutate(&mut items);
    true
}

fn userlist_method(name: &str, args: &[i64]) -> i64 {
    if name == "__init__" {
        return userlist_init(args);
    }
    let obj = match userlist_receiver(name, args) {
        Ok(obj) => obj,
        Err(error) => return error,
    };
    let Some(data) = userlist_data(obj) else {
        return type_error("UserList instance has no 'data' list");
    };
    match name {
        "__len__" => value::encode_int(userlist_items(obj).len() as i64).unwrap_or(NONE),
        "__repr__" => value::str_alloc(value::repr(data)),
        "__iter__" => iter::iter_new(data),
        "__contains__" => {
            let Some(&item) = args.get(1) else {
                return value::FALSE;
            };
            value::bool_value(
                userlist_items(obj)
                    .iter()
                    .any(|existing| container::equals(*existing, item)),
            )
        }
        "__getitem__" => {
            let Some(&index) = args.get(1) else {
                return type_error("UserList.__getitem__() missing required argument 'index'");
            };
            if let Some((start, stop, step)) = slice_value_bounds(index) {
                let result = container::slice(data, start, stop, step);
                if exc::pending() {
                    return NONE;
                }
                return match value::as_list(result) {
                    Some(items) => userlist_from_items_of(obj, items.to_vec()),
                    None => result,
                };
            }
            let item = container::subscript(data, index);
            if exc::pending() {
                return NONE;
            }
            // A slice yields a plain list; CPython wraps it in the same class.
            match value::as_list(item) {
                Some(items) => userlist_from_items_of(obj, items.to_vec()),
                None => item,
            }
        }
        "__setitem__" => {
            let (Some(&index), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("UserList.__setitem__() requires an index and a value");
            };
            if let Some((start, stop, step)) = slice_value_bounds(index) {
                return container::slice_set(data, start, stop, step, item);
            }
            container::subscript_set(data, index, item)
        }
        "__delitem__" => {
            let Some(&index) = args.get(1) else {
                return type_error("UserList.__delitem__() missing required argument 'index'");
            };
            if let Some((start, stop, step)) = slice_value_bounds(index) {
                return container::delete_slice(data, start, stop, step);
            }
            container::delete_subscript(data, index)
        }
        "__eq__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            // CPython's `UserList.__eq__` is `self.data == self.__cast(other)`,
            // so the comparison (and any reflected `__eq__` of a non-list
            // operand) runs against the backing list.
            match userlist_compare_operand(other) {
                Some(other) => ops::binop(ops::OP_EQ, data, other),
                None => value::NOT_IMPLEMENTED,
            }
        }
        "__lt__" | "__le__" | "__gt__" | "__ge__" => {
            let op = match name {
                "__lt__" => ops::OP_LT,
                "__le__" => ops::OP_LE,
                "__gt__" => ops::OP_GT,
                _ => ops::OP_GE,
            };
            userlist_order(args, op)
        }
        "__ne__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let right = if userlist_instance(other) {
                match userlist_data(other) {
                    Some(other_data) => other_data,
                    None => return value::NOT_IMPLEMENTED,
                }
            } else if value::as_list(other).is_some() {
                other
            } else {
                return value::NOT_IMPLEMENTED;
            };
            value::bool_value(!container::equals(data, right))
        }
        "__add__" | "__radd__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let incoming = match userlist_collect(other) {
                Ok(items) => items,
                Err(error) => return error,
            };
            let mut items = userlist_items(obj);
            if name == "__add__" {
                items.extend(incoming);
            } else {
                let mut combined = incoming;
                combined.extend(items);
                items = combined;
            }
            userlist_from_items_of(obj, items)
        }
        "__iadd__" | "extend" => {
            let Some(&other) = args.get(1) else {
                return type_error(&format!(
                    "UserList.{name}() missing required argument 'other'"
                ));
            };
            let incoming = match userlist_collect(other) {
                Ok(items) => items,
                Err(error) => return error,
            };
            let ok = userlist_mutate(obj, |items| {
                for item in incoming {
                    items.push(item);
                }
            });
            if !ok {
                return type_error("UserList instance has no 'data' list");
            }
            if name == "__iadd__" {
                obj
            } else {
                NONE
            }
        }
        "__mul__" | "__rmul__" | "__imul__" => {
            let Some(&factor) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(count) = value::as_integer(factor) else {
                return type_error(&format!(
                    "can't multiply sequence by non-int of type '{}'",
                    value::type_name(factor)
                ));
            };
            let count = usize::try_from(count).unwrap_or(0);
            let items = userlist_items(obj);
            let mut repeated = Vec::with_capacity(items.len().saturating_mul(count));
            for _ in 0..count {
                repeated.extend_from_slice(&items);
            }
            if name == "__imul__" {
                if !userlist_mutate(obj, |items| *items = repeated) {
                    return type_error("UserList instance has no 'data' list");
                }
                return obj;
            }
            userlist_from_items_of(obj, repeated)
        }
        // `copy.copy()` takes the `__copy__` path: CPython's `UserList`
        // updates the new instance's `__dict__` from the source and then
        // replaces `data` with a shallow copy, so extra instance attributes
        // survive. The plain `copy()` method only rebuilds `data`.
        "__copy__" => {
            let copy = userlist_from_items_of(obj, userlist_items(obj));
            if let Some(pairs) = value::instance_visible_pairs(obj) {
                let roots = heap::root_values(&[copy]);
                for (name, item) in pairs {
                    if name != USERLIST_DATA_ATTR {
                        value::instance_setattr(copy, name, item);
                    }
                }
                heap::release_roots(roots);
            }
            copy
        }
        "copy" => userlist_from_items_of(obj, userlist_items(obj)),
        "append" => {
            let Some(&item) = args.get(1) else {
                return type_error("UserList.append() missing required argument 'item'");
            };
            if !userlist_mutate(obj, |items| items.push(item)) {
                return type_error("UserList instance has no 'data' list");
            }
            heap::write_barrier_edge(data, item);
            NONE
        }
        "insert" => {
            let (Some(&index_arg), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("UserList.insert() requires an index and an item");
            };
            let Some(index) = value::as_integer(index_arg) else {
                return type_error(&format!(
                    "list.insert() index must be an integer, not {}",
                    value::type_name(index_arg)
                ));
            };
            let length = userlist_items(obj).len();
            let position = if index < 0 {
                i64::try_from(length)
                    .ok()
                    .map(|len| (len + index).max(0))
                    .unwrap_or(0)
            } else {
                index.min(i64::try_from(length).unwrap_or(i64::MAX))
            };
            let position = usize::try_from(position).unwrap_or(length);
            if !userlist_mutate(obj, |items| items.insert(position, item)) {
                return type_error("UserList instance has no 'data' list");
            }
            heap::write_barrier_edge(data, item);
            NONE
        }
        "pop" => {
            let items = userlist_items(obj);
            let raw = match args.get(1).copied() {
                None | Some(NONE) => -1,
                Some(argument) => match value::as_integer(argument) {
                    Some(index) => index,
                    None => {
                        return type_error(&format!(
                            "list.pop() index must be an integer, not {}",
                            value::type_name(argument)
                        ))
                    }
                },
            };
            let Some(position) = user_sequence_index(items.len(), raw) else {
                return exc::raise_with_message(INDEX_ERROR, "pop index out of range");
            };
            let mut popped = NONE;
            userlist_mutate(obj, |items| popped = items.remove(position));
            popped
        }
        "remove" => {
            let Some(&item) = args.get(1) else {
                return type_error("UserList.remove() missing required argument 'item'");
            };
            let items = userlist_items(obj);
            let Some(position) = items
                .iter()
                .position(|existing| container::equals(*existing, item))
            else {
                return exc::raise_with_message(VALUE_ERROR, "list.remove(x): x not in list");
            };
            userlist_mutate(obj, |items| {
                items.remove(position);
            });
            NONE
        }
        "clear" => {
            if !userlist_mutate(obj, |items| items.clear()) {
                return type_error("UserList instance has no 'data' list");
            }
            NONE
        }
        "count" => {
            let Some(&item) = args.get(1) else {
                return value::encode_int(0).unwrap_or(NONE);
            };
            let count = userlist_items(obj)
                .iter()
                .filter(|existing| container::equals(**existing, item))
                .count();
            value::encode_int(count as i64).unwrap_or(NONE)
        }
        "index" => {
            let Some(&item) = args.get(1) else {
                return type_error("UserList.index() missing required argument 'item'");
            };
            let items = userlist_items(obj);
            let length = items.len();
            let start = match args.get(2).copied() {
                None | Some(NONE) => 0,
                Some(argument) => match value::as_integer(argument) {
                    Some(raw) => i64::try_from(length)
                        .ok()
                        .map(|len| {
                            usize::try_from(if raw < 0 { (raw + len).max(0) } else { raw })
                                .unwrap_or(length)
                                .min(length)
                        })
                        .unwrap_or(0),
                    None => return type_error("index start must be an integer"),
                },
            };
            let end = match args.get(3).copied() {
                None | Some(NONE) => length,
                Some(argument) => match value::as_integer(argument) {
                    Some(raw) => i64::try_from(length)
                        .ok()
                        .map(|len| {
                            usize::try_from(if raw < 0 { (raw + len).max(0) } else { raw })
                                .unwrap_or(length)
                                .min(length)
                        })
                        .unwrap_or(length),
                    None => return type_error("index end must be an integer"),
                },
            };
            let found =
                (start..end.min(length)).find(|&position| container::equals(items[position], item));
            match found {
                Some(position) => value::encode_int(position as i64).unwrap_or(NONE),
                None => exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("{} is not in list", value::repr(item)),
                ),
            }
        }
        "reverse" => {
            userlist_mutate(obj, |items| items.reverse());
            NONE
        }
        "sort" => {
            // Delegate to the runtime's real list sort on the backing list
            // (receiver-aware dispatch, not a detached method value).
            let extra = &args[1..];
            methods::call(data, b"sort".as_ptr(), 4, extra.len(), extra.as_ptr())
        }
        _ => attribute_error(name),
    }
}

/// Identity-stable `collections.UserList` class.
pub(crate) fn userlist_class() -> i64 {
    const KEY: &str = "collections.UserList.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // Root each native function as it is allocated; the `methods` vector is
    // invisible to the collector until the class owns it (see
    // [`userstring_class`]).
    let roots = heap::root_values(&[]);
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(30);
    // `__init__` carries a real signature: the class-call path uses the
    // method binder (native functions without a signature would be routed
    // through the central spec table, which does not declare internal
    // `UserList.__init__` names).
    let init = value::native_function_new("collections", "UserList.__init__", usize::MAX);
    heap::root_values(std::slice::from_ref(&init));
    value::function_set_signature(
        init,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "initlist".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(init, userlist_init_entry as *const () as usize);
    methods.push(("__init__".to_string(), init, MethodKind::Normal));
    for (name, arity) in [
        ("__repr__", 1),
        ("__len__", 1),
        // `UserList` has no `__iter__` of its own: CPython's `Sequence` mixin
        // walks `__getitem__`, which is why an overridden `__getitem__` is
        // honoured by `iter()` and an exhausted iterator stays exhausted while
        // a partly-consumed one observes appended items.
        ("__contains__", 2),
        ("__getitem__", 2),
        ("__setitem__", 3),
        ("__delitem__", 2),
        ("__eq__", 2),
        ("__ne__", 2),
        ("__lt__", 2),
        ("__le__", 2),
        ("__gt__", 2),
        ("__ge__", 2),
        ("__add__", 2),
        ("__radd__", 2),
        ("__iadd__", 2),
        ("__mul__", 2),
        ("__rmul__", 2),
        ("__imul__", 2),
        ("__copy__", 1),
        ("append", 2),
        ("insert", 3),
        ("pop", 2),
        ("remove", 2),
        ("clear", 1),
        ("copy", 1),
        ("count", 2),
        ("index", 4),
        ("reverse", 1),
        ("sort", 3),
        ("extend", 2),
    ] {
        let function =
            value::native_function_new("collections", userlist_native_name(name), arity);
        heap::root_values(std::slice::from_ref(&function));
        if name == "__repr__" {
            repr_attr_signature(function, userlist_repr_entry as *const () as usize);
        }
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    let repr_attrs = take_repr(&mut methods);
    let base = crate::modules::collections_abc::constant("MutableSequence");
    let base_roots = heap::root_values(&[base]);
    let class = value::class_new_full("UserList".to_string(), base, methods, repr_attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(base_roots);
    heap::release_roots(roots);
    class
}

fn userlist_native_name(name: &str) -> &'static str {
    match name {
        "__init__" => "UserList.__init__",
        "__repr__" => "UserList.__repr__",
        "__len__" => "UserList.__len__",
        "__iter__" => "UserList.__iter__",
        "__contains__" => "UserList.__contains__",
        "__getitem__" => "UserList.__getitem__",
        "__setitem__" => "UserList.__setitem__",
        "__delitem__" => "UserList.__delitem__",
        "__eq__" => "UserList.__eq__",
        "__ne__" => "UserList.__ne__",
        "__lt__" => "UserList.__lt__",
        "__le__" => "UserList.__le__",
        "__gt__" => "UserList.__gt__",
        "__ge__" => "UserList.__ge__",
        "__add__" => "UserList.__add__",
        "__radd__" => "UserList.__radd__",
        "__iadd__" => "UserList.__iadd__",
        "__mul__" => "UserList.__mul__",
        "__rmul__" => "UserList.__rmul__",
        "__imul__" => "UserList.__imul__",
        "__copy__" => "UserList.__copy__",
        "append" => "UserList.append",
        "insert" => "UserList.insert",
        "pop" => "UserList.pop",
        "remove" => "UserList.remove",
        "clear" => "UserList.clear",
        "copy" => "UserList.copy",
        "count" => "UserList.count",
        "index" => "UserList.index",
        "reverse" => "UserList.reverse",
        "sort" => "UserList.sort",
        "extend" => "UserList.extend",
        _ => unreachable!(),
    }
}

// -------------------------------------------------------------------------
// collections.UserString
// -------------------------------------------------------------------------

/// Attribute holding a `UserString`'s backing `str`.
const USERSTRING_DATA_ATTR: &str = "data";

fn userstring_instance(obj: i64) -> bool {
    value::instance_class_value(obj)
        .is_some_and(|class| value::is_subclass_of(class, userstring_class()))
}

fn userstring_text(obj: i64) -> Option<String> {
    if !userstring_instance(obj) {
        return None;
    }
    value::instance_attr(obj, USERSTRING_DATA_ATTR)
        .and_then(value::as_str)
        .map(str::to_string)
}

fn userstring_from_text(text: String) -> i64 {
    let instance = value::instance_new(userstring_class());
    userstring_store(instance, text);
    instance
}

fn userstring_store(instance: i64, text: String) {
    let data = value::str_alloc(text);
    value::instance_setattr(instance, USERSTRING_DATA_ATTR.to_string(), data);
}

/// `UserString.__init__(self, seq)`.
extern "C" fn userstring_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes the signature's two slots.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    userstring_init(args)
}

fn userstring_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("UserString.__init__() missing required argument 'self'");
    };
    if !userstring_instance(instance) {
        return type_error("UserString.__init__() called on a non-UserString instance");
    }
    let Some(&seq) = args.get(1) else {
        return type_error("UserString.__init__() missing required argument 'seq'");
    };
    let text = if let Some(text) = value::as_str(seq) {
        text.to_string()
    } else if userstring_instance(seq) {
        userstring_text(seq).unwrap_or_default()
    } else {
        value::to_string(seq)
    };
    userstring_store(instance, text);
    NONE
}

/// `UserString.__hash__(self)`: CPython hashes the backing `str`.
extern "C" fn userstring_hash_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes the signature's single slot.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    userstring_hash(args)
}

fn userstring_hash(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("UserString.__hash__() missing required argument 'self'");
    };
    if !userstring_instance(instance) {
        return type_error(&format!(
            "descriptor '__hash__' for 'UserString' objects doesn't apply to a '{}' object",
            value::type_name(instance)
        ));
    }
    match value::instance_attr(instance, USERSTRING_DATA_ATTR) {
        Some(data) => crate::core::builtins::hash(data),
        None => type_error("UserString instance has no data"),
    }
}

/// String methods `UserString` re-exports on its backing `str`. Methods that
/// answer a `str` are wrapped in the same class, exactly like CPython.
const USERSTRING_DELEGATED: &[&str] = &[
    "capitalize",
    "casefold",
    "center",
    "count",
    "encode",
    "endswith",
    "expandtabs",
    "find",
    "index",
    "isalnum",
    "isalpha",
    "isascii",
    "isdecimal",
    "isdigit",
    "isidentifier",
    "islower",
    "isnumeric",
    "isprintable",
    "isspace",
    "istitle",
    "isupper",
    "join",
    "ljust",
    "lower",
    "lstrip",
    "partition",
    "removeprefix",
    "removesuffix",
    "replace",
    "rfind",
    "rindex",
    "rjust",
    "rpartition",
    "rsplit",
    "rstrip",
    "split",
    "splitlines",
    "startswith",
    "strip",
    "swapcase",
    "title",
    "translate",
    "upper",
    "zfill",
];

fn userstring_method(name: &str, args: &[i64]) -> i64 {
    if name == "__init__" {
        return userstring_init(args);
    }
    if let Some(text) = args.first().and_then(|&obj| userstring_text(obj)) {
        // `text` is a snapshot: the receiver is a real `UserString`.
        let _ = text;
    } else {
        let Some(&obj) = args.first() else {
            return type_error("UserString method missing required argument 'self'");
        };
        return type_error(&format!(
            "descriptor '{name}' for 'UserString' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        ));
    }
    let obj = args[0];
    let text = userstring_text(obj).unwrap_or_default();
    match name {
        "__str__" => value::str_alloc(text),
        "__hash__" => userstring_hash(args),
        "__repr__" => {
            let data = value::instance_attr(obj, USERSTRING_DATA_ATTR).unwrap_or(NONE);
            value::str_alloc(value::repr(data))
        }
        "__len__" => value::encode_int(text.chars().count() as i64).unwrap_or(NONE),
        "__iter__" => {
            let chars: Vec<i64> = text
                .chars()
                .map(|ch| value::str_alloc(ch.to_string()))
                .collect();
            iter::iter_new(value::list_new(chars))
        }
        "__contains__" => {
            let Some(&other) = args.get(1) else {
                return value::FALSE;
            };
            let needle = if let Some(other_text) = value::as_str(other) {
                other_text.to_string()
            } else if let Some(other_text) = args.get(1).and_then(|&value| userstring_text(value)) {
                other_text
            } else {
                return type_error("'in <string>' requires string as left operand");
            };
            value::bool_value(text.contains(&needle))
        }
        "__getitem__" => {
            let Some(&index) = args.get(1) else {
                return type_error("UserString.__getitem__() missing required argument 'index'");
            };
            let data = value::instance_attr(obj, USERSTRING_DATA_ATTR).unwrap_or(NONE);
            let part = container::subscript(data, index);
            if exc::pending() {
                return NONE;
            }
            match value::as_str(part) {
                Some(part) => userstring_from_text(part.to_string()),
                None => part,
            }
        }
        "__eq__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let other_text = if let Some(other_text) = value::as_str(other) {
                other_text.to_string()
            } else if let Some(other_text) = userstring_text(other) {
                other_text
            } else {
                return value::NOT_IMPLEMENTED;
            };
            value::bool_value(text == other_text)
        }
        "__add__" | "__radd__" => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let other_text = if let Some(other_text) = value::as_str(other) {
                other_text.to_string()
            } else if let Some(other_text) = userstring_text(other) {
                other_text
            } else {
                value::to_string(other)
            };
            let combined = if name == "__add__" {
                format!("{text}{other_text}")
            } else {
                format!("{other_text}{text}")
            };
            userstring_from_text(combined)
        }
        "__mul__" | "__rmul__" => {
            let Some(&factor) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(count) = value::as_integer(factor) else {
                return type_error(&format!(
                    "can't multiply sequence by non-int of type '{}'",
                    value::type_name(factor)
                ));
            };
            let count = usize::try_from(count).unwrap_or(0);
            userstring_from_text(text.repeat(count))
        }
        _ if USERSTRING_DELEGATED.contains(&name) => {
            let data = value::instance_attr(obj, USERSTRING_DATA_ATTR).unwrap_or(NONE);
            // `methods::call` is the interpreter's receiver-aware dispatch
            // (`obj.method(...)`), so the backing `str` is the receiver here;
            // `getattr` + `builtins::call` would resolve a different value.
            let extra = &args[1..];
            let result =
                methods::call(data, name.as_ptr(), name.len(), extra.len(), extra.as_ptr());
            if exc::pending() {
                return NONE;
            }
            // CPython's `UserString.join` and `encode` answer plain `str`/
            // `bytes`; every other str-returning method is re-wrapped.
            if matches!(name, "join" | "encode") {
                return result;
            }
            match value::as_str(result) {
                Some(result) => userstring_from_text(result.to_string()),
                None => result,
            }
        }
        _ => attribute_error(name),
    }
}

/// Identity-stable `collections.UserString` class.
pub(crate) fn userstring_class() -> i64 {
    const KEY: &str = "collections.UserString.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // Each native function is rooted as soon as it is allocated: the `methods`
    // vector lives on the Rust heap, which the collector does not scan, so a
    // GC cycle during this long loop would free — and later reuse — the
    // functions accumulated so far. Releasing `roots` drops them again once
    // the class owns them.
    let roots = heap::root_values(&[]);
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(32);
    // Same reason as `UserList.__init__`: a declared signature keeps class
    // construction on the method-binder path.
    let init = value::native_function_new("collections", "UserString.__init__", usize::MAX);
    heap::root_values(std::slice::from_ref(&init));
    value::function_set_signature(
        init,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "seq".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, userstring_init_entry as *const () as usize);
    methods.push(("__init__".to_string(), init, MethodKind::Normal));
    // `__hash__` is defined explicitly: without it, defining `__eq__` would
    // install the implicit `__hash__ = None` and make every `UserString`
    // unhashable. The signature/trampoline pair sends `hash(x)` through the
    // method binder instead of the module dispatcher.
    let hash = value::native_function_new("collections", "UserString.__hash__", 1);
    heap::root_values(std::slice::from_ref(&hash));
    value::function_set_signature(
        hash,
        vec![ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        }],
    );
    value::function_set_full_entry(hash, userstring_hash_entry as *const () as usize);
    methods.push(("__hash__".to_string(), hash, MethodKind::Normal));
    for (name, arity) in [
        ("__str__", 1),
        ("__repr__", 1),
        ("__len__", 1),
        ("__iter__", 1),
        ("__contains__", 2),
        ("__getitem__", 2),
        ("__eq__", 2),
        ("__add__", 2),
        ("__radd__", 2),
        ("__mul__", 2),
        ("__rmul__", 2),
    ] {
        let function =
            value::native_function_new("collections", userstring_native_name(name), arity);
        heap::root_values(std::slice::from_ref(&function));
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    for name in USERSTRING_DELEGATED {
        let function =
            value::native_function_new("collections", userstring_delegated_name(name), 4);
        heap::root_values(std::slice::from_ref(&function));
        methods.push(((*name).to_string(), function, MethodKind::Normal));
    }
    let class = value::class_new_full("UserString".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

fn userstring_native_name(name: &str) -> &'static str {
    match name {
        "__init__" => "UserString.__init__",
        "__str__" => "UserString.__str__",
        "__repr__" => "UserString.__repr__",
        "__len__" => "UserString.__len__",
        "__iter__" => "UserString.__iter__",
        "__contains__" => "UserString.__contains__",
        "__getitem__" => "UserString.__getitem__",
        "__eq__" => "UserString.__eq__",
        "__add__" => "UserString.__add__",
        "__radd__" => "UserString.__radd__",
        "__mul__" => "UserString.__mul__",
        "__rmul__" => "UserString.__rmul__",
        _ => unreachable!(),
    }
}

/// Native dispatch names of the delegated string methods.
fn userstring_delegated_name(name: &str) -> &'static str {
    match name {
        "capitalize" => "UserString.capitalize",
        "casefold" => "UserString.casefold",
        "center" => "UserString.center",
        "count" => "UserString.count",
        "encode" => "UserString.encode",
        "endswith" => "UserString.endswith",
        "expandtabs" => "UserString.expandtabs",
        "find" => "UserString.find",
        "index" => "UserString.index",
        "isalnum" => "UserString.isalnum",
        "isalpha" => "UserString.isalpha",
        "isascii" => "UserString.isascii",
        "isdecimal" => "UserString.isdecimal",
        "isdigit" => "UserString.isdigit",
        "isidentifier" => "UserString.isidentifier",
        "islower" => "UserString.islower",
        "isnumeric" => "UserString.isnumeric",
        "isprintable" => "UserString.isprintable",
        "isspace" => "UserString.isspace",
        "istitle" => "UserString.istitle",
        "isupper" => "UserString.isupper",
        "join" => "UserString.join",
        "ljust" => "UserString.ljust",
        "lower" => "UserString.lower",
        "lstrip" => "UserString.lstrip",
        "partition" => "UserString.partition",
        "removeprefix" => "UserString.removeprefix",
        "removesuffix" => "UserString.removesuffix",
        "replace" => "UserString.replace",
        "rfind" => "UserString.rfind",
        "rindex" => "UserString.rindex",
        "rjust" => "UserString.rjust",
        "rpartition" => "UserString.rpartition",
        "rsplit" => "UserString.rsplit",
        "rstrip" => "UserString.rstrip",
        "split" => "UserString.split",
        "splitlines" => "UserString.splitlines",
        "startswith" => "UserString.startswith",
        "strip" => "UserString.strip",
        "swapcase" => "UserString.swapcase",
        "title" => "UserString.title",
        "translate" => "UserString.translate",
        "upper" => "UserString.upper",
        "zfill" => "UserString.zfill",
        _ => unreachable!(),
    }
}

/// Materialises a `collections` class constant by name. This is the generic
/// hook `mod.rs`'s constant dispatch can call for every `collections` name.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "UserDict" => userdict_class(),
        "UserList" => userlist_class(),
        "UserString" => userstring_class(),
        "OrderedDict" => ordereddict_class(),
        "Counter" => counter_class(),
        "deque" => deque_class(),
        "ChainMap" => chainmap_class(),
        "defaultdict" => defaultdict_function(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'collections' has no attribute '{name}'"),
        ),
    }
}

pub(crate) fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    match name {
        // `dd.__missing__(key)`: the factory result without inserting the key.
        // A `None` factory raises `KeyError(key)` exactly like subscripting.
        "__missing__" => {
            if let Some(err) = check_arity(name, args.len(), 1, 1) {
                return err;
            }
            let key = args[0];
            let Some(factory) = value::as_defaultdict(obj).map(|(_, factory)| factory) else {
                return attribute_error(name);
            };
            if factory == NONE {
                return exc::raise_key_error(key);
            }
            factory_value(factory)
        }
        "__copy__" => defaultdict_copy_value(obj),
        "__reduce__" => defaultdict_reduce_value(obj),
        "__reduce_ex__" => defaultdict_reduce_ex_value(obj),
        "__ior__" => {
            let Some(&source) = args.first() else {
                return type_error("defaultdict.__ior__() missing argument");
            };
            match defaultdict_collect(source) {
                Ok(pairs) => {
                    if let Some(mut state) = value::defaultdict_state_mut(obj) {
                        for (key, item) in pairs {
                            container::dict_insert_barrier(obj, &mut state.pairs, key, item);
                            if exc::pending() {
                                break;
                            }
                        }
                    }
                    obj
                }
                Err(error) => error,
            }
        }
        "get" => {
            if let Some(err) = check_arity(name, args.len(), 1, 2) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let pending_before = exc::pending();
            let Some((data, _)) = value::defaultdict_data(obj) else {
                return attribute_error(name);
            };
            let found = data.get(args[0]);
            if !pending_before && exc::pending() {
                return NONE;
            }
            match found {
                Some(item) => item,
                None => args.get(1).copied().unwrap_or(NONE),
            }
        }
        "keys" | "values" | "items" => {
            if let Some(err) = check_arity(name, args.len(), 0, 0) {
                return err;
            }
            let pairs: Vec<(i64, i64)> = value::defaultdict_data(obj)
                .map(|(data, _)| data.live_entries().collect())
                .unwrap_or_default();
            view_list(name, pairs)
        }
        "pop" => {
            if let Some(err) = check_arity(name, args.len(), 1, 2) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let key = args[0];
            let pending_before = exc::pending();
            let hash = container::key_hash(key);
            if !pending_before && exc::pending() {
                return NONE;
            }
            let mut state = match value::defaultdict_state_mut(obj) {
                Some(state) => state,
                None => return attribute_error(name),
            };
            match state.pairs.remove_hashed(hash, key) {
                Some((_, item)) => {
                    if state.pairs.has_tombstones() {
                        state.pairs.compact();
                    }
                    item
                }
                None => {
                    if !pending_before && exc::pending() {
                        return NONE;
                    }
                    drop(state);
                    if args.len() == 2 {
                        args[1]
                    } else {
                        exc::raise_key_error(key)
                    }
                }
            }
        }
        "update" => {
            if let Some(err) = check_arity(name, args.len(), 1, 1) {
                return err;
            }
            let pairs = match defaultdict_collect(args[0]) {
                Ok(pairs) => pairs,
                Err(error) => return error,
            };
            if let Some(mut state) = value::defaultdict_state_mut(obj) {
                for (key, item) in pairs {
                    container::dict_insert_barrier(obj, &mut state.pairs, key, item);
                    if exc::pending() {
                        break;
                    }
                }
            }
            NONE
        }
        "clear" => {
            if let Some(err) = check_arity(name, args.len(), 0, 0) {
                return err;
            }
            if let Some(mut state) = value::defaultdict_state_mut(obj) {
                state.pairs.clear();
            }
            NONE
        }
        "copy" => {
            if let Some(err) = check_arity(name, args.len(), 0, 0) {
                return err;
            }
            let (factory, pairs) = match value::defaultdict_data(obj) {
                Some((data, factory)) => (factory, data.live_entries().collect()),
                None => (NONE, Vec::new()),
            };
            value::defaultdict_new(factory, pairs)
        }
        _ => attribute_error(name),
    }
}

/// `default_factory` data attribute.
pub(crate) fn getattr(obj: i64, attr: &str) -> Option<i64> {
    match attr {
        "default_factory" => value::as_defaultdict(obj).map(|(_, factory)| factory),
        // `d.__missing__(key)` is a real method value, so a read (rather than a
        // direct call) observes the same bound callable CPython exposes.
        "__missing__" => value::as_defaultdict(obj)
            .map(|_| value::bound_method_new(obj, "__missing__".to_string())),
        // Copying/pickling reads these through `getattr`; return method
        // values so the receiver reaches the native bodies.
        "__copy__" | "__reduce__" => value::as_defaultdict(obj)
            .map(|_| value::bound_method_new(obj, attr.to_string())),
        _ => None,
    }
}

// -------------------------------------------------------------------------
// `collections.OrderedDict`
// -------------------------------------------------------------------------

/// Instance attribute holding the insertion-ordered backing dict.
///
/// The key is not a valid Python identifier, so it cannot collide with a
/// method or a keyword passed to the constructor.
const ORDERED_DATA_ATTR: &str = "\u{0}ordered_data";
/// Mutation counter observed by live iterators (CPython's `odict_iterator`
/// reports `RuntimeError` when the dict changed between steps).
const ORDERED_VERSION_ATTR: &str = "\u{0}ordered_version";
/// Hidden state of an `OrderedDict` iterator instance.
const ORDERED_ITER_TARGET_ATTR: &str = "\u{0}ordered_iter_target";
const ORDERED_ITER_INDEX_ATTR: &str = "\u{0}ordered_iter_index";
const ORDERED_ITER_VERSION_ATTR: &str = "\u{0}ordered_iter_version";

/// Current mutation counter of an `OrderedDict`.
fn ordereddict_version(obj: i64) -> i64 {
    value::instance_attr(obj, ORDERED_VERSION_ATTR)
        .and_then(value::as_integer)
        .unwrap_or(0)
}

/// Bumps the mutation counter after every content change.
fn ordereddict_bump(obj: i64) {
    let next = ordereddict_version(obj).wrapping_add(1);
    value::instance_setattr(
        obj,
        ORDERED_VERSION_ATTR.to_string(),
        ops::int_result(next),
    );
}

/// Entry points for the methods that bind keywords through their signature.
extern "C" fn ordereddict_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, other, kwargs)`.
    ordereddict_init(unsafe { std::slice::from_raw_parts(argv, 3) })
}

extern "C" fn ordereddict_update_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, other, kwargs)`.
    ordereddict_update(unsafe { std::slice::from_raw_parts(argv, 3) })
}

extern "C" fn ordereddict_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one slot (`self`).
    ordereddict_method("__repr__", unsafe { std::slice::from_raw_parts(argv, 1) })
}

extern "C" fn ordereddict_popitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, last)`.
    ordereddict_method("popitem", unsafe { std::slice::from_raw_parts(argv, 2) })
}

extern "C" fn ordereddict_move_to_end_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, key, last)`.
    ordereddict_method("move_to_end", unsafe { std::slice::from_raw_parts(argv, 3) })
}

extern "C" fn ordereddict_setdefault_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, key, default)`.
    ordereddict_method("setdefault", unsafe { std::slice::from_raw_parts(argv, 3) })
}

extern "C" fn ordereddict_fromkeys_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(cls, iterable, value)`.
    ordereddict_method("fromkeys", unsafe { std::slice::from_raw_parts(argv, 3) })
}

/// `OrderedDict.__init__(self, other=(), /, **kwargs)`: like `dict.__init__`, a
/// direct call merges into the existing contents instead of clearing them.
fn ordereddict_init(args: &[i64]) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("OrderedDict.__init__() missing self");
    };
    if ordereddict_data(obj).is_some() {
        return ordereddict_update(args);
    }
    let source = args.get(1).copied().unwrap_or(NONE);
    let keywords = args.get(2).copied().unwrap_or(NONE);
    let Some(pairs) = ordereddict_merge_pairs(source, keywords) else {
        return crate::exc::pending_value();
    };
    ordereddict_assign(obj, pairs);
    NONE
}

/// `OrderedDict.update(self, other=(), /, **kwargs)`.
fn ordereddict_update(args: &[i64]) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("OrderedDict.update() missing required argument 'self'");
    };
    if ordereddict_data(obj).is_none() {
        return type_error("OrderedDict.update() called on a non-OrderedDict instance");
    }
    let source = args.get(1).copied().unwrap_or(NONE);
    let keywords = args.get(2).copied().unwrap_or(NONE);
    let Some(incoming) = ordereddict_merge_pairs(source, keywords) else {
        return crate::exc::pending_value();
    };
    let mut pairs = ordereddict_pairs(obj);
    let mark = heap::root_values(&[]);
    for (key, item) in incoming {
        heap::root_values(&[key, item]);
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = item,
            None => pairs.push((key, item)),
        }
    }
    ordereddict_assign(obj, pairs);
    heap::release_roots(mark);
    NONE
}

/// Pairs from an optional mapping/iterable source plus the binder's `**kwargs`
/// dict, with later entries winning.
fn ordereddict_merge_pairs(source: i64, keywords: i64) -> Option<Vec<(i64, i64)>> {
    let mark = heap::root_values(&[]);
    let mut pairs = if source == NONE {
        Vec::new()
    } else {
        match ordereddict_collect(source) {
            Ok(pairs) => pairs,
            Err(_) => {
                heap::release_roots(mark);
                return None;
            }
        }
    };
    for (key, item) in keywords_of(keywords) {
        heap::root_values(&[key, item]);
        match container::dict_find(&pairs, key) {
            Some(position) => pairs[position].1 = item,
            None => pairs.push((key, item)),
        }
    }
    heap::release_roots(mark);
    Some(pairs)
}

/// Installs `pairs` as the object's backing data and bumps the version.
fn ordereddict_assign(obj: i64, pairs: Vec<(i64, i64)>) {
    let data = value::dict_new(pairs);
    let roots = heap::root_values(&[data]);
    value::instance_setattr(obj, ORDERED_DATA_ATTR.to_string(), data);
    heap::release_roots(roots);
    ordereddict_bump(obj);
}

/// Identity-stable `collections.OrderedDict` class.
///
/// The class object is cached in the globals registry: `collections.OrderedDict
/// is _collections.OrderedDict`, `isinstance` and method binding all require one
/// class value per runtime.
pub(crate) fn ordereddict_class() -> i64 {
    if let Some(cached) = globals::registry_get("collections.OrderedDict.class") {
        return cached;
    }
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(22);
    for (name, arity) in [
        ("__init__", 3),
        ("__getitem__", 2),
        ("__setitem__", 3),
        ("__delitem__", 2),
        ("__iter__", 1),
        ("__reversed__", 1),
        ("__len__", 1),
        ("__contains__", 2),
        ("__eq__", 2),
        ("__repr__", 1),
        ("__str__", 1),
        ("get", 3),
        ("keys", 1),
        ("values", 1),
        ("items", 1),
        ("move_to_end", 3),
        ("popitem", 2),
        ("pop", 3),
        ("update", 3),
        ("setdefault", 3),
        ("copy", 1),
        ("clear", 1),
    ] {
        let qualified = match name {
            "__init__" => "OrderedDict.__init__",
            "__getitem__" => "OrderedDict.__getitem__",
            "__setitem__" => "OrderedDict.__setitem__",
            "__delitem__" => "OrderedDict.__delitem__",
            "__iter__" => "OrderedDict.__iter__",
            "__reversed__" => "OrderedDict.__reversed__",
            "__len__" => "OrderedDict.__len__",
            "__contains__" => "OrderedDict.__contains__",
            "__eq__" => "OrderedDict.__eq__",
            "__repr__" => "OrderedDict.__repr__",
            "__str__" => "OrderedDict.__str__",
            "get" => "OrderedDict.get",
            "keys" => "OrderedDict.keys",
            "values" => "OrderedDict.values",
            "items" => "OrderedDict.items",
            "move_to_end" => "OrderedDict.move_to_end",
            "popitem" => "OrderedDict.popitem",
            "pop" => "OrderedDict.pop",
            "update" => "OrderedDict.update",
            "setdefault" => "OrderedDict.setdefault",
            "copy" => "OrderedDict.copy",
            "clear" => "OrderedDict.clear",
            _ => unreachable!(),
        };
        let function = value::native_function_new("collections", qualified, arity);
        let self_param = || ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        };
        match name {
            "__init__" | "update" => {
                // `OrderedDict(other=(), /, **kwds)`: the source is
                // positional-only, every keyword is a data entry, and a second
                // positional argument is the arity error `test_init` checks.
                value::function_set_signature(
                    function,
                    vec![
                        self_param(),
                        ParamMeta {
                            name: "other".to_string(),
                            kind: ParamKind::PosOnly,
                            default: Some(NONE),
                        },
                        ParamMeta {
                            name: "kwargs".to_string(),
                            kind: ParamKind::KwArg,
                            default: Some(NONE),
                        },
                    ],
                );
                value::function_set_full_entry(
                    function,
                    if name == "__init__" {
                        ordereddict_init_entry as *const () as usize
                    } else {
                        ordereddict_update_entry as *const () as usize
                    },
                );
            }
            "__repr__" | "__str__" => {
                repr_attr_signature(function, ordereddict_repr_entry as *const () as usize)
            }
            "popitem" => {
                value::function_set_signature(
                    function,
                    vec![
                        self_param(),
                        ParamMeta {
                            name: "last".to_string(),
                            kind: ParamKind::Positional,
                            default: Some(value::TRUE),
                        },
                    ],
                );
                value::function_set_full_entry(
                    function,
                    ordereddict_popitem_entry as *const () as usize,
                );
            }
            "move_to_end" => {
                value::function_set_signature(
                    function,
                    vec![
                        self_param(),
                        ParamMeta {
                            name: "key".to_string(),
                            kind: ParamKind::PosOnly,
                            default: None,
                        },
                        ParamMeta {
                            name: "last".to_string(),
                            kind: ParamKind::Positional,
                            default: Some(value::TRUE),
                        },
                    ],
                );
                value::function_set_full_entry(
                    function,
                    ordereddict_move_to_end_entry as *const () as usize,
                );
            }
            "setdefault" => {
                value::function_set_signature(
                    function,
                    vec![
                        self_param(),
                        ParamMeta {
                            name: "key".to_string(),
                            kind: ParamKind::PosOnly,
                            default: None,
                        },
                        ParamMeta {
                            name: "default".to_string(),
                            kind: ParamKind::Positional,
                            default: Some(NONE),
                        },
                    ],
                );
                value::function_set_full_entry(
                    function,
                    ordereddict_setdefault_entry as *const () as usize,
                );
            }
            _ => {}
        }
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    // `fromkeys` is a classmethod: the binder prepends the owner class.
    let fromkeys = value::native_function_new("collections", "OrderedDict.fromkeys", 3);
    value::function_set_signature(
        fromkeys,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            ParamMeta {
                name: "value".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(fromkeys, ordereddict_fromkeys_entry as *const () as usize);
    methods.push(("fromkeys".to_string(), fromkeys, MethodKind::Classmethod));
    let repr_attrs = take_repr(&mut methods);
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let repr_values: Vec<i64> = repr_attrs.iter().map(|(_, function)| *function).collect();
    let repr_roots = heap::root_values(&repr_values);
    let base = value::dict_class();
    let base_roots = heap::root_values(&[base]);
    // CPython's `OrderedDict` is a real `dict` subclass; `isinstance(x, dict)`
    // and libraries such as `plistlib` rely on that relationship.
    let class = value::class_new_full("OrderedDict".to_string(), base, methods, repr_attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set("collections.OrderedDict.class", class);
    heap::release_roots(class_roots);
    heap::release_roots(base_roots);
    heap::release_roots(repr_roots);
    heap::release_roots(method_roots);
    class
}

/// Data dict of an `OrderedDict` (or subclass) instance.
fn ordereddict_data(obj: i64) -> Option<i64> {
    let class = value::instance_class_value(obj)?;
    if !value::is_subclass_of(class, ordereddict_class()) {
        return None;
    }
    value::instance_attr(obj, ORDERED_DATA_ATTR)
}

/// Whether `value` is an `OrderedDict` (or subclass) instance.
pub(crate) fn is_ordereddict_instance(value: i64) -> bool {
    ordereddict_data(value).is_some()
}

/// The backing pairs of an `OrderedDict` instance, for the generic mapping
/// protocol (`dict(ordered)`, `dict.update`, plistlib's writer).
pub(crate) fn ordereddict_mapping_pairs(value: i64) -> Option<&'static [(i64, i64)]> {
    ordereddict_data(value).and_then(value::as_dict)
}

/// Snapshot of an `OrderedDict`'s `(key, value)` pairs in insertion order.
fn ordereddict_pairs(obj: i64) -> Vec<(i64, i64)> {
    ordereddict_data(obj)
        .and_then(value::as_dict)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default()
}

/// Replaces the backing dict of `obj`, preserving the pair order in `pairs`.
///
/// The backing dict itself is replaced (the pair snapshot came from a Rust
/// copy), so live iterators detect the change through the version counter
/// instead of a dict-identity change.
fn ordereddict_store(obj: i64, pairs: Vec<(i64, i64)>) {
    ordereddict_assign(obj, pairs);
}

/// Allocates an `OrderedDict` of `class` holding `pairs` in order.
fn ordereddict_from_pairs_of(class: i64, pairs: Vec<(i64, i64)>) -> i64 {
    let data = value::dict_new(pairs);
    let roots = heap::root_values(std::slice::from_ref(&data));
    let instance = value::instance_new(class);
    value::instance_setattr(instance, ORDERED_DATA_ATTR.to_string(), data);
    value::instance_setattr(instance, ORDERED_VERSION_ATTR.to_string(), ops::int_result(0));
    heap::release_roots(roots);
    instance
}

/// Allocates a base `OrderedDict` holding `pairs` in order.
fn ordereddict_from_pairs(pairs: Vec<(i64, i64)>) -> i64 {
    ordereddict_from_pairs_of(ordereddict_class(), pairs)
}

thread_local! {
    /// Objects whose `__repr__` is currently being rendered on this thread.
    static ORDERED_REPR_ACTIVE: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct OrderedReprGuard {
    address: usize,
}

impl Drop for OrderedReprGuard {
    fn drop(&mut self) {
        ORDERED_REPR_ACTIVE.with(|active| {
            let mut active = active.borrow_mut();
            if let Some(index) = active.iter().rposition(|&value| value == self.address) {
                active.remove(index);
            }
        });
    }
}

/// `OrderedDict.__repr__`: `OrderedDict({'a': 1, ...})` with a `...` marker for
/// a recursive value, exactly like CPython's `odict_repr`.
fn ordereddict_repr(obj: i64, data: i64) -> i64 {
    let address = obj as usize;
    let fresh = ORDERED_REPR_ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if active.contains(&address) {
            false
        } else {
            active.push(address);
            true
        }
    });
    if !fresh {
        return value::str_alloc("...".to_string());
    }
    let _guard = OrderedReprGuard { address };
    let name = value::instance_class_name(obj).unwrap_or("OrderedDict");
    let pairs = value::as_dict(data)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    if pairs.is_empty() {
        return value::str_alloc(format!("{name}()"));
    }
    let roots = heap::root_values(
        &pairs
            .iter()
            .flat_map(|(key, item)| [*key, *item])
            .collect::<Vec<_>>(),
    );
    let mut rendered = Vec::with_capacity(pairs.len());
    for (key, item) in &pairs {
        rendered.push(format!("{}: {}", value::repr(*key), value::repr(*item)));
    }
    heap::release_roots(roots);
    value::str_alloc(format!("{name}({{{}}})", rendered.join(", ")))
}

/// Identity-stable `OrderedDict` iterator class.
///
/// A real class instance (rather than a snapshot iterator) so iterators can
/// observe the receiver's mutation counter: CPython's `odict_iterator` raises
/// `RuntimeError` when the dict changed between `next()` calls.
fn ordereddict_iterator_class() -> i64 {
    const KEY: &str = "collections.OrderedDict.iterator_class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let self_param = || ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    };
    let next = value::native_function_new("collections", "odict_iterator.__next__", 1);
    value::function_set_signature(next, vec![self_param()]);
    value::function_set_full_entry(next, ordereddict_iter_next_entry as *const () as usize);
    let iter = value::native_function_new("collections", "odict_iterator.__iter__", 1);
    value::function_set_signature(iter, vec![self_param()]);
    value::function_set_full_entry(iter, ordereddict_iter_self_entry as *const () as usize);
    let roots = heap::root_values(&[next, iter]);
    let methods = vec![
        ("__next__".to_string(), next, MethodKind::Normal),
        ("__iter__".to_string(), iter, MethodKind::Normal),
    ];
    let class = value::class_new_full("odict_iterator".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

extern "C" fn ordereddict_iter_self_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the receiver slot.
    unsafe { *argv }
}

extern "C" fn ordereddict_iter_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the receiver slot.
    let iterator = unsafe { *argv };
    let Some(target) = value::instance_attr(iterator, ORDERED_ITER_TARGET_ATTR) else {
        return exc::raise_with_message(crate::exc::STOP_ITERATION, "");
    };
    let version = value::instance_attr(iterator, ORDERED_ITER_VERSION_ATTR)
        .and_then(value::as_integer)
        .unwrap_or(0);
    if version != ordereddict_version(target) {
        return exc::raise_with_message(crate::exc::RUNTIME_ERROR, "OrderedDict mutated during iteration");
    }
    let index = value::instance_attr(iterator, ORDERED_ITER_INDEX_ATTR)
        .and_then(value::as_integer)
        .unwrap_or(0);
    let keys: Vec<i64> = ordereddict_data(target)
        .and_then(value::as_dict)
        .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
        .unwrap_or_default();
    let Ok(position) = usize::try_from(index) else {
        return exc::raise_with_message(crate::exc::STOP_ITERATION, "");
    };
    let Some(&key) = keys.get(position) else {
        return exc::raise_with_message(crate::exc::STOP_ITERATION, "");
    };
    let next = ops::int_result(index.saturating_add(1));
    value::instance_setattr(iterator, ORDERED_ITER_INDEX_ATTR.to_string(), next);
    key
}

/// Allocates an iterator over `target` at its current mutation counter.
fn ordereddict_iterator_new(target: i64, _data: i64) -> i64 {
    let iterator = value::instance_new(ordereddict_iterator_class());
    let roots = heap::root_values(&[iterator, target]);
    value::instance_setattr(
        iterator,
        ORDERED_ITER_TARGET_ATTR.to_string(),
        target,
    );
    value::instance_setattr(
        iterator,
        ORDERED_ITER_INDEX_ATTR.to_string(),
        ops::int_result(0),
    );
    value::instance_setattr(
        iterator,
        ORDERED_ITER_VERSION_ATTR.to_string(),
        ops::int_result(ordereddict_version(target)),
    );
    heap::release_roots(roots);
    iterator
}

/// `(key, value)` from a 2-item tuple/list, for the iterable constructor form.
fn ordereddict_pair(item: i64) -> Option<(i64, i64)> {
    let values = value::as_tuple(item).or_else(|| value::as_list(item))?;
    if values.len() != 2 {
        return None;
    }
    Some((values[0], values[1]))
}

/// Collects the pairs of a mapping or of an iterable of 2-item sequences.
///
/// Every key is checked for hashability, exactly like `dict` construction.
fn ordereddict_collect(source: i64) -> Result<Vec<(i64, i64)>, i64> {
    if let Some(data) = ordereddict_data(source) {
        let Some(pairs) = value::as_dict(data) else {
            return Ok(Vec::new());
        };
        return Ok(pairs.to_vec());
    }
    if let Some(pairs) = value::as_dict(source) {
        return Ok(pairs.to_vec());
    }
    if let Some((data, _)) = value::defaultdict_data(source) {
        return Ok(data.live_entries().collect());
    }
    let iterator = iter::iter_of(source);
    if exc::pending() {
        return Err(NONE);
    }
    // The collected pairs live in Rust memory that the collector does not
    // scan; the caller takes a root marker before calling so it can release
    // them once the result owns the pairs.
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        let Some((key, value)) = ordereddict_pair(item) else {
            return Err(type_error(&format!(
                "cannot convert dictionary update sequence element #{} to a sequence",
                pairs.len()
            )));
        };
        if let Some(name) = container::unhashable_name(key) {
            return Err(type_error(&container::unhashable_message(name)));
        }
        heap::root_values(&[key, value]);
        pairs.push((key, value));
    }
    Ok(pairs)
}

/// `OrderedDict()` / `OrderedDict(iterable_or_mapping, **kwargs)`.
fn ordereddict_new(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mark = heap::root_values(&[]);
    let mut pairs = if let Some(source) = args.first().copied() {
        match ordereddict_collect(source) {
            Ok(pairs) => pairs,
            Err(err) => {
                heap::release_roots(mark);
                return err;
            }
        }
    } else {
        Vec::new()
    };
    for (name, value) in keywords {
        let key = value::str_alloc(name.clone());
        heap::root_values(&[key, *value]);
        if let Some(position) = container::dict_find(&pairs, key) {
            pairs[position].1 = *value;
        } else {
            pairs.push((key, *value));
        }
    }
    let result = ordereddict_from_pairs(pairs);
    heap::release_roots(mark);
    result
}

/// Shared validation for the mutating methods: only `OrderedDict` instances
/// have this backing store.
fn ordereddict_receiver(method: &str, args: &[i64]) -> Result<(i64, i64), i64> {
    let Some(&obj) = args.first() else {
        return Err(type_error(&format!(
            "OrderedDict.{method}() missing required argument 'self'"
        )));
    };
    match ordereddict_data(obj) {
        Some(data) => Ok((obj, data)),
        None => Err(type_error(&format!(
            "descriptor '{method}' for 'OrderedDict' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        ))),
    }
}

fn ordereddict_items(args: &[i64], name: &str) -> i64 {
    let Ok((_, data)) = ordereddict_receiver(name, args) else {
        return crate::exc::pending_value();
    };
    // CPython's `OrderedDict.keys()`/`.items()` are the dict view types (the
    // pure-Python class only overrides their `__reversed__`), so identity and
    // set comparisons against `dict(od).keys()` agree.
    let kind = match name {
        "keys" => value::DictViewKind::Keys,
        "values" => value::DictViewKind::Values,
        _ => value::DictViewKind::Items,
    };
    value::dict_view_new(data, kind)
}

/// Implements the native `OrderedDict` method bodies.
fn ordereddict_method(name: &str, args: &[i64]) -> i64 {
    match name {
        "__init__" => ordereddict_init(args),
        "fromkeys" => {
            // `OrderedDict.fromkeys(iterable, value=None)`: the classmethod
            // binder passes the owner class first.
            let Some(&class) = args.first() else {
                return type_error("OrderedDict.fromkeys() missing required argument 'cls'");
            };
            if !value::is_subclass_of(class, ordereddict_class()) {
                return type_error("OrderedDict.fromkeys() requires an OrderedDict class");
            }
            let Some(&iterable) = args.get(1) else {
                return type_error("OrderedDict.fromkeys() missing required argument 'iterable'");
            };
            let default = args.get(2).copied().unwrap_or(NONE);
            let iterator = iter::iter_of(iterable);
            if exc::pending() {
                return NONE;
            }
            let mark = heap::root_values(&[]);
            let mut pairs: Vec<(i64, i64)> = Vec::new();
            loop {
                let mut key = NONE;
                let status = iter::iter_next(iterator, &mut key);
                if exc::pending() {
                    heap::release_roots(mark);
                    return NONE;
                }
                if status == 0 {
                    break;
                }
                if let Some(unhashable) = container::unhashable_name(key) {
                    heap::release_roots(mark);
                    return type_error(&container::unhashable_message(unhashable));
                }
                if container::dict_find(&pairs, key).is_none() {
                    heap::root_values(&[key, default]);
                    pairs.push((key, default));
                }
            }
            let result = ordereddict_from_pairs_of(class, pairs);
            heap::release_roots(mark);
            result
        }
        "__getitem__" | "__delitem__" | "pop" => {
            let Ok((obj, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return type_error(&format!("OrderedDict.{name}() missing required argument"));
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let pairs = value::as_dict(data)
                .map(|pairs| pairs.to_vec())
                .unwrap_or_default();
            let Some(position) = container::dict_find(&pairs, key) else {
                if name == "pop" {
                    if let Some(&default) = args.get(2) {
                        return default;
                    }
                }
                return exc::raise_key_error(key);
            };
            let (_, existing) = pairs[position];
            if name == "__getitem__" {
                return existing;
            }
            let mut remaining = pairs;
            remaining.remove(position);
            ordereddict_store(obj, remaining);
            if name == "pop" {
                existing
            } else {
                NONE
            }
        }
        "__setitem__" => {
            let Ok((obj, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let (Some(&key), Some(&new_value)) = (args.get(1), args.get(2)) else {
                return type_error("OrderedDict.__setitem__() requires a key and a value");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            if let Some(mut pairs) = value::dict_pairs_mut(data) {
                container::dict_insert_barrier(data, &mut *pairs, key, new_value);
            }
            ordereddict_bump(obj);
            NONE
        }
        "__iter__" => {
            let Ok((obj, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            ordereddict_iterator_new(obj, data)
        }
        "__reversed__" => {
            let Ok((_, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let mut keys: Vec<i64> = value::as_dict(data)
                .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
                .unwrap_or_default();
            keys.reverse();
            iter::iter_new(value::list_new(keys))
        }
        "__len__" => {
            let Ok((_, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            value::encode_int(value::as_dict(data).map_or(0, |pairs| pairs.len() as i64))
                .unwrap_or(NONE)
        }
        "__contains__" => {
            let Ok((_, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return value::bool_value(false);
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let found = value::as_dict(data)
                .and_then(|pairs| container::dict_find(pairs, key))
                .is_some();
            value::bool_value(found)
        }
        "__eq__" => {
            let Some(&obj) = args.first() else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(left_data) = ordereddict_data(obj) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(left) = value::as_dict(left_data) else {
                return value::NOT_IMPLEMENTED;
            };
            if let Some(right) = ordereddict_data(other).and_then(value::as_dict) {
                let equal = left.len() == right.len()
                    && left.iter().zip(right.iter()).all(|(&(lk, lv), &(rk, rv))| {
                        container::equals(lk, rk) && container::equals(lv, rv)
                    });
                return value::bool_value(equal);
            }
            if value::as_dict(other).is_some() || value::as_defaultdict(other).is_some() {
                return value::bool_value(container::equals(left_data, other));
            }
            value::NOT_IMPLEMENTED
        }
        "__repr__" | "__str__" => {
            let Ok((obj, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            ordereddict_repr(obj, data)
        }
        "get" => {
            let Ok((_, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return type_error("OrderedDict.get() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let default = args.get(2).copied().unwrap_or(NONE);
            let Some(pairs) = value::as_dict(data) else {
                return default;
            };
            match container::dict_find(pairs, key) {
                Some(position) => pairs.get(position).map_or(default, |&(_, item)| item),
                None => default,
            }
        }
        "keys" | "values" | "items" => ordereddict_items(args, name),
        "move_to_end" => {
            let Ok((obj, _)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return type_error("OrderedDict.move_to_end() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let last = args.get(2).copied().is_none_or(value::truthy);
            let mut pairs = ordereddict_pairs(obj);
            let Some(position) = container::dict_find(&pairs, key) else {
                return exc::raise_key_error(key);
            };
            let pair = pairs.remove(position);
            if last {
                pairs.push(pair);
            } else {
                pairs.insert(0, pair);
            }
            ordereddict_store(obj, pairs);
            NONE
        }
        "popitem" => {
            let Ok((obj, _)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let last = args.get(1).copied().is_none_or(value::truthy);
            let mut pairs = ordereddict_pairs(obj);
            let pair = if last {
                pairs.pop()
            } else if pairs.is_empty() {
                None
            } else {
                Some(pairs.remove(0))
            };
            let Some((key, item)) = pair else {
                return exc::raise_with_message(KEY_ERROR, "dictionary is empty");
            };
            ordereddict_store(obj, pairs);
            value::tuple_new(vec![key, item])
        }
        "update" => ordereddict_update(args),
        "setdefault" => {
            let Ok((obj, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return type_error("OrderedDict.setdefault() missing required argument 'key'");
            };
            if let Some(unhashable) = container::unhashable_name(key) {
                return type_error(&container::unhashable_message(unhashable));
            }
            let default = args.get(2).copied().unwrap_or(NONE);
            if let Some(pairs) = value::as_dict(data) {
                if let Some(position) = container::dict_find(pairs, key) {
                    return pairs[position].1;
                }
            }
            if let Some(mut pairs) = value::dict_pairs_mut(data) {
                container::dict_insert_barrier(data, &mut *pairs, key, default);
            }
            ordereddict_bump(obj);
            default
        }
        "copy" => {
            let Ok((obj, _)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            ordereddict_from_pairs(ordereddict_pairs(obj))
        }
        "clear" => {
            let Ok((_, data)) = ordereddict_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            if let Some(mut pairs) = value::dict_pairs_mut(data) {
                pairs.clear();
            }
            NONE
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'OrderedDict' object has no attribute '{name}'"),
        ),
    }
}

// -------------------------------------------------------------------------
// `collections.Counter`
// -------------------------------------------------------------------------

/// Instance attribute holding the counter's `(element, count)` dict.
const COUNTER_DATA_ATTR: &str = "\u{0}counter_data";

/// Identity-stable `collections.Counter` class.
///
/// `Counter` is a `dict` subclass: the class derives from the cached native
/// `dict` class, so `isinstance(Counter(), dict)` follows the dict ancestry.
/// The counts live in an instance-owned dict, which keeps insertion order and
/// key hashing identical to `dict`.
pub(crate) fn counter_class() -> i64 {
    if let Some(cached) = globals::registry_get("collections.Counter.class") {
        return cached;
    }
    let base = value::type_class(value::dict_new(Vec::new()));
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(28);
    for (name, qualified, arity) in [
        ("__init__", "Counter.__init__", usize::MAX),
        ("__getitem__", "Counter.__getitem__", 2),
        ("__missing__", "Counter.__missing__", 2),
        ("__setitem__", "Counter.__setitem__", 3),
        ("__delitem__", "Counter.__delitem__", 2),
        ("__iter__", "Counter.__iter__", 1),
        ("__len__", "Counter.__len__", 1),
        ("__contains__", "Counter.__contains__", 2),
        ("__eq__", "Counter.__eq__", 2),
        ("__ne__", "Counter.__ne__", 2),
        ("__add__", "Counter.__add__", 2),
        ("__sub__", "Counter.__sub__", 2),
        ("__and__", "Counter.__and__", 2),
        ("__or__", "Counter.__or__", 2),
        ("__pos__", "Counter.__pos__", 1),
        ("__neg__", "Counter.__neg__", 1),
        ("__repr__", "Counter.__repr__", 1),
        ("__str__", "Counter.__str__", 1),
        ("get", "Counter.get", 3),
        ("keys", "Counter.keys", 1),
        ("values", "Counter.values", 1),
        ("items", "Counter.items", 1),
        ("update", "Counter.update", 2),
        ("subtract", "Counter.subtract", 2),
        ("elements", "Counter.elements", 1),
        ("most_common", "Counter.most_common", 2),
        ("total", "Counter.total", 1),
        ("copy", "Counter.copy", 1),
        ("clear", "Counter.clear", 1),
        ("pop", "Counter.pop", 3),
        ("popitem", "Counter.popitem", 1),
        ("setdefault", "Counter.setdefault", 3),
    ] {
        methods.push((
            name.to_string(),
            value::native_function_new("collections", qualified, arity),
            MethodKind::Normal,
        ));
    }
    let fromkeys = value::native_function_new("collections", "Counter.fromkeys", 3);
    value::function_set_signature(
        fromkeys,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            ParamMeta {
                name: "value".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(fromkeys, counter_fromkeys_entry as *const () as usize);
    methods.push(("fromkeys".to_string(), fromkeys, MethodKind::Classmethod));
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new_full("Counter".to_string(), base, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set("collections.Counter.class", class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// The counts dict of a `Counter` (or subclass) instance.
fn counter_data(obj: i64) -> Option<i64> {
    let class = value::instance_class_value(obj)?;
    if !value::is_subclass_of(class, counter_class()) {
        return None;
    }
    value::instance_attr(obj, COUNTER_DATA_ATTR)
}

/// Whether `v` is a `Counter` instance, for the `dict` `isinstance` check.
///
/// Uses the cached class (never creating it) so `isinstance(x, dict)` stays
/// cheap for values that have nothing to do with counters.
pub(crate) fn is_counter_instance(v: i64) -> bool {
    let Some(class) = value::instance_class_value(v) else {
        return false;
    };
    let Some(counter) = globals::registry_get("collections.Counter.class") else {
        return false;
    };
    value::is_subclass_of(class, counter)
}

/// Snapshot of a counter's `(element, count)` pairs in insertion order.
fn counter_pairs(obj: i64) -> Vec<(i64, i64)> {
    counter_data(obj)
        .and_then(value::dict_data)
        .map(|data| data.live_entries().collect())
        .unwrap_or_default()
}

/// Replaces the counts dict, preserving the order of `pairs`.
fn counter_store(obj: i64, pairs: Vec<(i64, i64)>) {
    let data = value::dict_new(pairs);
    let roots = heap::root_values(std::slice::from_ref(&data));
    value::instance_setattr(obj, COUNTER_DATA_ATTR.to_string(), data);
    heap::release_roots(roots);
}

/// Allocates a counter of `class` holding `pairs` in order.
fn counter_alloc(class: i64, pairs: Vec<(i64, i64)>) -> i64 {
    let data = value::dict_new(pairs);
    let roots = heap::root_values(std::slice::from_ref(&data));
    let instance = value::instance_new(class);
    value::instance_setattr(instance, COUNTER_DATA_ATTR.to_string(), data);
    heap::release_roots(roots);
    instance
}

/// Allocates a `Counter` (not a subclass) holding `pairs`.
fn counter_from_pairs(pairs: Vec<(i64, i64)>) -> i64 {
    counter_alloc(counter_class(), pairs)
}

fn counter_zero() -> i64 {
    value::encode_int(0).unwrap_or(NONE)
}

/// Whether `key` hashes and compares without running user code: plain
/// strings/numbers/bytes and big integers are the common counting keys.
/// Tuples are excluded because their elements may be user objects.
fn counter_plain_key(key: i64) -> bool {
    value::is_int(key)
        || value::is_special(key)
        || value::plain_str_view(key).is_some()
        || value::as_float(key).is_some()
        || value::as_bytes(key).is_some()
        || value::as_bigint(key).is_some()
}

/// Count of `key`, with `0` for a missing key.
fn counter_count(obj: i64, key: i64) -> i64 {
    counter_data(obj)
        .and_then(value::dict_data)
        .and_then(|data| data.get(key))
        .unwrap_or_else(counter_zero)
}

/// Inserts or overwrites `key` in a counter's data dict at `target`.
fn counter_insert_target(target: i64, key: i64, count: i64) -> bool {
    let count_roots = if value::is_heap(count) {
        Some(heap::root_values(std::slice::from_ref(&count)))
    } else {
        None
    };
    let inserted = if let Some(mut pairs) = value::dict_pairs_mut(target) {
        container::dict_insert_barrier(target, &mut pairs, key, count);
        true
    } else {
        false
    };
    if let Some(mark) = count_roots {
        heap::release_roots(mark);
    }
    inserted
}

/// Adds (`subtract == false`) or subtracts `delta` to `key`'s count in the
/// data dict `target`. Computes the key hash once and never holds a mutable
/// borrow across `ops::add`/`ops::sub`; `false` means an exception is pending.
fn counter_update_key(target: i64, key: i64, delta: i64, subtract: bool) -> bool {
    let key_heap = value::is_heap(key);
    let pre_roots = if key_heap && !counter_plain_key(key) {
        Some(heap::root_values(std::slice::from_ref(&key)))
    } else {
        None
    };
    let pending_before = exc::pending();
    let hash = container::key_hash(key);
    if !pending_before && exc::pending() {
        if let Some(mark) = pre_roots {
            heap::release_roots(mark);
        }
        return false;
    }
    let Some(data) = value::dict_data(target) else {
        if let Some(mark) = pre_roots {
            heap::release_roots(mark);
        }
        return false;
    };
    let found = data.get_hashed(hash, key);
    if !pending_before && exc::pending() {
        if let Some(mark) = pre_roots {
            heap::release_roots(mark);
        }
        return false;
    }
    let current = found.unwrap_or_else(counter_zero);
    // A user `__add__`/`__sub__` can allocate; keep a heap key alive across
    // it when the arithmetic is not plain tagged-integer math.
    let post_roots = if pre_roots.is_none()
        && key_heap
        && (!value::is_int(current) || !value::is_int(delta))
    {
        Some(heap::root_values(std::slice::from_ref(&key)))
    } else {
        None
    };
    let next = if subtract {
        ops::sub(current, delta)
    } else {
        ops::add(current, delta)
    };
    let next_roots = if value::is_heap(next) {
        Some(heap::root_values(std::slice::from_ref(&next)))
    } else {
        None
    };
    let ok = if exc::pending() {
        false
    } else {
        match value::dict_pairs_mut(target) {
            Some(mut pairs) => {
                container::dict_insert_barrier_hashed(target, &mut pairs, hash, key, next);
                !exc::pending()
            }
            None => false,
        }
    };
    if let Some(mark) = next_roots {
        heap::release_roots(mark);
    }
    if let Some(mark) = post_roots {
        heap::release_roots(mark);
    }
    if let Some(mark) = pre_roots {
        heap::release_roots(mark);
    }
    ok
}

/// The `(key, value)` pairs of a mapping source, or `None` for an iterable.
fn counter_mapping(source: i64) -> Option<Vec<(i64, i64)>> {
    if value::instance_class_value(source).is_some() {
        if let Some(data) = counter_data(source) {
            return value::dict_data(data)
                .map(|data| data.live_entries().collect());
        }
        if let Some(data) = ordereddict_data(source) {
            return value::as_dict(data).map(|pairs| pairs.to_vec());
        }
    }
    if let Some(pairs) = value::as_dict(source) {
        return Some(pairs.to_vec());
    }
    value::defaultdict_data(source).map(|(data, _)| data.live_entries().collect())
}

/// Merges a mapping's counts into the data dict `target`: `update` adds (or
/// copies the values directly into an empty counter, like CPython's
/// `dict.update` shortcut), `subtract` removes.
fn counter_merge_mapping(target: i64, pairs: &[(i64, i64)], subtract: bool) -> bool {
    let empty_update = !subtract
        && value::dict_data(target).is_some_and(|data| data.is_empty());
    for &(key, count) in pairs {
        if let Some(name) = container::unhashable_name(key) {
            type_error(&container::unhashable_message(name));
            return false;
        }
        if empty_update {
            if !counter_insert_target(target, key, count) || exc::pending() {
                return false;
            }
        } else if !counter_update_key(target, key, count, subtract) {
            return false;
        }
    }
    true
}

/// Plain exact-builtin hashable key accepted by the guarded counting fast
/// path: [`counter_plain_key`], but excluding user objects and unhashable
/// byte-like containers.
fn counter_fast_plain_key(key: i64) -> bool {
    if value::as_instance(key).is_some() {
        return false;
    }
    counter_plain_key(key) && container::unhashable_name(key).is_none()
}

/// Whether every key already stored in the counts dict `target` is a plain
/// builtin key, so comparing a plain incoming key can never dispatch user
/// `__eq__` while the dict guard is held.
fn counter_plain_target(target: i64) -> bool {
    value::dict_data(target)
        .is_some_and(|data| data.live_entries().all(|(key, _)| counter_fast_plain_key(key)))
}

/// One plain-key increment with the counts dict guard held: hashes `item`
/// once and updates a tagged-integer count in place. Returns `false` when the
/// item, stored count or tagged range requires the generic update path.
fn counter_fast_plain_update(
    pairs: &mut container::DictData,
    target: i64,
    item: i64,
    subtract: bool,
) -> bool {
    if exc::pending() || !counter_fast_plain_key(item) {
        return false;
    }
    let hash = container::key_hash(item);
    if exc::pending() {
        return false;
    }
    let current = pairs.get_hashed(hash, item).unwrap_or_else(counter_zero);
    if exc::pending() || !value::is_int(current) {
        return false;
    }
    let count = current >> 3;
    let next_count = if subtract {
        count.checked_sub(1)
    } else {
        count.checked_add(1)
    };
    let Some(next_count) = next_count else {
        return false;
    };
    let Some(next) = value::encode_int(next_count) else {
        return false;
    };
    container::dict_insert_barrier_hashed(target, pairs, hash, item, next);
    true
}

/// Counts every item of `source` into the data dict `target`. Fast paths for
/// plain lists, tuples and ranges avoid the generic iterator dispatch; any
/// other source iterates through the runtime iterator with the iterator and
/// freshly produced heap items rooted.
fn counter_count_into(target: i64, source: i64, subtract: bool) -> bool {
    let one = value::encode_int(1).unwrap_or(NONE);
    if value::as_instance(source).is_none() {
        if value::as_list(source).is_some() {
            // Re-read the list through its backing slice each step so a user
            // hash/arithmetic callback mutating the source is observed.
            let mut index = 0usize;
            if counter_plain_target(target) {
                if let Some(mut pairs) = value::dict_pairs_mut(target) {
                    loop {
                        let Some(item) =
                            value::as_list(source).and_then(|items| items.get(index).copied())
                        else {
                            return true;
                        };
                        if !counter_fast_plain_update(&mut pairs, target, item, subtract) {
                            break;
                        }
                        index += 1;
                    }
                }
            }
            loop {
                let Some(item) =
                    value::as_list(source).and_then(|items| items.get(index).copied())
                else {
                    return true;
                };
                if let Some(name) = container::unhashable_name(item) {
                    type_error(&container::unhashable_message(name));
                    return false;
                }
                if !counter_update_key(target, item, one, subtract) {
                    return false;
                }
                index += 1;
            }
        }
        if let Some(items) = value::as_tuple(source) {
            let mut index = 0usize;
            if counter_plain_target(target) {
                if let Some(mut pairs) = value::dict_pairs_mut(target) {
                    while index < items.len() {
                        if !counter_fast_plain_update(&mut pairs, target, items[index], subtract) {
                            break;
                        }
                        index += 1;
                    }
                }
            }
            if index == items.len() {
                return true;
            }
            for &item in &items[index..] {
                if let Some(name) = container::unhashable_name(item) {
                    type_error(&container::unhashable_message(name));
                    return false;
                }
                if !counter_update_key(target, item, one, subtract) {
                    return false;
                }
            }
            return true;
        }
        if let Some(text) = value::as_str(source) {
            for ch in text.chars() {
                let item = value::str_char_value(ch);
                let item_roots = if value::is_heap(item) {
                    Some(heap::root_values(std::slice::from_ref(&item)))
                } else {
                    None
                };
                let ok = counter_update_key(target, item, one, subtract);
                if let Some(mark) = item_roots {
                    heap::release_roots(mark);
                }
                if !ok {
                    return false;
                }
            }
            return true;
        }
        if let Some((start, stop, step)) = value::as_range(source) {
            let length = value::range_length_u128(start, stop, step);
            if length <= usize::MAX as u128 {
                let mut index = 0usize;
                while (index as u128) < length {
                    let Some(raw) = value::range_item(start, stop, step, index) else {
                        break;
                    };
                    let item = ops::int_result(raw);
                    if let Some(name) = container::unhashable_name(item) {
                        type_error(&container::unhashable_message(name));
                        return false;
                    }
                    let item_roots = if value::is_heap(item) {
                        Some(heap::root_values(std::slice::from_ref(&item)))
                    } else {
                        None
                    };
                    let ok = counter_update_key(target, item, one, subtract);
                    if let Some(mark) = item_roots {
                        heap::release_roots(mark);
                    }
                    if !ok {
                        return false;
                    }
                    index += 1;
                }
                return true;
            }
        }
    }
    let iterator = iter::iter_of(source);
    if exc::pending() {
        return false;
    }
    let iterator_roots = heap::root_values(std::slice::from_ref(&iterator));
    let ok = loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            break false;
        }
        if status == 0 {
            break true;
        }
        if let Some(name) = container::unhashable_name(item) {
            type_error(&container::unhashable_message(name));
            break false;
        }
        let item_roots = if value::is_heap(item) {
            Some(heap::root_values(std::slice::from_ref(&item)))
        } else {
            None
        };
        let updated = counter_update_key(target, item, one, subtract);
        if let Some(mark) = item_roots {
            heap::release_roots(mark);
        }
        if !updated {
            break false;
        }
    };
    heap::release_roots(iterator_roots);
    ok
}

/// `update`/`subtract` body. `false` means an exception is pending.
fn counter_update_counts(obj: i64, source: i64, subtract: bool) -> bool {
    let Some(target) = counter_data(obj) else {
        return false;
    };
    let roots = heap::root_values(&[target, source]);
    let result = if let Some(pairs) = counter_mapping(source) {
        let live: Vec<i64> = pairs
            .iter()
            .flat_map(|&(key, count)| [key, count])
            .collect();
        let pair_roots = heap::root_values(&live);
        let ok = counter_merge_mapping(target, &pairs, subtract);
        heap::release_roots(pair_roots);
        ok
    } else {
        counter_count_into(target, source, subtract)
    };
    heap::release_roots(roots);
    result
}

/// `collections._count_elements(mapping, iterable)`.
///
/// CPython's pure-Python fallback (`collections/__init__.py`) increments the
/// count of every element in `iterable` through the mapping protocol and
/// returns `None`. Plain `dict` and `Counter` (whose counts live in a private
/// dict) are the mappings the stdlib passes; both are updated in place so
/// insertion order is preserved.
pub(crate) fn count_elements(args: &[i64]) -> i64 {
    let mapping = args.first().copied().unwrap_or(NONE);
    let iterable = args.get(1).copied().unwrap_or(NONE);
    let target = (if is_counter_instance(mapping) {
        counter_data(mapping)
    } else {
        None
    })
    .or_else(|| value::dict_data(mapping).map(|_| mapping));
    let Some(target) = target else {
        return type_error(&format!(
            "_count_elements() argument 1 must be a mapping, not {}",
            value::type_name(mapping)
        ));
    };
    let roots = heap::root_values(&[mapping, iterable, target]);
    let _ = counter_count_into(target, iterable, false);
    heap::release_roots(roots);
    NONE
}

/// Identity-stable native function for `collections._count_elements`.
pub(crate) fn count_elements_function() -> i64 {
    if let Some(cached) = globals::registry_get("collections._count_elements") {
        return cached;
    }
    let function = value::native_function_new("collections", "_count_elements", 2);
    globals::registry_set("collections._count_elements", function);
    function
}

/// Whether count `v` is greater than zero; `None` means an exception.
fn counter_positive(v: i64) -> Option<bool> {
    if let Some(count) = value::as_integer(v) {
        return Some(count > 0);
    }
    let result = ops::binop(ops::OP_GT, v, counter_zero());
    if exc::pending() {
        return None;
    }
    Some(value::truthy(result))
}

/// Whether count `v` is less than zero; `None` means an exception.
fn counter_negative(v: i64) -> Option<bool> {
    if let Some(count) = value::as_integer(v) {
        return Some(count < 0);
    }
    let result = ops::binop(ops::OP_LT, v, counter_zero());
    if exc::pending() {
        return None;
    }
    Some(value::truthy(result))
}

/// Descending order of two counts (the order `most_common` wants).
fn counter_count_order(a: i64, b: i64) -> Option<Ordering> {
    if container::equals(a, b) {
        return Some(Ordering::Equal);
    }
    let result = ops::binop(ops::OP_GT, a, b);
    if exc::pending() {
        return None;
    }
    if value::truthy(result) {
        Some(Ordering::Less)
    } else {
        Some(Ordering::Greater)
    }
}

/// `Counter.update(..., **kwds)` / `Counter.subtract(..., **kwds)`: apply the
/// optional positional source and then merge each keyword as an element with
/// its value as the count delta (CPython's `self.update(kwds)` mapping step).
fn counter_method_keywords(
    args: &[i64],
    keywords: &[(String, i64)],
    subtract: bool,
) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("Counter.update() missing required argument 'self'");
    };
    if counter_data(obj).is_none() {
        return type_error(&format!(
            "descriptor 'update' for 'Counter' objects doesn't apply to a '{}' object",
            value::type_name_of(obj)
        ));
    }
    let method = if subtract { "subtract" } else { "update" };
    if args.len() > 2 {
        return type_error(&format!(
            "Counter.{method}() takes at most 1 positional argument ({} given)",
            args.len() - 1
        ));
    }
    if let Some(&source) = args.get(1) {
        if source != NONE && !counter_update_counts(obj, source, subtract) {
            return crate::exc::pending_value();
        }
    }
    if !keywords.is_empty() {
        let Some(target) = counter_data(obj) else {
            return crate::exc::pending_value();
        };
        let mark = heap::root_values(&[]);
        let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(keywords.len());
        for (name, value) in keywords {
            let key = value::str_alloc(name.clone());
            heap::push_scoped_roots(&[key, *value]);
            pairs.push((key, *value));
        }
        let merged = counter_merge_mapping(target, &pairs, subtract);
        heap::release_roots(mark);
        if !merged {
            return crate::exc::pending_value();
        }
    }
    NONE
}

/// `Counter.__pos__` / `Counter.__neg__`: build a fresh `Counter` keeping only
/// positive counts (negated for `-`), like CPython's `_keep_positive`.
fn counter_unary(obj: i64, negate: bool) -> i64 {
    let Some(source) = counter_data(obj) else {
        return value::NOT_IMPLEMENTED;
    };
    let mark = heap::root_values(&[]);
    let entries: Vec<(i64, i64)> = value::dict_data(source)
        .map(|data| data.live_entries().collect())
        .unwrap_or_default();
    let live: Vec<i64> = entries
        .iter()
        .flat_map(|&(key, count)| [key, count])
        .collect();
    heap::root_values(&live);
    let result = counter_from_pairs(Vec::new());
    heap::root_values(std::slice::from_ref(&result));
    let Some(target) = counter_data(result) else {
        heap::release_roots(mark);
        return NONE;
    };
    for (key, count) in entries {
        let keep = if negate {
            counter_negative(count)
        } else {
            counter_positive(count)
        };
        let Some(true) = keep else {
            if exc::pending() {
                heap::release_roots(mark);
                return NONE;
            }
            continue;
        };
        let stored = if negate {
            ops::sub(counter_zero(), count)
        } else {
            count
        };
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        let stored_roots = if value::is_heap(stored) {
            Some(heap::root_values(std::slice::from_ref(&stored)))
        } else {
            None
        };
        let _ = counter_insert_target(target, key, stored);
        if let Some(mark_stored) = stored_roots {
            heap::release_roots(mark_stored);
        }
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
    }
    heap::release_roots(mark);
    result
}

/// `Counter.__init__`: clears the counts and applies the optional source.
fn counter_init(args: &[i64]) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("Counter.__init__() missing self");
    };
    let Some(class) = value::instance_class_value(obj) else {
        return type_error("Counter.__init__() requires a Counter instance");
    };
    if !value::is_subclass_of(class, counter_class()) {
        return type_error(&format!(
            "descriptor '__init__' for 'Counter' objects doesn't apply to a '{}' object",
            value::type_name_of(obj)
        ));
    }
    counter_store(obj, Vec::new());
    if let Some(&source) = args.get(1) {
        if source != NONE && !counter_update_counts(obj, source, false) {
            return NONE;
        }
    }
    NONE
}

/// `Counter(iterable_or_mapping=None, /, **kwds)`.
fn counter_new(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let instance = counter_from_pairs(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&instance));
    if let Some(&source) = args.first() {
        if source != NONE && !counter_update_counts(instance, source, false) {
            heap::release_roots(roots);
            return NONE;
        }
    }
    if !keywords.is_empty() {
        let target = counter_data(instance).unwrap_or(NONE);
        let keyword_mark = heap::root_values(&[]);
        let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(keywords.len());
        for (name, value) in keywords {
            let key = value::str_alloc(name.clone());
            heap::push_scoped_roots(&[key, *value]);
            pairs.push((key, *value));
        }
        let merged = target != NONE && counter_merge_mapping(target, &pairs, false);
        heap::release_roots(keyword_mark);
        if !merged {
            heap::release_roots(roots);
            return NONE;
        }
    }
    heap::release_roots(roots);
    instance
}

fn counter_receiver(method: &str, args: &[i64]) -> Result<(i64, i64), i64> {
    let Some(&obj) = args.first() else {
        return Err(type_error(&format!(
            "Counter.{method}() missing required argument 'self'"
        )));
    };
    match counter_data(obj) {
        Some(data) => Ok((obj, data)),
        None => Err(type_error(&format!(
            "descriptor '{method}' for 'Counter' objects doesn't apply to a '{}' object",
            value::type_name_of(obj)
        ))),
    }
}

fn counter_key(args: &[i64], method: &str) -> Result<i64, i64> {
    let Some(&key) = args.get(1) else {
        return Err(type_error(&format!(
            "Counter.{method}() missing required argument 'key'"
        )));
    };
    if let Some(err) = check_hashable(key) {
        return Err(err);
    }
    Ok(key)
}

/// `keys()`/`values()`/`items()` from the counts snapshot.
fn counter_items(args: &[i64], name: &str) -> i64 {
    let Ok((obj, _)) = counter_receiver(name, args) else {
        return crate::exc::pending_value();
    };
    view_list(name, counter_pairs(obj))
}

/// `c + other` / `c - other`: the combined positive counts of two counters.
fn counter_arith(obj: i64, other: i64, op: char) -> i64 {
    let Some(left_data) = counter_data(obj) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(right_data) = counter_data(other) else {
        return value::NOT_IMPLEMENTED;
    };
    let subtract = op == '-';
    let mark = heap::root_values(&[]);
    let left_dict = value::dict_data(left_data);
    let right_dict = value::dict_data(right_data);
    let left: Vec<(i64, i64)> = left_dict
        .map(|data| data.live_entries().collect())
        .unwrap_or_default();
    let right: Vec<(i64, i64)> = right_dict
        .map(|data| data.live_entries().collect())
        .unwrap_or_default();
    let mut live: Vec<i64> = Vec::with_capacity((left.len() + right.len()) * 2);
    for &(key, count) in left.iter().chain(right.iter()) {
        live.push(key);
        live.push(count);
    }
    heap::root_values(&live);
    let result = counter_from_pairs(Vec::new());
    heap::root_values(std::slice::from_ref(&result));
    let Some(result_target) = counter_data(result) else {
        heap::release_roots(mark);
        return NONE;
    };
    let zero = counter_zero();
    for &(key, count) in &left {
        let found = right_dict.and_then(|data| data.get(key));
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        let combined = match (op, found) {
            ('&', None) => continue,
            ('|', None) => count,
            ('&', Some(existing)) => {
                let less = ops::binop(ops::OP_LT, count, existing);
                if exc::pending() {
                    heap::release_roots(mark);
                    return NONE;
                }
                if value::truthy(less) {
                    count
                } else {
                    existing
                }
            }
            ('|', Some(existing)) => {
                let greater = ops::binop(ops::OP_GT, count, existing);
                if exc::pending() {
                    heap::release_roots(mark);
                    return NONE;
                }
                if value::truthy(greater) {
                    count
                } else {
                    existing
                }
            }
            (_, existing) => {
                let existing = existing.unwrap_or(zero);
                if subtract {
                    ops::sub(count, existing)
                } else {
                    ops::add(count, existing)
                }
            }
        };
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        let combined_roots = if value::is_heap(combined) {
            Some(heap::root_values(std::slice::from_ref(&combined)))
        } else {
            None
        };
        if counter_positive(combined) == Some(true) {
            let _ = counter_insert_target(result_target, key, combined);
        }
        if let Some(combined_mark) = combined_roots {
            heap::release_roots(combined_mark);
        }
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
    }
    for &(key, count) in &right {
        if op == '&' {
            continue;
        }
        let in_left = left_dict.and_then(|data| data.get(key)).is_some();
        if exc::pending() {
            heap::release_roots(mark);
            return NONE;
        }
        // `Counter.__or__` keeps keys that only appear in `other`, with their
        // positive counts (the union of both multisets).
        if op == '|' {
            if !in_left {
                match counter_positive(count) {
                    None => {
                        heap::release_roots(mark);
                        return NONE;
                    }
                    Some(true) => {
                        let _ = counter_insert_target(result_target, key, count);
                    }
                    Some(false) => {}
                }
            }
            if exc::pending() {
                heap::release_roots(mark);
                return NONE;
            }
            continue;
        }
        if in_left {
            continue;
        }
        let keep = if subtract {
            counter_negative(count)
        } else {
            counter_positive(count)
        };
        match keep {
            None => {
                heap::release_roots(mark);
                return NONE;
            }
            Some(true) => {
                // `other`'s negative counts turn into positive counts on
                // subtraction.
                let kept = if subtract {
                    let negated = ops::sub(zero, count);
                    if exc::pending() {
                        heap::release_roots(mark);
                        return NONE;
                    }
                    negated
                } else {
                    count
                };
                let _ = counter_insert_target(result_target, key, kept);
                if exc::pending() {
                    heap::release_roots(mark);
                    return NONE;
                }
            }
            Some(false) => {}
        }
    }
    heap::release_roots(mark);
    result
}

/// `c == other`: multiset equality for counters, dict equality otherwise.
fn counter_equals(obj: i64, other: i64) -> i64 {
    let Some(left_data) = counter_data(obj) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left_dict) = value::dict_data(left_data) else {
        return value::NOT_IMPLEMENTED;
    };
    if let Some(right_data) = counter_data(other) {
        let Some(right_dict) = value::dict_data(right_data) else {
            return value::bool_value(false);
        };
        let left: Vec<(i64, i64)> = left_dict.live_entries().collect();
        let right: Vec<(i64, i64)> = right_dict.live_entries().collect();
        let live: Vec<i64> = left
            .iter()
            .chain(right.iter())
            .flat_map(|&(key, count)| [key, count])
            .collect();
        let roots = heap::root_values(&live);
        // A missing key counts as zero, so `Counter({'a': 0}) == Counter()`.
        let mut equal = true;
        for &(key, count) in &left {
            let found = right_dict.get(key);
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
            if let Some(other) = found {
                if !container::equals(count, other) {
                    if exc::pending() {
                        heap::release_roots(roots);
                        return NONE;
                    }
                    equal = false;
                    break;
                }
                if exc::pending() {
                    heap::release_roots(roots);
                    return NONE;
                }
            }
        }
        if equal {
            for &(key, count) in &right {
                let found = left_dict.get(key);
                if exc::pending() {
                    heap::release_roots(roots);
                    return NONE;
                }
                if let Some(other) = found {
                    if !container::equals(count, other) {
                        if exc::pending() {
                            heap::release_roots(roots);
                            return NONE;
                        }
                        equal = false;
                        break;
                    }
                    if exc::pending() {
                        heap::release_roots(roots);
                        return NONE;
                    }
                }
            }
        }
        heap::release_roots(roots);
        return value::bool_value(equal);
    }
    if value::as_dict(other).is_some() || value::as_defaultdict(other).is_some() {
        return value::bool_value(container::equals(left_data, other));
    }
    value::NOT_IMPLEMENTED
}

/// `repr(c)` / `str(c)`: `Counter({element: count, ...})`, like `dict`.
fn counter_repr(obj: i64) -> i64 {
    let pairs = counter_pairs(obj);
    let class_name = value::instance_class_name(obj)
        .unwrap_or("Counter")
        .to_string();
    if pairs.is_empty() {
        return value::str_alloc(format!("{class_name}()"));
    }
    let roots = heap::root_values(
        &pairs
            .iter()
            .flat_map(|&(key, count)| [key, count])
            .collect::<Vec<_>>(),
    );
    let rendered: Vec<String> = pairs
        .iter()
        .map(|&(key, count)| format!("{}: {}", value::repr(key), value::repr(count)))
        .collect();
    heap::release_roots(roots);
    value::str_alloc(format!("{class_name}({{{}}})", rendered.join(", ")))
}

/// `c.most_common(n=None)`: pairs ordered by descending count, ties in
/// insertion order.
fn counter_most_common(args: &[i64]) -> i64 {
    let Ok((obj, _)) = counter_receiver("most_common", args) else {
        return crate::exc::pending_value();
    };
    let requested = args.get(1).copied().unwrap_or(NONE);
    let limit = if requested == NONE {
        None
    } else {
        match value::as_integer(requested) {
            Some(count) => Some(count),
            None => {
                return type_error(&format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(requested)
                ));
            }
        }
    };
    let mark = heap::root_values(&[]);
    let mut pairs = counter_pairs(obj);
    let live: Vec<i64> = pairs
        .iter()
        .flat_map(|&(key, count)| [key, count])
        .collect();
    heap::root_values(&live);
    let mut failure = false;
    pairs.sort_by(|a, b| {
        if failure {
            return Ordering::Equal;
        }
        match counter_count_order(a.1, b.1) {
            Some(order) => order,
            None => {
                failure = true;
                Ordering::Equal
            }
        }
    });
    if failure {
        heap::release_roots(mark);
        return NONE;
    }
    if let Some(limit) = limit {
        if limit <= 0 {
            pairs.clear();
        } else if (limit as usize) < pairs.len() {
            pairs.truncate(limit as usize);
        }
    }
    let result = value::list_new(Vec::new());
    heap::root_values(std::slice::from_ref(&result));
    for (key, count) in pairs {
        let pair = value::tuple_new(vec![key, count]);
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(pair);
            crate::heap::write_barrier_edge(result, pair);
        }
    }
    heap::release_roots(mark);
    result
}

/// `c.elements()`: each element repeated by its positive count.
fn counter_elements(args: &[i64]) -> i64 {
    let Ok((obj, _)) = counter_receiver("elements", args) else {
        return crate::exc::pending_value();
    };
    let mark = heap::root_values(&[]);
    let pairs = counter_pairs(obj);
    let live: Vec<i64> = pairs
        .iter()
        .flat_map(|&(key, count)| [key, count])
        .collect();
    heap::root_values(&live);
    let items = value::list_new(Vec::new());
    heap::root_values(std::slice::from_ref(&items));
    for (key, count) in pairs {
        let Some(repeat) = value::as_integer(count) else {
            heap::release_roots(mark);
            return type_error(&format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(count)
            ));
        };
        for _ in 0..repeat.max(0) {
            if let Some(mut stored) = value::list_items_mut(items) {
                stored.push(key);
                crate::heap::write_barrier_edge(items, key);
            }
        }
    }
    let iterator = iter::iter_new(items);
    heap::release_roots(mark);
    iterator
}

/// `c.total()`: the sum of the counts.
fn counter_total(args: &[i64]) -> i64 {
    let Ok((obj, _)) = counter_receiver("total", args) else {
        return crate::exc::pending_value();
    };
    let mut total = counter_zero();
    for (_, count) in counter_pairs(obj) {
        total = ops::add(total, count);
        if exc::pending() {
            return NONE;
        }
    }
    total
}

extern "C" fn counter_fromkeys_entry(_argv: *const i64) -> i64 {
    counter_method("fromkeys", &[])
}

/// Implements the native `Counter` method bodies.
fn counter_method(name: &str, args: &[i64]) -> i64 {
    match name {
        "fromkeys" => crate::exc::raise_with_message(
            crate::exc::NOT_IMPLEMENTED_ERROR,
            "Counter.fromkeys() is undefined.  Use Counter(iterable) instead.",
        ),
        "__init__" => counter_init(args),
        "__getitem__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let key = match counter_key(args, name) {
                Ok(key) => key,
                Err(err) => return err,
            };
            let pending_before = exc::pending();
            let found = value::dict_data(data).and_then(|data| data.get(key));
            if !pending_before && exc::pending() {
                return NONE;
            }
            found.unwrap_or_else(counter_zero)
        }
        "__missing__" => {
            let Ok((_, _)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            counter_zero()
        }
        "__setitem__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let (Some(&key), Some(&count)) = (args.get(1), args.get(2)) else {
                return type_error("Counter.__setitem__() requires a key and a count");
            };
            if let Some(err) = check_hashable(key) {
                return err;
            }
            let _ = counter_insert_target(data, key, count);
            NONE
        }
        "__delitem__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let key = match counter_key(args, name) {
                Ok(key) => key,
                Err(err) => return err,
            };
            let pending_before = exc::pending();
            let hash = container::key_hash(key);
            if !pending_before && exc::pending() {
                return NONE;
            }
            let Some(mut pairs) = value::dict_pairs_mut(data) else {
                return exc::raise_key_error(key);
            };
            match pairs.remove_hashed(hash, key) {
                Some(_) => NONE,
                None => {
                    if !pending_before && exc::pending() {
                        return NONE;
                    }
                    drop(pairs);
                    exc::raise_key_error(key)
                }
            }
        }
        "__iter__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let keys: Vec<i64> = value::dict_data(data)
                .map(|data| data.live_entries().map(|(key, _)| key).collect())
                .unwrap_or_default();
            let items = value::list_new(keys);
            let roots = heap::root_values(std::slice::from_ref(&items));
            let iterator = iter::iter_new(items);
            heap::release_roots(roots);
            iterator
        }
        "__len__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let length = value::dict_data(data).map_or(0, |data| data.len());
            ops::int_result(length as i64)
        }
        "__contains__" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&key) = args.get(1) else {
                return value::bool_value(false);
            };
            if let Some(err) = check_hashable(key) {
                return err;
            }
            let pending_before = exc::pending();
            let found = value::dict_data(data)
                .and_then(|data| data.get(key))
                .is_some();
            if !pending_before && exc::pending() {
                return NONE;
            }
            value::bool_value(found)
        }
        "__eq__" => {
            let (Some(&obj), Some(&other)) = (args.first(), args.get(1)) else {
                return value::NOT_IMPLEMENTED;
            };
            counter_equals(obj, other)
        }
        "__ne__" => {
            let (Some(&obj), Some(&other)) = (args.first(), args.get(1)) else {
                return value::NOT_IMPLEMENTED;
            };
            let equal = counter_equals(obj, other);
            if exc::pending() || equal == value::NOT_IMPLEMENTED {
                return equal;
            }
            value::bool_value(!value::truthy(equal))
        }
        "__add__" | "__sub__" | "__and__" | "__or__" => {
            let (Some(&obj), Some(&other)) = (args.first(), args.get(1)) else {
                return value::NOT_IMPLEMENTED;
            };
            let op = match name {
                "__sub__" => '-',
                "__and__" => '&',
                "__or__" => '|',
                _ => '+',
            };
            counter_arith(obj, other, op)
        }
        "__pos__" | "__neg__" => {
            let Some(&obj) = args.first() else {
                return type_error("Counter unary operator missing self");
            };
            counter_unary(obj, name == "__neg__")
        }
        "__repr__" | "__str__" => {
            let Ok((obj, _)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            counter_repr(obj)
        }
        "get" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let key = match counter_key(args, name) {
                Ok(key) => key,
                Err(err) => return err,
            };
            let pending_before = exc::pending();
            let found = value::dict_data(data).and_then(|data| data.get(key));
            if !pending_before && exc::pending() {
                return NONE;
            }
            match found {
                Some(count) => count,
                None => args.get(2).copied().unwrap_or(NONE),
            }
        }
        "keys" | "values" | "items" => counter_items(args, name),
        "update" | "subtract" => {
            let Ok((obj, _)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let Some(&source) = args.get(1) else {
                return NONE;
            };
            if source == NONE {
                return NONE;
            }
            if !counter_update_counts(obj, source, name == "subtract") {
                return NONE;
            }
            NONE
        }
        "elements" => counter_elements(args),
        "most_common" => counter_most_common(args),
        "total" => counter_total(args),
        "copy" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let class = value::instance_class_value(args[0]).unwrap_or_else(counter_class);
            let mark = heap::root_values(&[]);
            let pairs: Vec<(i64, i64)> = value::dict_data(data)
                .map(|data| data.live_entries().collect())
                .unwrap_or_default();
            let live: Vec<i64> = pairs
                .iter()
                .flat_map(|&(key, count)| [key, count])
                .collect();
            heap::root_values(&live);
            let result = counter_alloc(class, pairs);
            heap::release_roots(mark);
            result
        }
        "clear" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            if let Some(mut pairs) = value::dict_pairs_mut(data) {
                pairs.clear();
            }
            NONE
        }
        "pop" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let key = match counter_key(args, name) {
                Ok(key) => key,
                Err(err) => return err,
            };
            let pending_before = exc::pending();
            let hash = container::key_hash(key);
            if !pending_before && exc::pending() {
                return NONE;
            }
            let removed = match value::dict_pairs_mut(data) {
                Some(mut pairs) => pairs.remove_hashed(hash, key),
                None => None,
            };
            match removed {
                Some((_, count)) => count,
                None => {
                    if !pending_before && exc::pending() {
                        return NONE;
                    }
                    if args.len() > 2 {
                        args[2]
                    } else {
                        exc::raise_key_error(key)
                    }
                }
            }
        }
        "popitem" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let removed = match value::dict_pairs_mut(data) {
                Some(mut pairs) => pairs.pop_last(),
                None => None,
            };
            let Some((key, count)) = removed else {
                return exc::raise_with_message(KEY_ERROR, "dictionary is empty");
            };
            value::tuple_new(vec![key, count])
        }
        "setdefault" => {
            let Ok((_, data)) = counter_receiver(name, args) else {
                return crate::exc::pending_value();
            };
            let key = match counter_key(args, name) {
                Ok(key) => key,
                Err(err) => return err,
            };
            let pending_before = exc::pending();
            let found = value::dict_data(data).and_then(|data| data.get(key));
            if !pending_before && exc::pending() {
                return NONE;
            }
            if let Some(existing) = found {
                return existing;
            }
            let default = args.get(2).copied().unwrap_or(NONE);
            let _ = counter_insert_target(data, key, default);
            if exc::pending() {
                NONE
            } else {
                default
            }
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'Counter' object has no attribute '{name}'"),
        ),
    }
}

// -------------------------------------------------------------------------
// `collections.namedtuple`
// -------------------------------------------------------------------------

/// Python keywords that cannot name a namedtuple field.
const NAMEDTUPLE_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Whether `name` is a valid Python identifier in the ASCII/Unicode sense the
/// compiler accepts for class and field names.
fn is_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if first != '_' && !first.is_alphabetic() {
        return false;
    }
    characters.all(|character| character == '_' || character.is_alphanumeric())
}

fn is_keyword(name: &str) -> bool {
    NAMEDTUPLE_KEYWORDS.contains(&name)
}

/// Keeps `value` alive while the class under construction owns nothing yet.
///
/// The caller releases every root registered since its own marker once the
/// class exists. A no-op outside the runtime (no collector can run then).
fn keep(live: &mut Vec<i64>, value: i64) -> i64 {
    live.push(value);
    heap::root_values(std::slice::from_ref(&value));
    value
}

/// `_fields` of a namedtuple class, as the live string objects.
fn field_name_values(class: i64) -> Vec<i64> {
    match value::class_lookup(class, "_fields") {
        Some(value::ClassEntry::Attr(fields)) => value::as_tuple(fields)
            .map(|items| items.to_vec())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `_fields` of a namedtuple class, in declaration order.
fn field_names(class: i64) -> Vec<String> {
    field_name_values(class)
        .iter()
        .filter_map(|&name| value::as_str(name).map(str::to_string))
        .collect()
}

/// The tuple payload holding a namedtuple instance's field values, in field
/// order. Built by `namedtuple_new`; absent only for an instance whose
/// `__new__` never reached the generated constructor.
fn payload_values(instance: i64) -> Option<&'static [i64]> {
    value::as_tuple(value::container_payload(instance)?)
}

/// Field values of a namedtuple instance in field order.
///
/// Reads the tuple payload directly. Reconstructing the values from the
/// per-field attributes made every `__len__`, index, slice, iteration and
/// `untokenize` walk O(fields) attribute lookups; the payload is the same
/// data in the same order and is what CPython's tuple subclass stores.
fn field_values(instance: i64) -> Vec<i64> {
    if let Some(values) = payload_values(instance) {
        return values.to_vec();
    }
    let Some(state) = value::as_instance(instance) else {
        return Vec::new();
    };
    field_names(state.class)
        .iter()
        .map(|name| value::instance_attr(instance, name).unwrap_or(NONE))
        .collect()
}

/// Whether `v` is an instance of a `collections.namedtuple` class.
///
/// The `_fields` class attribute is what distinguishes these classes from
/// `typing.NamedTuple` instances (which expose field values but no `_fields`).
pub(crate) fn is_namedtuple_instance(v: i64) -> bool {
    let Some(state) = value::as_instance(v) else {
        return false;
    };
    matches!(
        value::class_lookup(state.class, "_fields"),
        Some(value::ClassEntry::Attr(_))
    )
}

/// Values of a tuple or a namedtuple instance, for equality comparison.
fn sequence_values(v: i64) -> Option<Vec<i64>> {
    if is_namedtuple_instance(v) {
        return Some(field_values(v));
    }
    value::as_tuple(v).map(|items| items.to_vec())
}

/// Native method value with a fixed argument count.
fn native_method(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

/// The shared field-descriptor class: a `_tuplegetter`-shaped value whose
/// `__get__` returns the stored attribute.
///
/// Its instances are plain class instances so `_Instruction.opname.__doc__ =
/// ...` (a documented idiom in `dis`) can assign to the descriptor, exactly
/// like CPython's tuple getter objects.
fn field_descriptor_class() -> i64 {
    if let Some(class) = globals::registry_get("collections._tuplegetter") {
        return class;
    }
    let get = value::function_new(
        field_descriptor_get as *const () as usize,
        3,
        "__get__".to_string(),
    );
    let mark = heap::root_values(&[get]);
    let class = value::class_new(
        "_tuplegetter".to_string(),
        NONE,
        vec![("__get__".to_string(), get)],
    );
    heap::release_roots(mark);
    globals::registry_set("collections._tuplegetter", class);
    class
}

/// `descriptor.__get__(instance, owner)`: instance access reads the stored
/// field, class access returns the descriptor itself.
extern "C" fn field_descriptor_get(argv: *const i64) -> i64 {
    // SAFETY: the descriptor call ABI passes three readable slots.
    let descriptor = unsafe { *argv };
    let instance = unsafe { *argv.add(1) };
    if instance == NONE {
        return descriptor;
    }
    // Field values live in the instance's tuple payload; the descriptor index
    // is fixed when the namedtuple class is built, so a field read is one
    // payload lookup instead of a name-keyed instance attribute lookup.
    if let Some(index) = value::instance_attr(descriptor, "_index").and_then(value::as_integer) {
        if let Some(values) = payload_values(instance) {
            if let Ok(position) = usize::try_from(index) {
                if let Some(&field) = values.get(position) {
                    return field;
                }
            }
        }
    }
    let Some(name) = value::instance_attr(descriptor, "_name").and_then(value::as_str) else {
        return NONE;
    };
    value::instance_attr(instance, name).unwrap_or(NONE)
}

/// `namedtuple(typename, field_names, *, rename=False, defaults=None,
/// module=None)`.
fn namedtuple(args: &[i64]) -> i64 {
    let mark = heap::root_values(&[]);
    let mut live: Vec<i64> = Vec::new();
    let result = build_namedtuple(args, &mut live);
    heap::release_roots(mark);
    result
}

fn build_namedtuple(args: &[i64], live: &mut Vec<i64>) -> i64 {
    let Some(typename_value) = args.first().copied() else {
        return type_error("namedtuple() missing required argument 'typename'");
    };
    let Some(typename) = value::as_str(typename_value) else {
        return type_error("namedtuple() argument 1 must be a string");
    };
    let typename = typename.to_string();
    if !is_identifier(&typename) {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("Type names and field names must be valid identifiers: '{typename}'"),
        );
    }
    let Some(field_arg) = args.get(1).copied() else {
        return type_error("namedtuple() missing required argument 'field_names'");
    };
    let mut names: Vec<String> = if let Some(text) = value::as_str(field_arg) {
        text.replace(',', " ")
            .split_whitespace()
            .map(str::to_string)
            .collect()
    } else if let Some(items) = value::as_list(field_arg) {
        match string_list(items) {
            Ok(names) => names,
            Err(err) => return err,
        }
    } else if let Some(items) = value::as_tuple(field_arg) {
        match string_list(items) {
            Ok(names) => names,
            Err(err) => return err,
        }
    } else {
        return type_error(&format!(
            "'{}' object is not iterable",
            value::type_name(field_arg)
        ));
    };
    if names.is_empty() && value::as_str(field_arg).is_some_and(|text| !text.trim().is_empty()) {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "Type names and field names must be valid identifiers: '{}'",
                value::as_str(field_arg).unwrap_or("")
            ),
        );
    }

    let rename = args
        .get(2)
        .copied()
        .is_some_and(|arg| arg != NONE && value::truthy(arg));
    let mut seen: HashSet<String> = HashSet::with_capacity(names.len());
    for (index, name) in names.iter_mut().enumerate() {
        let valid = is_identifier(name) && !is_keyword(name) && !name.starts_with('_');
        if rename {
            if !valid || !seen.insert(name.clone()) {
                *name = format!("_{index}");
            }
            seen.insert(name.clone());
            continue;
        }
        if !is_identifier(name) || is_keyword(name) {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!("Type names and field names must be valid identifiers: '{name}'"),
            );
        }
        if name.starts_with('_') {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!("Field names cannot start with an underscore: '{name}'"),
            );
        }
        if !seen.insert(name.clone()) {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!("Encountered duplicate field name: '{name}'"),
            );
        }
    }

    let mut default_values: Vec<i64> = Vec::new();
    let defaults_arg = args.get(3).copied().unwrap_or(NONE);
    if defaults_arg != NONE {
        match crate::core::builtins::star_sequence(defaults_arg) {
            Ok(values) => default_values = values,
            Err(err) => return err,
        }
    }
    if default_values.len() > names.len() {
        return type_error("Got more default values than field names");
    }

    // `_fields`: the ordered field-name tuple, shared with the descriptors and
    // `_asdict` so its string objects are the only name allocations.
    let mut field_items: Vec<i64> = Vec::with_capacity(names.len());
    for name in &names {
        field_items.push(keep(live, value::str_alloc(name.clone())));
    }
    let fields_tuple = keep(live, value::tuple_new(field_items.clone()));

    let descriptor_class = keep(live, field_descriptor_class());
    let mut attrs: Vec<(String, i64)> = Vec::with_capacity(names.len() + 4);
    attrs.push(("_fields".to_string(), fields_tuple));
    attrs.push(("__match_args__".to_string(), fields_tuple));
    for (index, (name, &name_value)) in names.iter().zip(field_items.iter()).enumerate() {
        let descriptor = keep(live, value::instance_new(descriptor_class));
        value::instance_setattr(descriptor, "_name".to_string(), name_value);
        value::instance_setattr(
            descriptor,
            "_index".to_string(),
            crate::core::ops::int_result(index as i64),
        );
        let doc = keep(
            live,
            value::str_alloc(format!("Alias for field number {index}")),
        );
        value::instance_setattr(descriptor, "__doc__".to_string(), doc);
        attrs.push((name.clone(), descriptor));
    }
    let default_pairs: Vec<(i64, i64)> = field_items[names.len() - default_values.len()..]
        .iter()
        .copied()
        .zip(default_values.iter().copied())
        .collect();
    attrs.push((
        "_field_defaults".to_string(),
        keep(live, value::dict_new(default_pairs)),
    ));

    let mut signature: Vec<ParamMeta> = Vec::with_capacity(names.len() + 1);
    signature.push(ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    });
    let default_start = names.len() - default_values.len();
    for (index, name) in names.iter().enumerate() {
        signature.push(ParamMeta {
            name: name.clone(),
            kind: ParamKind::Positional,
            default: (index >= default_start).then(|| default_values[index - default_start]),
        });
    }
    // `__new__` carries the same field signature with the class slot named
    // `cls`. CPython defines it as a static method, so an explicit
    // `super().__new__(cls, ...)` passes the class itself and no receiver is
    // bound twice.
    let mut new_signature: Vec<ParamMeta> = signature
        .iter()
        .map(|param| ParamMeta {
            name: param.name.clone(),
            kind: param.kind,
            default: param.default,
        })
        .collect();
    new_signature[0].name = "cls".to_string();
    // CPython's namedtuple defines `__new__` and no `__init__`; the
    // inheritance chain's `object.__init__` tolerates the constructor
    // arguments because the class overrides `__new__`. Keeping a field
    // `__init__` would reject keyword-only extensions a subclass accepts in
    // its own `__new__` (`doctest.TestResults(..., skipped=...)`).
    let new = keep(
        live,
        value::native_function_new("collections", "_namedtuple_new", usize::MAX),
    );
    value::function_set_signature(new, new_signature);
    value::function_set_full_entry(new, namedtuple_new_entry as *const () as usize);

    let mut methods: Vec<(String, i64, MethodKind)> = vec![
        ("__new__".to_string(), new, MethodKind::Staticmethod),
        (
            "__iter__".to_string(),
            keep(live, native_method(namedtuple_iter, 1, "__iter__")),
            MethodKind::Normal,
        ),
        (
            "__len__".to_string(),
            keep(live, native_method(namedtuple_len, 1, "__len__")),
            MethodKind::Normal,
        ),
        (
            "__getitem__".to_string(),
            keep(live, native_method(namedtuple_getitem, 2, "__getitem__")),
            MethodKind::Normal,
        ),
        // No `__str__` entry, like CPython's namedtuple: `str()` resolves the
        // inherited `object.__str__`, which delegates to this `__repr__`
        // (see `value::to_string`'s object-slot handling).
        (
            "__repr__".to_string(),
            keep(live, native_method(namedtuple_repr, 1, "__repr__")),
            MethodKind::Normal,
        ),
        (
            "__eq__".to_string(),
            keep(live, native_method(namedtuple_eq, 2, "__eq__")),
            MethodKind::Normal,
        ),
        (
            "_asdict".to_string(),
            keep(live, native_method(namedtuple_asdict, 1, "_asdict")),
            MethodKind::Normal,
        ),
    ];

    let make = keep(
        live,
        value::native_function_new("collections", "_namedtuple_make", usize::MAX),
    );
    value::function_set_signature(
        make,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(make, namedtuple_make as *const () as usize);
    methods.push(("_make".to_string(), make, MethodKind::Classmethod));

    let replace = keep(
        live,
        value::native_function_new("collections", "_namedtuple_replace", usize::MAX),
    );
    value::function_set_signature(
        replace,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(replace, namedtuple_replace as *const () as usize);
    methods.push(("_replace".to_string(), replace, MethodKind::Normal));
    // CPython 3.13+ exposes the same callable as `__replace__` so
    // `copy.replace()` and `dataclasses.replace()` can rebuild the record.
    methods.push(("__replace__".to_string(), replace, MethodKind::Normal));

    let tuple_class = value::type_class(value::tuple_new(Vec::new()));
    value::class_new_full(typename, tuple_class, methods, attrs)
}

/// Installs the generated record methods on a class-form `typing.NamedTuple`
/// (a frontend-synthesized class that already carries `_fields`).
fn install_namedtuple(args: &[i64]) -> i64 {
    let Some(&class) = args.first() else {
        return NONE;
    };
    if value::as_class(class).is_none() || value::class_lookup(class, "_fields").is_none() {
        return class;
    }
    let install = crate::modules::dataclasses::install_class_method;
    if value::class_own_lookup(class, "__new__").is_none() {
        install_class_form_new(class);
    }
    if value::class_own_lookup(class, "__repr__").is_none() {
        let function = native_method(namedtuple_repr, 1, "__repr__");
        heap::push_scoped_root(function);
        install(class, "__repr__", function, MethodKind::Normal);
    }
    if value::class_own_lookup(class, "__eq__").is_none() {
        let function = native_method(namedtuple_eq, 2, "__eq__");
        heap::push_scoped_root(function);
        install(class, "__eq__", function, MethodKind::Normal);
    }
    let sequence: [(&str, extern "C" fn(*const i64) -> i64, usize); 3] = [
        ("__iter__", namedtuple_iter, 1),
        ("__len__", namedtuple_len, 1),
        ("__getitem__", namedtuple_getitem, 2),
    ];
    for (name, entry, arity) in sequence {
        if value::class_own_lookup(class, name).is_none() {
            let function = native_method(entry, arity, name);
            heap::push_scoped_root(function);
            install(class, name, function, MethodKind::Normal);
        }
    }
    if value::class_own_lookup(class, "_asdict").is_none() {
        let function = native_method(namedtuple_asdict, 1, "_asdict");
        heap::push_scoped_root(function);
        install(class, "_asdict", function, MethodKind::Normal);
    }
    if value::class_own_lookup(class, "_make").is_none() {
        let make = value::native_function_new("collections", "_namedtuple_make", usize::MAX);
        heap::push_scoped_root(make);
        value::function_set_signature(
            make,
            vec![
                ParamMeta {
                    name: "cls".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                ParamMeta {
                    name: "iterable".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(make, namedtuple_make as *const () as usize);
        install(class, "_make", make, MethodKind::Classmethod);
    }
    if value::class_own_lookup(class, "_replace").is_none() {
        let replace = value::native_function_new("collections", "_namedtuple_replace", usize::MAX);
        heap::push_scoped_root(replace);
        value::function_set_signature(
            replace,
            vec![
                ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: Some(NONE),
                },
            ],
        );
        value::function_set_full_entry(replace, namedtuple_replace as *const () as usize);
        install(class, "_replace", replace, MethodKind::Normal);
        if value::class_own_lookup(class, "__replace__").is_none() {
            install(class, "__replace__", replace, MethodKind::Normal);
        }
    }
    class
}

/// Field-name list from a list/tuple argument; every element must be a string.
fn string_list(items: &[i64]) -> Result<Vec<String>, i64> {
    let mut names = Vec::with_capacity(items.len());
    for &item in items {
        let Some(name) = value::as_str(item) else {
            return Err(type_error("Field names must be strings"));
        };
        names.push(name.to_string());
    }
    Ok(names)
}

/// `namedtuple.__init__`: stores each bound positional slot as a field
/// attribute. The binder has already filled defaults, so every slot exists.
/// `namedtuple.__new__`: allocates an instance of the class the caller passes
/// and stores each field slot. CPython's generated tuples define this as a
/// static method, so subclasses reach it through `super().__new__(cls, ...)`
/// without a second receiver binding.
extern "C" fn namedtuple_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the dispatcher validated at least one slot.
    let class = unsafe { *argv };
    if value::as_class(class).is_none() {
        return type_error("__new__() argument 'cls' must be a class");
    }
    // The field count comes from the `_fields` tuple itself; converting each
    // name to an owned `String` here was pure overhead on the per-token path.
    // Field access goes through the `_tuplegetter` descriptors, which read the
    // payload, so the values are no longer duplicated into instance
    // attributes.
    let count = field_name_values(class).len();
    // SAFETY: the binder filled one slot per field after the class.
    tuple_record_new(class, unsafe {
        std::slice::from_raw_parts(argv.add(1), count)
    })
}

/// `__new__` of a class-form `typing.NamedTuple`: like [`namedtuple_new_entry`],
/// but these records keep their fields as instance attributes.
extern "C" fn class_form_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the dispatcher validated at least one slot.
    let class = unsafe { *argv };
    if value::as_class(class).is_none() {
        return type_error("__new__() argument 'cls' must be a class");
    }
    let count = field_name_values(class).len();
    // SAFETY: the binder filled one slot per field after the class.
    class_form_new(class, unsafe {
        std::slice::from_raw_parts(argv.add(1), count)
    })
}

fn class_form_new(class: i64, values: &[i64]) -> i64 {
    let instance = value::instance_new(class);
    let roots = heap::root_values(std::slice::from_ref(&instance));
    for (name, &field) in field_names(class).into_iter().zip(values) {
        value::instance_setattr(instance, name, field);
    }
    heap::release_roots(roots);
    instance
}

/// `tuple.__new__(cls, values)` for `_make` and `_replace`: CPython fills the
/// record there without running a `__new__` or `__init__` of the subclass.
/// `values` must be rooted.
fn record_new(class: i64, values: &[i64]) -> i64 {
    let tuple_record = value::as_class(class).is_some_and(|state| {
        state
            .mro
            .iter()
            .any(|&base| value::native_builtin_class_name(base) == Some("tuple"))
    });
    if tuple_record {
        tuple_record_new(class, values)
    } else {
        class_form_new(class, values)
    }
}

fn tuple_record_new(class: i64, values: &[i64]) -> i64 {
    let payload = value::tuple_new(values.to_vec());
    let roots = heap::root_values(std::slice::from_ref(&payload));
    let instance = value::instance_new(class);
    value::instance_set_container_payload(instance, payload);
    heap::release_roots(roots);
    instance
}

/// Turns the synthesized field `__init__` into CPython's `__new__`, which a
/// subclass reaches through `super().__new__(cls, ...)`. With an `__init__`
/// left behind, such a subclass would also have to accept every field there.
fn install_class_form_new(class: i64) {
    let Some(value::ClassEntry::Method(_, init)) = value::class_own_lookup(class, "__init__")
    else {
        return;
    };
    let mut signature: Vec<ParamMeta> = value::function_signature(init)
        .iter()
        .map(|param| ParamMeta {
            name: param.name.clone(),
            kind: param.kind,
            default: param.default,
        })
        .collect();
    let Some(receiver) = signature.first_mut() else {
        return;
    };
    receiver.name = "cls".to_string();
    let new = value::native_function_new("collections", "_namedtuple_class_new", usize::MAX);
    heap::push_scoped_root(new);
    value::function_set_signature(new, signature);
    value::function_set_full_entry(new, class_form_new_entry as *const () as usize);
    crate::modules::dataclasses::install_class_method(
        class,
        "__new__",
        new,
        MethodKind::Staticmethod,
    );
    value::class_delete_attr(class, "__init__");
}

/// `x.__iter__()`: iterates the field values in declaration order.
extern "C" fn namedtuple_iter(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver in the first slot.
    let instance = unsafe { *argv };
    if let Some(payload) = value::container_payload(instance) {
        return iter::iter_new(payload);
    }
    iter::iter_new(value::list_new(field_values(instance)))
}

/// `len(x)`: the number of fields.
extern "C" fn namedtuple_len(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver in the first slot.
    let instance = unsafe { *argv };
    let len = payload_values(instance)
        .map(|values| values.len())
        .unwrap_or_else(|| field_values(instance).len());
    value::encode_int(len as i64).unwrap_or(NONE)
}

/// `x[index]`: positional field access with Python's negative indices.
///
/// CPython's namedtuple is a real tuple subclass, so a slice returns a plain
/// tuple of the selected fields; reuse the core slice/subscript logic on the
/// payload tuple directly.
extern "C" fn namedtuple_getitem(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver and the index.
    let instance = unsafe { *argv };
    let index = unsafe { *argv.add(1) };
    if let Some((start, stop, step)) = slice_value_bounds(index) {
        let tuple = match value::container_payload(instance) {
            Some(payload) => payload,
            None => value::tuple_new(field_values(instance)),
        };
        let roots = heap::root_values(&[tuple]);
        let sliced = container::slice(tuple, start, stop, step);
        heap::release_roots(roots);
        return sliced;
    }
    let Some(raw) = value::as_integer(index) else {
        return type_error(&format!(
            "sequence indices must be integers or slices, not {}",
            value::type_name(index)
        ));
    };
    // Index straight into the payload slice; copying the fields into a `Vec`
    // here made every `tok[i]` in `untokenize` allocate.
    if let Some(values) = payload_values(instance) {
        let len = values.len() as i64;
        let position = if raw < 0 { raw + len } else { raw };
        if position < 0 || position >= len {
            return exc::raise_with_message(INDEX_ERROR, "tuple index out of range");
        }
        return values[position as usize];
    }
    let values = field_values(instance);
    let len = values.len() as i64;
    let position = if raw < 0 { raw + len } else { raw };
    if position < 0 || position >= len {
        return exc::raise_with_message(INDEX_ERROR, "tuple index out of range");
    }
    values[position as usize]
}

/// `repr(x)`: `Name(field=value, ...)`, like a tuple subclass.
extern "C" fn namedtuple_repr(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver in the first slot.
    let instance = unsafe { *argv };
    let Some(class) = value::instance_class_value(instance) else {
        return NONE;
    };
    let name = value::class_display_name(class).unwrap_or("namedtuple");
    let names = field_names(class);
    let values = field_values(instance);
    let mut out = String::with_capacity(name.len() + 2 + names.len() * 12);
    out.push_str(name);
    out.push('(');
    for (index, (field, value)) in names.iter().zip(values.iter()).enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(field);
        out.push('=');
        out.push_str(&value::repr(*value));
    }
    out.push(')');
    value::str_alloc(out)
}

/// `x == y`: compares field values against another namedtuple of the same
/// shape or a plain tuple, like a tuple subclass.
extern "C" fn namedtuple_eq(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver and the other operand.
    let instance = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    let Some(left) = sequence_values(instance) else {
        return FALSE;
    };
    let Some(right) = sequence_values(other) else {
        return FALSE;
    };
    if left.len() != right.len() {
        return FALSE;
    }
    value::bool_value(
        left.iter()
            .zip(right.iter())
            .all(|(&a, &b)| container::equals(a, b)),
    )
}

/// `x._asdict()`: the field values as a `dict` in declaration order.
pub(crate) extern "C" fn namedtuple_asdict(argv: *const i64) -> i64 {
    // SAFETY: the method ABI passes the receiver in the first slot.
    let instance = unsafe { *argv };
    let Some(class) = value::instance_class_value(instance) else {
        return NONE;
    };
    let keys = field_name_values(class);
    let values = field_values(instance);
    value::dict_new(keys.into_iter().zip(values).collect())
}

/// `C._make(iterable)`: constructs an instance from an iterable of values.
pub(crate) extern "C" fn namedtuple_make(argv: *const i64) -> i64 {
    // SAFETY: the classmethod binder passes the class and the iterable.
    let class = unsafe { *argv };
    let iterable = unsafe { *argv.add(1) };
    let expected = field_name_values(class).len();
    // `_make` is called once per token by `tokenize`; a tuple argument needs no
    // copy, so forward its storage straight to the constructor.
    if let Some(items) = value::as_tuple(iterable) {
        if items.len() != expected {
            return type_error(&format!(
                "Expected {expected} arguments, got {}",
                items.len()
            ));
        }
        let roots = heap::root_values(std::slice::from_ref(&iterable));
        let result = record_new(class, items);
        heap::release_roots(roots);
        return result;
    }
    let items = match crate::core::builtins::star_sequence(iterable) {
        Ok(items) => items,
        Err(err) => return err,
    };
    if items.len() != expected {
        return type_error(&format!(
            "Expected {expected} arguments, got {}",
            items.len()
        ));
    }
    let roots = heap::root_values(&items);
    let result = record_new(class, &items);
    heap::release_roots(roots);
    result
}

/// `x._replace(**changes)`: a copy with the named fields replaced.
pub(crate) extern "C" fn namedtuple_replace(argv: *const i64) -> i64 {
    // SAFETY: the keyword binder passes the receiver and the `**kwargs` dict.
    let instance = unsafe { *argv };
    let changes = unsafe { *argv.add(1) };
    let Some(class) = value::instance_class_value(instance) else {
        return NONE;
    };
    let names = field_names(class);
    let mut values = field_values(instance);
    let Some(pairs) = value::as_dict(changes) else {
        return NONE;
    };
    let mut unexpected: Vec<String> = Vec::new();
    for &(key, item) in pairs {
        let Some(name) = value::as_str(key) else {
            return type_error("Field names must be strings");
        };
        match names.iter().position(|field| field == name) {
            Some(index) => values[index] = item,
            None => unexpected.push(name.to_string()),
        }
    }
    if !unexpected.is_empty() {
        let rendered: Vec<String> = unexpected.iter().map(|name| format!("'{name}'")).collect();
        return type_error(&format!(
            "Got unexpected field names: [{}]",
            rendered.join(", ")
        ));
    }
    let roots = heap::root_values(&values);
    let result = record_new(class, &values);
    heap::release_roots(roots);
    result
}

// -------------------------------------------------------------------------
// `collections.deque`
// -------------------------------------------------------------------------

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};

/// Native payload of a `collections.deque`. The leading dead slots
/// `items[..head]` are ignored; `items[head..]` holds the logical deque in
/// order. `maxlen` is either `NONE` or a tagged integer; `version` is the
/// monotonic mutation counter exposed to tracked iterators.
pub(crate) struct DequeState {
    pub(crate) items: Vec<i64>,
    pub(crate) head: usize,
    pub(crate) maxlen: i64,
    pub(crate) version: u64,
}

impl DequeState {
    pub(crate) fn live_len(&self) -> usize {
        self.items.len().saturating_sub(self.head)
    }

    pub(crate) fn live_items(&self) -> &[i64] {
        if self.head >= self.items.len() {
            &[]
        } else {
            &self.items[self.head..]
        }
    }
}

/// Hidden instance attribute holding the deque state object. The leading NUL
/// keeps the name out of every identifier a program can write.
const DEQUE_STATE_ATTR: &str = "\u{0}deque_state";

/// Fast cached `collections.deque` class pointer, keyed by heap generation.
/// The class is only reused while no collection could have reallocated it.
static DEQUE_CLASS_GEN: AtomicU64 = AtomicU64::new(u64::MAX);
static DEQUE_CLASS_PTR: AtomicI64 = AtomicI64::new(0);
/// Per-epoch validation mask for the native deque method table.
static DEQUE_VALID_EPOCH: AtomicU64 = AtomicU64::new(u64::MAX);
static DEQUE_VALID_MASK: AtomicU64 = AtomicU64::new(0);

/// Per-thread cache of an exact deque instance's hidden state handle. The
/// cache entry is invalidated by the heap generation, the class epoch (which
/// also advances on every collection, so a freed address cannot alias a new
/// object), and the instance's attribute version (reserved attributes are
/// stored in the same table, so `setattr`/`delattr` still bump it).
#[derive(Clone, Copy)]
struct DequeStateCache {
    valid: bool,
    generation: u64,
    class_epoch: u64,
    attr_version: u64,
    obj: i64,
    present: bool,
    handle: i64,
}

const DEQUE_STATE_CACHE_EMPTY: DequeStateCache = DequeStateCache {
    valid: false,
    generation: u64::MAX,
    class_epoch: u64::MAX,
    attr_version: u64::MAX,
    obj: 0,
    present: false,
    handle: NONE,
};

thread_local! {
    static DEQUE_STATE_CACHE: std::cell::Cell<DequeStateCache> =
        const { std::cell::Cell::new(DEQUE_STATE_CACHE_EMPTY) };
}

/// Per-thread cache of the exact deque class and its validated method mask.
/// Both entries are keyed by the heap generation and class epoch, which advance
/// on every heap reset, collection and class mutation, so a stale class
/// pointer or mask can never survive a mutation.
#[derive(Clone, Copy)]
struct DequeMetaCache {
    generation: u64,
    class: i64,
    mask_epoch: u64,
    mask: u64,
}

const DEQUE_META_CACHE_EMPTY: DequeMetaCache = DequeMetaCache {
    generation: u64::MAX,
    class: 0,
    mask_epoch: u64::MAX,
    mask: 0,
};

thread_local! {
    static DEQUE_META_CACHE: std::cell::Cell<DequeMetaCache> =
        const { std::cell::Cell::new(DEQUE_META_CACHE_EMPTY) };
}

fn deque_state_handle_exact_at(
    attrs: &value::Attributes,
    obj: i64,
    generation: u64,
    epoch: u64,
) -> Option<i64> {
    let version = attrs.generation();
    let cached = DEQUE_STATE_CACHE.with(std::cell::Cell::get);
    if cached.valid
        && cached.obj == obj
        && cached.generation == generation
        && cached.class_epoch == epoch
        && cached.attr_version == version
    {
        return cached.present.then_some(cached.handle);
    }
    let handle = attrs.get(DEQUE_STATE_ATTR);
    if value::class_epoch() == epoch
        && heap::generation() == generation
        && attrs.generation() == version
    {
        DEQUE_STATE_CACHE.with(|cell| {
            cell.set(DequeStateCache {
                valid: true,
                generation,
                class_epoch: epoch,
                attr_version: version,
                obj,
                present: handle.is_some(),
                handle: handle.unwrap_or(NONE),
            })
        });
    }
    handle
}

fn deque_state_handle_exact(attrs: &value::Attributes, obj: i64) -> Option<i64> {
    deque_state_handle_exact_at(attrs, obj, heap::generation(), value::class_epoch())
}

fn deque_state_handle(obj: i64) -> Option<i64> {
    let Some(instance) = value::as_instance(obj) else {
        return value::instance_attr(obj, DEQUE_STATE_ATTR);
    };
    if deque_cached_class() == Some(instance.class) {
        return deque_state_handle_exact(&instance.attrs, obj);
    }
    instance.attrs.get(DEQUE_STATE_ATTR)
}

/// Hidden-state lookup using an already-validated exact deque instance frame,
/// avoiding a repeated `as_instance`/class-cache probe on the hot path.
fn deque_state_handle_known(
    obj: i64,
    exact_instance: Option<&'static value::InstanceState>,
) -> Option<i64> {
    match exact_instance {
        Some(instance) => deque_state_handle_exact(&instance.attrs, obj),
        None => deque_state_handle(obj),
    }
}

fn deque_state_items(handle: i64) -> Vec<i64> {
    value::deque_state_mut(handle)
        .map(|state| state.live_items().to_vec())
        .unwrap_or_default()
}

fn deque_state_maxlen(handle: i64) -> i64 {
    value::deque_state_mut(handle)
        .map(|state| state.maxlen)
        .unwrap_or(NONE)
}

fn deque_state_len(handle: i64) -> usize {
    value::deque_state_mut(handle)
        .map(|state| state.live_len())
        .unwrap_or(0)
}

fn deque_state_version(handle: i64) -> usize {
    value::deque_state_mut(handle)
        .map(|state| usize::try_from(state.version).unwrap_or(usize::MAX))
        .unwrap_or(0)
}

fn deque_state_snapshot(handle: i64) -> (Vec<i64>, i64, usize) {
    match value::deque_state_mut(handle) {
        Some(state) => (
            state.live_items().to_vec(),
            state.maxlen,
            usize::try_from(state.version).unwrap_or(usize::MAX),
        ),
        None => (Vec::new(), NONE, 0),
    }
}

/// Creates the hidden state attribute for `obj` without looking it up. The
/// caller has already resolved that the attribute is missing when it needs a
/// single-lookup operation; `incoming` values stay rooted across allocation.
fn deque_create_state_unchecked(obj: i64, incoming: &[i64]) -> Option<i64> {
    let mut root_values = Vec::with_capacity(incoming.len() + 1);
    root_values.push(obj);
    root_values.extend_from_slice(incoming);
    let roots = heap::root_values(&root_values);
    let state = value::deque_state_new(DequeState {
        items: Vec::new(),
        head: 0,
        maxlen: NONE,
        version: 0,
    });
    heap::push_scoped_root(state);
    value::instance_setattr_str(obj, DEQUE_STATE_ATTR, state);
    heap::release_roots(roots);
    Some(state)
}

fn deque_create_state(obj: i64, incoming: &[i64]) -> Option<i64> {
    if !deque_instance(obj) {
        return None;
    }
    deque_create_state_unchecked(obj, incoming)
}

fn deque_ensure_state(obj: i64) -> Option<i64> {
    let Some(instance) = value::as_instance(obj) else {
        // Preserve the instance-attribute path for non-ordinary instance-like
        // values (for example an exception instance that still subclasses a
        // deque class).
        if !deque_instance(obj) {
            return None;
        }
        if let Some(state) = value::instance_attr(obj, DEQUE_STATE_ATTR) {
            return Some(state);
        }
        return deque_create_state(obj, &[]);
    };
    let class = deque_cached_class()?;
    if instance.class == class {
        if let Some(state) = deque_state_handle_exact(&instance.attrs, obj) {
            return Some(state);
        }
        return deque_create_state(obj, &[]);
    }
    if !value::is_subclass_of(instance.class, class) {
        return None;
    }
    if let Some(state) = instance.attrs.get(DEQUE_STATE_ATTR) {
        return Some(state);
    }
    deque_create_state(obj, &[])
}

#[cfg(test)]
fn deque_items(obj: i64) -> Vec<i64> {
    match deque_state_handle(obj) {
        Some(handle) => deque_state_items(handle),
        None => Vec::new(),
    }
}

#[cfg(test)]
fn deque_len(obj: i64) -> usize {
    match deque_state_handle(obj) {
        Some(handle) => deque_state_len(handle),
        None => 0,
    }
}

#[cfg(test)]
fn deque_maxlen(obj: i64) -> i64 {
    deque_maxlen_attr(obj)
}

/// Public `maxlen` getter reading the native payload state.
pub(crate) fn deque_maxlen_attr(obj: i64) -> i64 {
    match deque_state_handle(obj) {
        Some(handle) => deque_state_maxlen(handle),
        None => NONE,
    }
}

/// Raises CPython's read-only `maxlen` error for every deque instance.
pub(crate) fn deque_maxlen_readonly() -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        "attribute 'maxlen' of 'collections.deque' objects is not writable",
    )
}

/// Mutation version of a deque, read by the tracked deque iterators in
/// `core::iter`. A missing state reads as zero, matching a fresh deque.
pub(crate) fn deque_iter_version(obj: i64) -> usize {
    match deque_state_handle(obj) {
        Some(handle) => deque_state_version(handle),
        None => 0,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DequeIterStep {
    Item(i64),
    Done,
    Mutated,
}

/// One deque-iterator step with a single state lookup. The state version and
/// the requested item are read under the same graph guard.
pub(crate) fn deque_iter_step(
    obj: i64,
    index: usize,
    reversed: bool,
    expected_version: usize,
) -> DequeIterStep {
    let Some(handle) = deque_state_handle(obj) else {
        return if expected_version == 0 {
            DequeIterStep::Done
        } else {
            DequeIterStep::Mutated
        };
    };
    let Some(state) = value::deque_state_mut(handle) else {
        return if expected_version == 0 {
            DequeIterStep::Done
        } else {
            DequeIterStep::Mutated
        };
    };
    if usize::try_from(state.version).unwrap_or(usize::MAX) != expected_version {
        return DequeIterStep::Mutated;
    }
    let live = state.live_items();
    let item = if reversed {
        let len = live.len();
        if index < len {
            Some(live[len - 1 - index])
        } else {
            None
        }
    } else {
        live.get(index).copied()
    };
    match item {
        Some(item) => DequeIterStep::Item(item),
        None => DequeIterStep::Done,
    }
}

/// Remaining deque items for `__length_hint__`, using one state lookup.
pub(crate) fn deque_iter_remaining(obj: i64, expected_version: usize, index: usize) -> usize {
    let Some(handle) = deque_state_handle(obj) else {
        return 0;
    };
    let Some(state) = value::deque_state_mut(handle) else {
        return 0;
    };
    if usize::try_from(state.version).unwrap_or(usize::MAX) != expected_version {
        return 0;
    }
    state.live_len().saturating_sub(index)
}

fn deque_limit(maxlen: i64) -> Option<usize> {
    match maxlen {
        NONE => None,
        limit => value::as_integer(limit).and_then(|n| usize::try_from(n).ok()),
    }
}

/// Allocates an instance of `class` carrying `items` and `maxlen` in its
/// native payload state.
fn deque_new(class: i64, items: Vec<i64>, maxlen: i64) -> i64 {
    let mut root_values = Vec::with_capacity(items.len() + 2);
    root_values.push(class);
    root_values.push(maxlen);
    root_values.extend_from_slice(&items);
    let roots = heap::root_values(&root_values);
    let instance = value::instance_new(class);
    heap::push_scoped_root(instance);
    let state = value::deque_state_new(DequeState {
        items,
        head: 0,
        maxlen,
        version: 0,
    });
    heap::push_scoped_root(state);
    if let Some(state_ref) = value::deque_state_mut(state) {
        for &item in state_ref.live_items() {
            heap::write_barrier_edge(state, item);
        }
    }
    value::instance_setattr_str(instance, DEQUE_STATE_ATTR, state);
    heap::release_roots(roots);
    instance
}

fn deque_trim(items: &mut Vec<i64>, limit: Option<usize>) {
    if let Some(limit) = limit {
        if items.len() > limit {
            let excess = items.len() - limit;
            items.drain(..excess);
        }
    }
}

/// Elements of any iterable, mirroring [`userlist_collect`]. A deque source is
/// snapshotted first so `d.extend(d)` and `d.extendleft(d)` behave like
/// CPython instead of tripping the mutation guard. The receiver's state
/// handle, when already resolved, is reused so an operation performs only one
/// hidden-attribute lookup.
fn deque_collect(source: i64, self_obj: i64, self_state: Option<i64>) -> Result<Vec<i64>, i64> {
    if deque_instance(source) {
        if source == self_obj {
            return Ok(self_state.map(deque_state_items).unwrap_or_default());
        }
        return Ok(match deque_state_handle(source) {
            Some(handle) => deque_state_items(handle),
            None => Vec::new(),
        });
    }
    let iterator = iter::iter_of(source);
    if exc::pending() {
        return Err(NONE);
    }
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            return Ok(items);
        }
        heap::push_scoped_root(item);
        items.push(item);
    }
}

/// Pushes `item` on an exact deque instance, resolving the hidden state handle
/// directly and rooting only when the state must be created.
fn deque_push_exact_at(
    obj: i64,
    instance: &'static value::InstanceState,
    item: i64,
    left: bool,
    generation: u64,
    epoch: u64,
) -> bool {
    if let Some(handle) = deque_state_handle_exact_at(&instance.attrs, obj, generation, epoch) {
        // The existing-state path performs no Hydro heap allocation, so the
        // item does not need a fresh scoped-root entry here.
        if left {
            deque_push_left(handle, item)
        } else {
            deque_push_right(handle, item)
        }
    } else {
        let roots = heap::root_values(&[obj, item]);
        let ok = match deque_create_state_unchecked(obj, &[]) {
            Some(handle) => {
                if left {
                    deque_push_left(handle, item)
                } else {
                    deque_push_right(handle, item)
                }
            }
            None => false,
        };
        heap::release_roots(roots);
        ok
    }
}

fn deque_push_exact(
    obj: i64,
    instance: &'static value::InstanceState,
    item: i64,
    left: bool,
) -> bool {
    deque_push_exact_at(
        obj,
        instance,
        item,
        left,
        heap::generation(),
        value::class_epoch(),
    )
}

fn deque_push_right(state_handle: i64, item: i64) -> bool {
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return false;
    };
    if state.maxlen == NONE {
        state.items.push(item);
        heap::write_barrier_edge(state_handle, item);
        state.version = state.version.wrapping_add(1);
        return true;
    }
    let limit = deque_limit(state.maxlen);
    if limit == Some(0) {
        state.version = state.version.wrapping_add(1);
        return true;
    }
    let old_head = state.head;
    let mut next_head = old_head;
    state.items.push(item);
    heap::write_barrier_edge(state_handle, item);
    if let Some(limit) = limit {
        let raw_len = state.items.len();
        let live = raw_len.saturating_sub(next_head);
        if live > limit {
            let excess = live - limit;
            let end = next_head.saturating_add(excess).min(raw_len);
            for slot in &mut state.items[next_head..end] {
                *slot = NONE;
            }
            next_head = end;
            if next_head >= raw_len {
                state.items.clear();
                next_head = 0;
            } else if next_head >= 64 && next_head * 2 >= raw_len {
                state.items.drain(..next_head);
                next_head = 0;
            }
        }
    }
    if next_head != old_head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    true
}

fn deque_push_left(state_handle: i64, item: i64) -> bool {
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return false;
    };
    if state.maxlen == NONE {
        let old_head = state.head;
        let next_head = old_head.min(state.items.len());
        if next_head == 0 {
            if state.items.is_empty() {
                state.items.push(item);
                heap::write_barrier_edge(state_handle, item);
            } else {
                let slack = state.items.len().max(64);
                let mut grown = Vec::with_capacity(slack + state.items.len());
                grown.resize(slack, NONE);
                grown.extend(state.items.iter().copied());
                state.items = grown;
                state.items[slack - 1] = item;
                heap::write_barrier_edge(state_handle, item);
                state.head = slack - 1;
            }
        } else {
            state.items[next_head - 1] = item;
            heap::write_barrier_edge(state_handle, item);
            state.head = next_head - 1;
        }
        state.version = state.version.wrapping_add(1);
        return true;
    }
    let limit = deque_limit(state.maxlen);
    if limit == Some(0) {
        state.version = state.version.wrapping_add(1);
        return true;
    }
    let old_head = state.head;
    let mut next_head = old_head;
    if next_head > state.items.len() {
        next_head = state.items.len();
    }
    if next_head == 0 {
        if state.items.is_empty() {
            state.items.push(item);
            heap::write_barrier_edge(state_handle, item);
        } else {
            let slack = state.items.len().max(64);
            let mut grown = Vec::with_capacity(slack + state.items.len());
            grown.resize(slack, NONE);
            grown.extend(state.items.iter().copied());
            state.items = grown;
            state.items[slack - 1] = item;
            heap::write_barrier_edge(state_handle, item);
            next_head = slack - 1;
        }
    } else {
        state.items[next_head - 1] = item;
        heap::write_barrier_edge(state_handle, item);
        next_head -= 1;
    }
    if let Some(limit) = limit {
        let raw_len = state.items.len();
        let live = raw_len.saturating_sub(next_head);
        if live > limit {
            let excess = live - limit;
            state.items.truncate(raw_len - excess);
        }
    }
    if next_head != old_head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    true
}

/// Fast `deque.popleft()` for an exact native deque instance.
fn deque_popleft_exact(
    obj: i64,
    instance: &'static value::InstanceState,
    generation: u64,
    epoch: u64,
) -> i64 {
    let Some(state_handle) =
        deque_state_handle_exact_at(&instance.attrs, obj, generation, epoch)
    else {
        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
    };
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
    };
    if state.live_len() == 0 {
        drop(state);
        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
    }
    let old_head = state.head;
    let mut next_head = old_head + 1;
    let popped = state.items[old_head];
    state.items[old_head] = NONE;
    let raw_len = state.items.len();
    if next_head >= raw_len {
        state.items.clear();
        next_head = 0;
    } else if next_head >= 64 && next_head * 2 >= raw_len {
        state.items.drain(..next_head);
        next_head = 0;
    }
    if next_head != old_head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    drop(state);
    popped
}

/// Fast `deque.pop([index])` for an exact native deque instance.
fn deque_pop_exact(
    obj: i64,
    instance: &'static value::InstanceState,
    index: i64,
    generation: u64,
    epoch: u64,
) -> i64 {
    let Some(state_handle) =
        deque_state_handle_exact_at(&instance.attrs, obj, generation, epoch)
    else {
        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
    };
    if index == NONE {
        let Some(mut state) = value::deque_state_mut(state_handle) else {
            return type_error("deque instance has no storage");
        };
        if state.live_len() == 0 {
            drop(state);
            return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
        }
        let head = state.head;
        let popped = state.items.pop().unwrap_or(NONE);
        let raw_len = state.items.len();
        if head >= raw_len {
            state.items.clear();
            state.head = 0;
        } else if head >= 64 && head * 2 >= raw_len {
            state.items.drain(..head);
            state.head = 0;
        }
        state.version = state.version.wrapping_add(1);
        drop(state);
        return popped;
    }
    let (head, length) = match value::deque_state_mut(state_handle) {
        Some(state) => (state.head, state.live_len()),
        None => return type_error("deque instance has no storage"),
    };
    if length == 0 {
        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
    }
    let Some(raw) = value::as_integer(index) else {
        return type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(index)
        ));
    };
    let position = match deque_normalize(length, raw) {
        Some(position) => position,
        None => return exc::raise_with_message(INDEX_ERROR, "pop index out of range"),
    };
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return type_error("deque instance has no storage");
    };
    let mut next_head = head;
    let popped = if position + 1 == length {
        state.items.pop().unwrap_or(NONE)
    } else {
        state.items.remove(head + position)
    };
    let raw_len = state.items.len();
    if next_head >= raw_len {
        state.items.clear();
        next_head = 0;
    } else if next_head >= 64 && next_head * 2 >= raw_len {
        state.items.drain(..next_head);
        next_head = 0;
    }
    if next_head != head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    drop(state);
    popped
}

fn deque_extend_items(state_handle: i64, incoming: &[i64]) -> Result<(), i64> {
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return Err(type_error("deque instance has no storage"));
    };
    if incoming.is_empty() {
        return Ok(());
    }
    let limit = deque_limit(state.maxlen);
    let old_head = state.head;
    let mut next_head = old_head;
    let raw_len = state.items.len();
    if next_head > raw_len {
        next_head = raw_len;
    }
    let head = next_head;
    let old_live = raw_len.saturating_sub(head);
    let (skip, take, keep_old) = match limit {
        Some(0) => (incoming.len(), 0usize, 0usize),
        Some(limit) => {
            let take = incoming.len().min(limit);
            let skip = incoming.len() - take;
            let keep_old = old_live.min(limit - take);
            (skip, take, keep_old)
        }
        None => (0, incoming.len(), old_live),
    };
    let drop_old = old_live - keep_old;
    if drop_old > 0 {
        let start = head;
        let end = start.saturating_add(drop_old).min(state.items.len());
        for slot in &mut state.items[start..end] {
            *slot = NONE;
        }
        next_head = end;
    }
    for &item in &incoming[skip..skip + take] {
        state.items.push(item);
        heap::write_barrier_edge(state_handle, item);
    }
    if next_head >= state.items.len() {
        state.items.clear();
        next_head = 0;
    } else if next_head >= 64 && next_head * 2 >= state.items.len() {
        state.items.drain(..next_head);
        next_head = 0;
    }
    if next_head != old_head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    Ok(())
}

/// Prepends `incoming` one element at a time on the left, keeping the first
/// `maxlen` elements: `reverse(incoming) + old`, trimmed on the right.
fn deque_extend_left_items(state_handle: i64, incoming: &[i64]) -> Result<(), i64> {
    let Some(mut state) = value::deque_state_mut(state_handle) else {
        return Err(type_error("deque instance has no storage"));
    };
    if incoming.is_empty() {
        return Ok(());
    }
    let limit = deque_limit(state.maxlen);
    let old_head = state.head;
    let raw_len = state.items.len();
    let head = old_head.min(raw_len);
    let old_live = raw_len.saturating_sub(head);
    let (prefix_len, keep_old) = match limit {
        Some(0) => (0usize, 0usize),
        Some(limit) => {
            let prefix = incoming.len().min(limit);
            let keep_old = old_live.min(limit - prefix);
            (prefix, keep_old)
        }
        None => (incoming.len(), old_live),
    };
    let prefix_item = |position: usize| incoming[incoming.len() - 1 - position];
    let next_head: usize = if prefix_len == 0 && keep_old == 0 {
        state.items.clear();
        0
    } else if prefix_len <= head {
        if keep_old < old_live {
            state.items.truncate(head + keep_old);
        }
        let start = head - prefix_len;
        for position in 0..prefix_len {
            let item = prefix_item(position);
            state.items[start + position] = item;
            heap::write_barrier_edge(state_handle, item);
        }
        start
    } else {
        let additional = keep_old.max(64);
        let mut grown = Vec::with_capacity(additional + prefix_len + keep_old);
        grown.resize(additional, NONE);
        for position in 0..prefix_len {
            grown.push(prefix_item(position));
        }
        if keep_old > 0 {
            grown.extend_from_slice(&state.items[head..head + keep_old]);
        }
        state.items = grown;
        for position in 0..prefix_len {
            heap::write_barrier_edge(state_handle, prefix_item(position));
        }
        additional
    };
    if next_head != old_head {
        state.head = next_head;
    }
    state.version = state.version.wrapping_add(1);
    Ok(())
}

fn deque_extend_from_iterable(obj: i64, source: i64, left: bool) -> Result<(), i64> {
    let same_source = source == obj;
    let known_state = if same_source {
        deque_state_handle(obj)
    } else {
        None
    };
    let roots = heap::root_values(&[obj, source]);
    let incoming = match deque_collect(source, obj, known_state) {
        Ok(items) => items,
        Err(error) => {
            heap::release_roots(roots);
            return Err(error);
        }
    };
    let incoming_roots = heap::root_values(&incoming);
    let state_handle = if same_source {
        match known_state {
            Some(handle) => Some(handle),
            None => deque_create_state(obj, &incoming),
        }
    } else {
        deque_ensure_state(obj)
    };
    let result = match state_handle {
        Some(handle) => {
            if left {
                deque_extend_left_items(handle, &incoming)
            } else {
                deque_extend_items(handle, &incoming)
            }
        }
        None => Err(type_error("deque instance has no storage")),
    };
    heap::release_roots(incoming_roots);
    heap::release_roots(roots);
    result
}

fn deque_snapshot_pair(a: i64, b: i64) -> (Vec<i64>, Vec<i64>) {
    if a == b {
        let items = match deque_state_handle(a) {
            Some(handle) => deque_state_items(handle),
            None => Vec::new(),
        };
        (items.clone(), items)
    } else {
        let left = match deque_state_handle(a) {
            Some(handle) => deque_state_items(handle),
            None => Vec::new(),
        };
        let right = match deque_state_handle(b) {
            Some(handle) => deque_state_items(handle),
            None => Vec::new(),
        };
        (left, right)
    }
}

fn deque_compare(a: i64, b: i64, op: u32) -> i64 {
    if !deque_instance(b) {
        return value::NOT_IMPLEMENTED;
    }
    let (left, right) = deque_snapshot_pair(a, b);
    let left_roots = heap::root_values(&left);
    let right_roots = heap::root_values(&right);
    let mut index = 0;
    while index < left.len() && index < right.len() {
        let equal = ops::binop(ops::OP_EQ, left[index], right[index]);
        if exc::pending() {
            heap::release_roots(right_roots);
            heap::release_roots(left_roots);
            return NONE;
        }
        if equal != value::TRUE {
            let result = ops::binop(op, left[index], right[index]);
            heap::release_roots(right_roots);
            heap::release_roots(left_roots);
            return result;
        }
        index += 1;
    }
    let l = ops::int_result(left.len() as i64);
    let r = ops::int_result(right.len() as i64);
    let result = ops::binop(op, l, r);
    heap::release_roots(right_roots);
    heap::release_roots(left_roots);
    result
}

fn deque_equal(a: i64, b: i64) -> bool {
    let (left, right) = deque_snapshot_pair(a, b);
    if left.len() != right.len() {
        return false;
    }
    let left_roots = heap::root_values(&left);
    let right_roots = heap::root_values(&right);
    for (x, y) in left.iter().zip(right.iter()) {
        if !container::equals(*x, *y) {
            heap::release_roots(right_roots);
            heap::release_roots(left_roots);
            return false;
        }
        if exc::pending() {
            heap::release_roots(right_roots);
            heap::release_roots(left_roots);
            return false;
        }
    }
    heap::release_roots(right_roots);
    heap::release_roots(left_roots);
    true
}

fn deque_mutated() -> i64 {
    exc::raise_with_message(crate::exc::RUNTIME_ERROR, "deque mutated during iteration")
}

/// `deque.pop(index)` bounds: `None` when the index is out of range.
fn deque_normalize(length: usize, raw: i64) -> Option<usize> {
    let len = i64::try_from(length).ok()?;
    let adjusted = if raw < 0 { raw.checked_add(len)? } else { raw };
    usize::try_from(adjusted)
        .ok()
        .filter(|&index| index < length)
}

fn deque_int_argument(value: i64, method: &str) -> Result<i64, i64> {
    match value::as_integer(value) {
        Some(number) => Ok(number),
        None => Err(type_error(&format!(
            "deque.{method}() argument must be an integer, not '{}'",
            value::type_name(value)
        ))),
    }
}

fn deque_index_bound(argument: i64, length: usize) -> Result<usize, i64> {
    let raw = deque_int_argument(argument, "index")?;
    let len = length as i64;
    Ok(usize::try_from(if raw < 0 {
        (raw.saturating_add(len)).max(0)
    } else {
        raw
    })
    .unwrap_or(length)
    .min(length))
}

/// Type name used in deque index diagnostics: user instances (notably a
/// `slice` object) report their class, not the generic `instance`.
fn deque_error_type_name(value: i64) -> &'static str {
    value::instance_class_name(value).unwrap_or_else(|| value::type_name(value))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DequeOp {
    Init,
    Repr,
    Len,
    Iter,
    Reversed,
    Contains,
    GetItem,
    SetItem,
    DelItem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    IAdd,
    Mul,
    RMul,
    IMul,
    Copy,
    Append,
    AppendLeft,
    Extend,
    ExtendLeft,
    PopLeft,
    Pop,
    Clear,
    Count,
    Index,
    Insert,
    Remove,
    Rotate,
    Reverse,
    SetAttr,
    Reduce,
}

fn deque_call(op: DequeOp, args: &[i64]) -> i64 {
    deque_call_known(op, args, None)
}

fn deque_call_known(
    op: DequeOp,
    args: &[i64],
    exact_instance: Option<&'static value::InstanceState>,
) -> i64 {
    let Some(&obj) = args.first() else {
        return type_error("deque method missing required argument 'self'");
    };
    let exact_instance = exact_instance.or_else(|| deque_exact_instance(obj));
    if exact_instance.is_none() && !deque_instance(obj) {
        return type_error(&format!(
            "descriptor for 'deque' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        ));
    }
    match op {
        DequeOp::Init => {
            let iterable = args.get(1).copied().unwrap_or(NONE);
            let maxlen_arg = args.get(2).copied().unwrap_or(NONE);
            let limit = match maxlen_arg {
                NONE => None,
                other => match value::as_integer(other) {
                    Some(number) if number >= 0 => Some(number as usize),
                    Some(_) => {
                        return exc::raise_with_message(VALUE_ERROR, "maxlen must be non-negative")
                    }
                    None => {
                        return type_error(&format!(
                            "'{}' object cannot be interpreted as an integer",
                            value::type_name(other)
                        ))
                    }
                },
            };
            let same_source = iterable == obj;
            let known_state = if same_source {
                deque_state_handle(obj)
            } else {
                None
            };
            let roots = heap::root_values(&[obj, iterable, maxlen_arg]);
            let mut items = if iterable == NONE {
                Vec::new()
            } else {
                match deque_collect(iterable, obj, known_state) {
                    Ok(items) => items,
                    Err(error) => {
                        heap::release_roots(roots);
                        return error;
                    }
                }
            };
            let item_roots = heap::root_values(&items);
            deque_trim(&mut items, limit);
            let state_handle = if same_source {
                match known_state {
                    Some(handle) => Some(handle),
                    None => deque_create_state(obj, &items),
                }
            } else {
                deque_ensure_state(obj)
            };
            let Some(state_handle) = state_handle else {
                heap::release_roots(item_roots);
                heap::release_roots(roots);
                return type_error("deque.__init__() called on a non-deque instance");
            };
            let maxlen = match limit {
                Some(limit) => ops::int_result(limit as i64),
                None => NONE,
            };
            if let Some(mut state) = value::deque_state_mut(state_handle) {
                if state.live_len() > 0 || !items.is_empty() {
                    state.version = state.version.wrapping_add(1);
                }
                state.items = items;
                state.head = 0;
                state.maxlen = maxlen;
                for &item in state.live_items() {
                    heap::write_barrier_edge(state_handle, item);
                }
            }
            heap::release_roots(item_roots);
            heap::release_roots(roots);
            NONE
        }
        DequeOp::Repr => {
            let handle = deque_state_handle(obj);
            let items = match handle {
                Some(handle) => deque_state_items(handle),
                None => Vec::new(),
            };
            let obj_roots = heap::root_values(&[obj]);
            let item_roots = heap::root_values(&items);
            let class_name = value::instance_class_name(obj).unwrap_or("deque");
            let mut text = format!("{class_name}(");
            text.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                if *item == obj {
                    text.push_str("[...]");
                } else {
                    text.push_str(&value::repr(*item));
                }
            }
            text.push(']');
            let maxlen = match handle {
                Some(handle) => deque_state_maxlen(handle),
                None => NONE,
            };
            heap::release_roots(item_roots);
            heap::release_roots(obj_roots);
            if maxlen != NONE {
                let maxlen_roots = heap::root_values(std::slice::from_ref(&maxlen));
                text.push_str(", maxlen=");
                text.push_str(&value::repr(maxlen));
                heap::release_roots(maxlen_roots);
            }
            text.push(')');
            value::str_alloc(text)
        }
        DequeOp::Len => {
            let length = match deque_state_handle_known(obj, exact_instance) {
                Some(handle) => deque_state_len(handle),
                None => 0,
            };
            ops::int_result(length as i64)
        }
        DequeOp::Iter => match deque_ensure_state(obj) {
            Some(_) => iter::iter_new_deque(obj, false),
            None => type_error("deque instance has no storage"),
        },
        DequeOp::Reversed => match deque_ensure_state(obj) {
            Some(_) => iter::iter_new_deque(obj, true),
            None => type_error("deque instance has no storage"),
        },
        DequeOp::Contains => {
            let Some(&needle) = args.get(1) else {
                return value::FALSE;
            };
            let Some(handle) = deque_state_handle(obj) else {
                return value::FALSE;
            };
            let (items, _, expected_version) = deque_state_snapshot(handle);
            let obj_roots = heap::root_values(&[obj, needle]);
            let item_roots = heap::root_values(&items);
            for item in items {
                if container::equals(item, needle) {
                    heap::release_roots(item_roots);
                    heap::release_roots(obj_roots);
                    return value::TRUE;
                }
                if exc::pending() {
                    heap::release_roots(item_roots);
                    heap::release_roots(obj_roots);
                    return NONE;
                }
                if deque_state_version(handle) != expected_version {
                    heap::release_roots(item_roots);
                    heap::release_roots(obj_roots);
                    return deque_mutated();
                }
            }
            heap::release_roots(item_roots);
            heap::release_roots(obj_roots);
            value::FALSE
        }
        DequeOp::GetItem => {
            let Some(&index) = args.get(1) else {
                return type_error("deque.__getitem__() missing required argument 'index'");
            };
            let Some(raw) = value::as_integer(index) else {
                return type_error(&format!(
                    "'{}' object cannot be interpreted as an integer",
                    deque_error_type_name(index)
                ));
            };
            let handle = deque_state_handle(obj);
            let length = match handle {
                Some(handle) => deque_state_len(handle),
                None => 0,
            };
            let item = match deque_normalize(length, raw) {
                Some(position) => match handle {
                    Some(handle) => value::deque_state_mut(handle).and_then(|state| {
                        state.live_items().get(position).copied()
                    }),
                    None => None,
                },
                None => None,
            };
            match item {
                Some(item) => item,
                None => exc::raise_with_message(INDEX_ERROR, "deque index out of range"),
            }
        }
        DequeOp::SetItem => {
            let (Some(&index), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("deque.__setitem__() requires an index and a value");
            };
            let Some(raw) = value::as_integer(index) else {
                return type_error(&format!(
                    "'{}' object cannot be interpreted as an integer",
                    deque_error_type_name(index)
                ));
            };
            let roots = heap::root_values(&[obj, item]);
            let Some(state_handle) = deque_ensure_state(obj) else {
                heap::release_roots(roots);
                return type_error("deque instance has no storage");
            };
            let Some(mut state) = value::deque_state_mut(state_handle) else {
                heap::release_roots(roots);
                return type_error("deque instance has no storage");
            };
            let length = state.live_len();
            let Some(position) = deque_normalize(length, raw) else {
                drop(state);
                heap::release_roots(roots);
                return exc::raise_with_message(INDEX_ERROR, "deque index out of range");
            };
            let head = state.head;
            state.items[head + position] = item;
            heap::write_barrier_edge(state_handle, item);
            drop(state);
            heap::release_roots(roots);
            NONE
        }
        DequeOp::DelItem => {
            let Some(&index) = args.get(1) else {
                return type_error("deque.__delitem__() missing required argument 'index'");
            };
            let Some(raw) = value::as_integer(index) else {
                return type_error(&format!(
                    "'{}' object cannot be interpreted as an integer",
                    deque_error_type_name(index)
                ));
            };
            let Some(state_handle) = deque_ensure_state(obj) else {
                return type_error("deque instance has no storage");
            };
            let Some(mut state) = value::deque_state_mut(state_handle) else {
                return type_error("deque instance has no storage");
            };
            let length = state.live_len();
            let Some(position) = deque_normalize(length, raw) else {
                drop(state);
                return exc::raise_with_message(INDEX_ERROR, "deque index out of range");
            };
            let old_head = state.head;
            let raw_index = old_head + position;
            state.items.remove(raw_index);
            let raw_len = state.items.len();
            let mut next_head = old_head;
            if next_head >= raw_len {
                state.items.clear();
                next_head = 0;
            } else if next_head >= 64 && next_head * 2 >= raw_len {
                state.items.drain(..next_head);
                next_head = 0;
            }
            if next_head != old_head {
                state.head = next_head;
            }
            state.version = state.version.wrapping_add(1);
            drop(state);
            NONE
        }
        DequeOp::Eq | DequeOp::Ne => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            if !deque_instance(other) {
                return value::bool_value(op_is_ne(op));
            }
            value::bool_value(deque_equal(obj, other) != op_is_ne(op))
        }
        DequeOp::Lt | DequeOp::Le | DequeOp::Gt | DequeOp::Ge => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let order = match op {
                DequeOp::Lt => ops::OP_LT,
                DequeOp::Le => ops::OP_LE,
                DequeOp::Gt => ops::OP_GT,
                _ => ops::OP_GE,
            };
            deque_compare(obj, other, order)
        }
        DequeOp::Add => {
            let Some(&other) = args.get(1) else {
                return type_error("deque.__add__() missing required argument 'other'");
            };
            if !deque_instance(other) {
                return type_error(&format!(
                    "can only concatenate deque (not \"{}\") to deque",
                    value::type_name(other)
                ));
            }
            let class = value::instance_class_value(obj).unwrap_or_else(deque_class);
            let (mut items, maxlen) = match deque_state_handle(obj) {
                Some(handle) => {
                    let (items, maxlen, _) = deque_state_snapshot(handle);
                    (items, maxlen)
                }
                None => (Vec::new(), NONE),
            };
            let right = if other == obj {
                items.clone()
            } else {
                match deque_state_handle(other) {
                    Some(handle) => deque_state_items(handle),
                    None => Vec::new(),
                }
            };
            items.extend(right);
            let limit = deque_limit(maxlen);
            deque_trim(&mut items, limit);
            deque_new(class, items, maxlen)
        }
        DequeOp::IAdd => {
            let Some(&other) = args.get(1) else {
                return type_error("deque.__iadd__() missing required argument 'other'");
            };
            match deque_extend_from_iterable(obj, other, false) {
                Ok(()) => obj,
                Err(error) => error,
            }
        }
        DequeOp::Mul | DequeOp::RMul | DequeOp::IMul => {
            let Some(&factor) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            let Some(count) = value::as_integer(factor) else {
                return type_error(&format!(
                    "can't multiply sequence by non-int of type '{}'",
                    value::type_name(factor)
                ));
            };
            let count = usize::try_from(count).unwrap_or(0);
            let handle = deque_state_handle(obj);
            let (items, maxlen) = match handle {
                Some(handle) => {
                    let (items, maxlen, _) = deque_state_snapshot(handle);
                    (items, maxlen)
                }
                None => (Vec::new(), NONE),
            };
            let mut repeated = Vec::with_capacity(items.len().saturating_mul(count));
            for _ in 0..count {
                repeated.extend_from_slice(&items);
            }
            let limit = deque_limit(maxlen);
            deque_trim(&mut repeated, limit);
            if matches!(op, DequeOp::IMul) {
                let roots = heap::root_values(&[obj]);
                let repeated_roots = heap::root_values(&repeated);
                let state_handle = match handle {
                    Some(handle) => Some(handle),
                    None => deque_create_state(obj, &repeated),
                };
                if let Some(state_handle) = state_handle {
                    if let Some(mut state) = value::deque_state_mut(state_handle) {
                        if !items.is_empty() && count != 1 {
                            state.version = state.version.wrapping_add(1);
                        }
                        state.items = repeated;
                        state.head = 0;
                        for &item in state.live_items() {
                            heap::write_barrier_edge(state_handle, item);
                        }
                    }
                }
                heap::release_roots(repeated_roots);
                heap::release_roots(roots);
                return obj;
            }
            let class = value::instance_class_value(obj).unwrap_or_else(deque_class);
            deque_new(class, repeated, maxlen)
        }
        DequeOp::Copy => {
            let class = value::instance_class_value(obj).unwrap_or_else(deque_class);
            let (items, maxlen) = match deque_state_handle(obj) {
                Some(handle) => {
                    let (items, maxlen, _) = deque_state_snapshot(handle);
                    (items, maxlen)
                }
                None => (Vec::new(), NONE),
            };
            deque_new(class, items, maxlen)
        }
        DequeOp::Append => {
            let Some(&item) = args.get(1) else {
                return type_error("deque.append() missing required argument 'item'");
            };
            let ok = match exact_instance {
                Some(instance) => deque_push_exact(obj, instance, item, false),
                None => {
                    let roots = heap::root_values(&[obj, item]);
                    let ok = deque_ensure_state(obj)
                        .is_some_and(|state_handle| deque_push_right(state_handle, item));
                    heap::release_roots(roots);
                    ok
                }
            };
            if ok {
                NONE
            } else {
                type_error("deque operation on a non-deque object")
            }
        }
        DequeOp::AppendLeft => {
            let Some(&item) = args.get(1) else {
                return type_error("deque.appendleft() missing required argument 'item'");
            };
            let ok = match exact_instance {
                Some(instance) => deque_push_exact(obj, instance, item, true),
                None => {
                    let roots = heap::root_values(&[obj, item]);
                    let ok = deque_ensure_state(obj)
                        .is_some_and(|state_handle| deque_push_left(state_handle, item));
                    heap::release_roots(roots);
                    ok
                }
            };
            if ok {
                NONE
            } else {
                type_error("deque operation on a non-deque object")
            }
        }
        DequeOp::Extend => {
            let Some(&source) = args.get(1) else {
                return type_error("deque.extend() missing required argument 'iterable'");
            };
            match deque_extend_from_iterable(obj, source, false) {
                Ok(()) => NONE,
                Err(error) => error,
            }
        }
        DequeOp::ExtendLeft => {
            let Some(&source) = args.get(1) else {
                return type_error("deque.extendleft() missing required argument 'iterable'");
            };
            match deque_extend_from_iterable(obj, source, true) {
                Ok(()) => NONE,
                Err(error) => error,
            }
        }
        DequeOp::PopLeft => {
            let Some(state_handle) = deque_state_handle_known(obj, exact_instance) else {
                return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
            };
            let Some(mut state) = value::deque_state_mut(state_handle) else {
                return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
            };
            if state.live_len() == 0 {
                drop(state);
                return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
            }
            let old_head = state.head;
            let mut next_head = old_head + 1;
            let popped = state.items[old_head];
            state.items[old_head] = NONE;
            let raw_len = state.items.len();
            if next_head >= raw_len {
                state.items.clear();
                next_head = 0;
            } else if next_head >= 64 && next_head * 2 >= raw_len {
                state.items.drain(..next_head);
                next_head = 0;
            }
            if next_head != old_head {
                state.head = next_head;
            }
            state.version = state.version.wrapping_add(1);
            drop(state);
            popped
        }
        DequeOp::Pop => {
            let index = args.get(1).copied().unwrap_or(NONE);
            let state_handle = match exact_instance {
                Some(instance) => match deque_state_handle_exact(&instance.attrs, obj) {
                    Some(state_handle) => state_handle,
                    None => {
                        return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
                    }
                },
                None => match deque_ensure_state(obj) {
                    Some(state_handle) => state_handle,
                    None => return type_error("deque instance has no storage"),
                },
            };
            let (head, length) = match value::deque_state_mut(state_handle) {
                Some(state) => (state.head, state.live_len()),
                None => return type_error("deque instance has no storage"),
            };
            if length == 0 {
                return exc::raise_with_message(INDEX_ERROR, "pop from an empty deque");
            }
            let position = if index == NONE {
                length - 1
            } else {
                let Some(raw) = value::as_integer(index) else {
                    return type_error(&format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(index)
                    ));
                };
                match deque_normalize(length, raw) {
                    Some(position) => position,
                    None => return exc::raise_with_message(INDEX_ERROR, "pop index out of range"),
                }
            };
            let Some(mut state) = value::deque_state_mut(state_handle) else {
                return type_error("deque instance has no storage");
            };
            let mut next_head = head;
            let popped = if position + 1 == length {
                state.items.pop().unwrap_or(NONE)
            } else {
                state.items.remove(head + position)
            };
            let raw_len = state.items.len();
            if next_head >= raw_len {
                state.items.clear();
                next_head = 0;
            } else if next_head >= 64 && next_head * 2 >= raw_len {
                state.items.drain(..next_head);
                next_head = 0;
            }
            if next_head != head {
                state.head = next_head;
            }
            state.version = state.version.wrapping_add(1);
            drop(state);
            popped
        }
        DequeOp::Clear => {
            let state_handle = match exact_instance {
                Some(instance) => deque_state_handle_exact(&instance.attrs, obj),
                None => deque_ensure_state(obj),
            };
            if let Some(state_handle) = state_handle {
                if let Some(mut state) = value::deque_state_mut(state_handle) {
                    if state.live_len() > 0 {
                        state.version = state.version.wrapping_add(1);
                    }
                    if !state.items.is_empty() {
                        state.items.clear();
                    }
                    if state.head != 0 {
                        state.head = 0;
                    }
                }
            }
            NONE
        }
        DequeOp::Count => {
            let Some(&needle) = args.get(1) else {
                return type_error("deque.count() missing required argument 'value'");
            };
            let Some(handle) = deque_state_handle(obj) else {
                return ops::int_result(0);
            };
            let (items, _, expected_version) = deque_state_snapshot(handle);
            let roots = heap::root_values(&[obj, needle]);
            let item_roots = heap::root_values(&items);
            let mut count = 0usize;
            for item in items {
                if container::equals(item, needle) {
                    count += 1;
                }
                if exc::pending() {
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    return NONE;
                }
                if deque_state_version(handle) != expected_version {
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    return deque_mutated();
                }
            }
            heap::release_roots(item_roots);
            heap::release_roots(roots);
            ops::int_result(count as i64)
        }
        DequeOp::Index => {
            let Some(&needle) = args.get(1) else {
                return type_error("deque.index() missing required argument 'value'");
            };
            let handle = deque_state_handle(obj);
            let (items, expected_version, length) = match handle {
                Some(handle) => {
                    let (items, _, version) = deque_state_snapshot(handle);
                    let length = items.len();
                    (items, version, length)
                }
                None => (Vec::new(), 0usize, 0usize),
            };
            let start = match args.get(2).copied() {
                None | Some(NONE) => 0,
                Some(argument) => match deque_index_bound(argument, length) {
                    Ok(start) => start,
                    Err(error) => return error,
                },
            };
            let stop = match args.get(3).copied() {
                None | Some(NONE) => length,
                Some(argument) => match deque_index_bound(argument, length) {
                    Ok(stop) => stop,
                    Err(error) => return error,
                },
            };
            let roots = heap::root_values(&[obj, needle]);
            let item_roots = heap::root_values(&items);
            let limit = stop.min(length);
            if let Some(handle) = handle {
                for position in start..limit {
                    let Some(&item) = items.get(position) else {
                        break;
                    };
                    if container::equals(item, needle) {
                        heap::release_roots(item_roots);
                        heap::release_roots(roots);
                        return ops::int_result(position as i64);
                    }
                    if exc::pending() {
                        heap::release_roots(item_roots);
                        heap::release_roots(roots);
                        return NONE;
                    }
                    if deque_state_version(handle) != expected_version {
                        heap::release_roots(item_roots);
                        heap::release_roots(roots);
                        return deque_mutated();
                    }
                }
            }
            heap::release_roots(item_roots);
            heap::release_roots(roots);
            exc::raise_with_message(VALUE_ERROR, "deque.index(x): x not in deque")
        }
        DequeOp::Insert => {
            let (Some(&index), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("deque.insert() requires an index and a value");
            };
            let Some(raw) = value::as_integer(index) else {
                return type_error(&format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(index)
                ));
            };
            let roots = heap::root_values(&[obj, item]);
            let Some(state_handle) = deque_ensure_state(obj) else {
                heap::release_roots(roots);
                return type_error("deque instance has no storage");
            };
            let (length, maxlen) = match value::deque_state_mut(state_handle) {
                Some(state) => (state.live_len(), state.maxlen),
                None => {
                    heap::release_roots(roots);
                    return type_error("deque instance has no storage");
                }
            };
            if let Some(limit) = deque_limit(maxlen) {
                if length >= limit {
                    heap::release_roots(roots);
                    return exc::raise_with_message(
                        INDEX_ERROR,
                        "deque already at its maximum size",
                    );
                }
            }
            let position = if raw < 0 {
                let len = length as i64;
                usize::try_from((raw.saturating_add(len)).max(0)).unwrap_or(0)
            } else {
                usize::try_from(raw).unwrap_or(length).min(length)
            };
            let inserted = match value::deque_state_mut(state_handle) {
                Some(mut state) => {
                    state.version = state.version.wrapping_add(1);
                    let head = state.head;
                    state.items.insert(head + position, item);
                    heap::write_barrier_edge(state_handle, item);
                    true
                }
                None => false,
            };
            heap::release_roots(roots);
            if inserted {
                NONE
            } else {
                type_error("deque instance has no storage")
            }
        }
        DequeOp::Remove => {
            let Some(&needle) = args.get(1) else {
                return type_error("deque.remove() missing required argument 'value'");
            };
            let roots = heap::root_values(&[obj, needle]);
            let Some(state_handle) = deque_ensure_state(obj) else {
                heap::release_roots(roots);
                return type_error("deque instance has no storage");
            };
            let (items, expected_version) = match value::deque_state_mut(state_handle) {
                Some(state) => {
                    let version = usize::try_from(state.version).unwrap_or(usize::MAX);
                    (state.live_items().to_vec(), version)
                }
                None => {
                    heap::release_roots(roots);
                    return type_error("deque instance has no storage");
                }
            };
            let item_roots = heap::root_values(&items);
            let length = items.len();
            let mut found = None;
            for position in 0..length {
                let Some(&item) = items.get(position) else {
                    break;
                };
                let equal = container::equals(item, needle);
                if exc::pending() {
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    return NONE;
                }
                if deque_state_version(state_handle) != expected_version {
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    return exc::raise_with_message(INDEX_ERROR, "deque mutated during iteration");
                }
                if equal {
                    found = Some(position);
                    break;
                }
            }
            match found {
                Some(position) => {
                    let mutated = match value::deque_state_mut(state_handle) {
                        Some(mut state) => {
                            state.version = state.version.wrapping_add(1);
                            let head = state.head;
                            let raw_index = head + position;
                            if raw_index >= state.items.len() {
                                true
                            } else {
                                state.items.remove(raw_index);
                                let raw_len = state.items.len();
                                let mut next_head = head;
                                if next_head >= raw_len {
                                    state.items.clear();
                                    next_head = 0;
                                } else if next_head >= 64 && next_head * 2 >= raw_len {
                                    state.items.drain(..next_head);
                                    next_head = 0;
                                }
                                if next_head != head {
                                    state.head = next_head;
                                }
                                false
                            }
                        }
                        None => true,
                    };
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    if mutated {
                        exc::raise_with_message(INDEX_ERROR, "deque mutated during iteration")
                    } else {
                        NONE
                    }
                }
                None => {
                    heap::release_roots(item_roots);
                    heap::release_roots(roots);
                    exc::raise_with_message(VALUE_ERROR, "deque.remove(x): x not in deque")
                }
            }
        }
        DequeOp::Rotate => {
            let argument = args.get(1).copied().unwrap_or(NONE);
            let shift = if argument == NONE {
                1
            } else {
                match value::as_integer(argument) {
                    Some(number) => number,
                    None => return type_error("an integer is required for rotate()"),
                }
            };
            let Some(state_handle) = deque_ensure_state(obj) else {
                return type_error("deque instance has no storage");
            };
            match value::deque_state_mut(state_handle) {
                Some(mut state) => {
                    let length = state.live_len();
                    if length == 0 {
                        NONE
                    } else {
                        if length > 1 {
                            state.version = state.version.wrapping_add(1);
                        }
                        match i64::try_from(length) {
                            Ok(length_i) => {
                                let normalized = shift.rem_euclid(length_i);
                                if normalized != 0 {
                                    let head = state.head;
                                    if head < state.items.len() {
                                        state.items[head..].rotate_right(normalized as usize);
                                    }
                                }
                                NONE
                            }
                            Err(_) => NONE,
                        }
                    }
                }
                None => type_error("deque instance has no storage"),
            }
        }
        DequeOp::Reverse => {
            let Some(state_handle) = deque_ensure_state(obj) else {
                return type_error("deque instance has no storage");
            };
            let Some(mut state) = value::deque_state_mut(state_handle) else {
                return type_error("deque instance has no storage");
            };
            let head = state.head;
            if head < state.items.len() {
                state.items[head..].reverse();
            }
            drop(state);
            NONE
        }
        DequeOp::SetAttr => {
            let (Some(&name), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("deque.__setattr__() requires a name and a value");
            };
            let name = value::as_str(name).unwrap_or("<unknown>");
            if name == "maxlen" {
                return deque_maxlen_readonly();
            }
            if deque_exact_class(obj) {
                return exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    &format!("'deque' object has no attribute '{name}'"),
                );
            }
            value::instance_setattr(obj, name.to_string(), item);
            NONE
        }
        DequeOp::Reduce => {
            let class = value::instance_class_value(obj).unwrap_or_else(deque_class);
            let maxlen = match deque_state_handle(obj) {
                Some(handle) => deque_state_maxlen(handle),
                None => NONE,
            };
            let roots = heap::root_values(&[obj, class, maxlen]);
            let empty = value::tuple_new(Vec::new());
            heap::push_scoped_root(empty);
            let args = if maxlen == NONE {
                empty
            } else {
                let args = value::tuple_new(vec![empty, maxlen]);
                heap::push_scoped_root(args);
                args
            };
            let iterator = iter::iter_new_deque(obj, false);
            heap::push_scoped_root(iterator);
            let result = value::tuple_new(vec![class, args, NONE, iterator]);
            heap::release_roots(roots);
            result
        }
    }
}

fn op_is_ne(op: DequeOp) -> bool {
    matches!(op, DequeOp::Ne)
}

macro_rules! deque_entry {
    ($entry:ident, $op:expr, $arity:expr) => {
        extern "C" fn $entry(argv: *const i64) -> i64 {
            // SAFETY: the binder passes exactly the signature length.
            let args = unsafe { std::slice::from_raw_parts(argv, $arity) };
            deque_call($op, args)
        }
    };
}

deque_entry!(deque_init_entry, DequeOp::Init, 3);
deque_entry!(deque_repr_entry, DequeOp::Repr, 1);
deque_entry!(deque_len_entry, DequeOp::Len, 1);
deque_entry!(deque_iter_entry, DequeOp::Iter, 1);
deque_entry!(deque_reversed_entry, DequeOp::Reversed, 1);
deque_entry!(deque_contains_entry, DequeOp::Contains, 2);
deque_entry!(deque_getitem_entry, DequeOp::GetItem, 2);
deque_entry!(deque_setitem_entry, DequeOp::SetItem, 3);
deque_entry!(deque_delitem_entry, DequeOp::DelItem, 2);
deque_entry!(deque_eq_entry, DequeOp::Eq, 2);
deque_entry!(deque_ne_entry, DequeOp::Ne, 2);
deque_entry!(deque_lt_entry, DequeOp::Lt, 2);
deque_entry!(deque_le_entry, DequeOp::Le, 2);
deque_entry!(deque_gt_entry, DequeOp::Gt, 2);
deque_entry!(deque_ge_entry, DequeOp::Ge, 2);
deque_entry!(deque_add_entry, DequeOp::Add, 2);
deque_entry!(deque_iadd_entry, DequeOp::IAdd, 2);
deque_entry!(deque_mul_entry, DequeOp::Mul, 2);
deque_entry!(deque_rmul_entry, DequeOp::RMul, 2);
deque_entry!(deque_imul_entry, DequeOp::IMul, 2);
deque_entry!(deque_copy_entry, DequeOp::Copy, 1);
deque_entry!(deque_append_entry, DequeOp::Append, 2);
deque_entry!(deque_appendleft_entry, DequeOp::AppendLeft, 2);
deque_entry!(deque_extend_entry, DequeOp::Extend, 2);
deque_entry!(deque_extendleft_entry, DequeOp::ExtendLeft, 2);
deque_entry!(deque_popleft_entry, DequeOp::PopLeft, 1);
deque_entry!(deque_pop_entry, DequeOp::Pop, 2);
deque_entry!(deque_clear_entry, DequeOp::Clear, 1);
deque_entry!(deque_count_entry, DequeOp::Count, 2);
deque_entry!(deque_index_entry, DequeOp::Index, 4);
deque_entry!(deque_insert_entry, DequeOp::Insert, 3);
deque_entry!(deque_remove_entry, DequeOp::Remove, 2);
deque_entry!(deque_rotate_entry, DequeOp::Rotate, 2);
deque_entry!(deque_reverse_entry, DequeOp::Reverse, 1);
deque_entry!(deque_setattr_entry, DequeOp::SetAttr, 3);
deque_entry!(deque_reduce_entry, DequeOp::Reduce, 1);

/// Declares the `deque` module-level surface: the native bodies live in this
/// file, so the central spec table has no entries for them. Core slots (`in`,
/// `len`, comparison operators) call the native function value through the
/// module dispatcher instead of the method binder, so every body needs a
/// supplemental spec plus a name-to-operation mapping. The list also feeds
/// [`function_spec`].
macro_rules! deque_surface {
    ($(($name:literal, $op:ident, $min:literal, $max:literal)),* $(,)?) => {
        static DEQUE_SPECS: &[stdlib::FunctionSpec] = &[
            $(native_member(concat!("deque.", $name), $min, $max)),*
        ];

        static DEQUE_METHOD_NAMES: &[(&'static str, DequeOp)] = &[
            $(($name, DequeOp::$op)),*
        ];

        fn deque_op(method: &str) -> Option<DequeOp> {
            Some(match method {
                $($name => DequeOp::$op,)*
                _ => return None,
            })
        }
    };
}

deque_surface![
    ("__init__", Init, 1, 3),
    ("__repr__", Repr, 1, 1),
    ("__len__", Len, 1, 1),
    ("__iter__", Iter, 1, 1),
    ("__reversed__", Reversed, 1, 1),
    ("__contains__", Contains, 2, 2),
    ("__getitem__", GetItem, 2, 2),
    ("__setitem__", SetItem, 3, 3),
    ("__delitem__", DelItem, 2, 2),
    ("__eq__", Eq, 2, 2),
    ("__ne__", Ne, 2, 2),
    ("__lt__", Lt, 2, 2),
    ("__le__", Le, 2, 2),
    ("__gt__", Gt, 2, 2),
    ("__ge__", Ge, 2, 2),
    ("__add__", Add, 2, 2),
    ("__iadd__", IAdd, 2, 2),
    ("__mul__", Mul, 2, 2),
    ("__rmul__", RMul, 2, 2),
    ("__imul__", IMul, 2, 2),
    ("__copy__", Copy, 1, 1),
    ("__reduce__", Reduce, 1, 1),
    ("__setattr__", SetAttr, 3, 3),
    ("append", Append, 2, 2),
    ("appendleft", AppendLeft, 2, 2),
    ("extend", Extend, 2, 2),
    ("extendleft", ExtendLeft, 2, 2),
    ("popleft", PopLeft, 1, 1),
    ("pop", Pop, 1, 2),
    ("clear", Clear, 1, 1),
    ("count", Count, 2, 2),
    ("index", Index, 2, 4),
    ("insert", Insert, 3, 3),
    ("remove", Remove, 2, 2),
    ("rotate", Rotate, 1, 2),
    ("reverse", Reverse, 1, 1),
    ("copy", Copy, 1, 1),
];

fn deque_native_name(name: &str) -> &'static str {
    match name {
        "__init__" => "deque.__init__",
        "__repr__" => "deque.__repr__",
        "__len__" => "deque.__len__",
        "__iter__" => "deque.__iter__",
        "__reversed__" => "deque.__reversed__",
        "__contains__" => "deque.__contains__",
        "__getitem__" => "deque.__getitem__",
        "__setitem__" => "deque.__setitem__",
        "__delitem__" => "deque.__delitem__",
        "__eq__" => "deque.__eq__",
        "__ne__" => "deque.__ne__",
        "__lt__" => "deque.__lt__",
        "__le__" => "deque.__le__",
        "__gt__" => "deque.__gt__",
        "__ge__" => "deque.__ge__",
        "__add__" => "deque.__add__",
        "__iadd__" => "deque.__iadd__",
        "__mul__" => "deque.__mul__",
        "__rmul__" => "deque.__rmul__",
        "__imul__" => "deque.__imul__",
        "__copy__" => "deque.__copy__",
        "__reduce__" => "deque.__reduce__",
        "__setattr__" => "deque.__setattr__",
        "append" => "deque.append",
        "appendleft" => "deque.appendleft",
        "extend" => "deque.extend",
        "extendleft" => "deque.extendleft",
        "popleft" => "deque.popleft",
        "pop" => "deque.pop",
        "clear" => "deque.clear",
        "count" => "deque.count",
        "index" => "deque.index",
        "insert" => "deque.insert",
        "remove" => "deque.remove",
        "rotate" => "deque.rotate",
        "reverse" => "deque.reverse",
        "copy" => "deque.copy",
        _ => "deque.method",
    }
}

fn deque_param(name: &str, kind: ParamKind, optional: bool) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        kind,
        default: if optional { Some(NONE) } else { None },
    }
}

fn deque_method(
    name: &'static str,
    params: Vec<ParamMeta>,
    entry: usize,
) -> (String, i64, MethodKind) {
    let function = value::native_function_new("collections", deque_native_name(name), params.len());
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry);
    (name.to_string(), function, MethodKind::Normal)
}

fn deque_op_bit(op: DequeOp) -> u64 {
    match op {
        DequeOp::Init => 1 << 0,
        DequeOp::Repr => 1 << 1,
        DequeOp::Len => 1 << 2,
        DequeOp::Iter => 1 << 3,
        DequeOp::Reversed => 1 << 4,
        DequeOp::Contains => 1 << 5,
        DequeOp::GetItem => 1 << 6,
        DequeOp::SetItem => 1 << 7,
        DequeOp::DelItem => 1 << 8,
        DequeOp::Eq => 1 << 9,
        DequeOp::Ne => 1 << 10,
        DequeOp::Lt => 1 << 11,
        DequeOp::Le => 1 << 12,
        DequeOp::Gt => 1 << 13,
        DequeOp::Ge => 1 << 14,
        DequeOp::Add => 1 << 15,
        DequeOp::IAdd => 1 << 16,
        DequeOp::Mul => 1 << 17,
        DequeOp::RMul => 1 << 18,
        DequeOp::IMul => 1 << 19,
        DequeOp::Copy => 1 << 20,
        DequeOp::Append => 1 << 21,
        DequeOp::AppendLeft => 1 << 22,
        DequeOp::Extend => 1 << 23,
        DequeOp::ExtendLeft => 1 << 24,
        DequeOp::PopLeft => 1 << 25,
        DequeOp::Pop => 1 << 26,
        DequeOp::Clear => 1 << 27,
        DequeOp::Count => 1 << 28,
        DequeOp::Index => 1 << 29,
        DequeOp::Insert => 1 << 30,
        DequeOp::Remove => 1 << 31,
        DequeOp::Rotate => 1 << 32,
        DequeOp::Reverse => 1 << 33,
        DequeOp::SetAttr => 1 << 34,
        DequeOp::Reduce => 1 << 35,
    }
}

fn deque_op_entry(op: DequeOp) -> usize {
    match op {
        DequeOp::Init => deque_init_entry as *const () as usize,
        DequeOp::Repr => deque_repr_entry as *const () as usize,
        DequeOp::Len => deque_len_entry as *const () as usize,
        DequeOp::Iter => deque_iter_entry as *const () as usize,
        DequeOp::Reversed => deque_reversed_entry as *const () as usize,
        DequeOp::Contains => deque_contains_entry as *const () as usize,
        DequeOp::GetItem => deque_getitem_entry as *const () as usize,
        DequeOp::SetItem => deque_setitem_entry as *const () as usize,
        DequeOp::DelItem => deque_delitem_entry as *const () as usize,
        DequeOp::Eq => deque_eq_entry as *const () as usize,
        DequeOp::Ne => deque_ne_entry as *const () as usize,
        DequeOp::Lt => deque_lt_entry as *const () as usize,
        DequeOp::Le => deque_le_entry as *const () as usize,
        DequeOp::Gt => deque_gt_entry as *const () as usize,
        DequeOp::Ge => deque_ge_entry as *const () as usize,
        DequeOp::Add => deque_add_entry as *const () as usize,
        DequeOp::IAdd => deque_iadd_entry as *const () as usize,
        DequeOp::Mul => deque_mul_entry as *const () as usize,
        DequeOp::RMul => deque_rmul_entry as *const () as usize,
        DequeOp::IMul => deque_imul_entry as *const () as usize,
        DequeOp::Copy => deque_copy_entry as *const () as usize,
        DequeOp::Append => deque_append_entry as *const () as usize,
        DequeOp::AppendLeft => deque_appendleft_entry as *const () as usize,
        DequeOp::Extend => deque_extend_entry as *const () as usize,
        DequeOp::ExtendLeft => deque_extendleft_entry as *const () as usize,
        DequeOp::PopLeft => deque_popleft_entry as *const () as usize,
        DequeOp::Pop => deque_pop_entry as *const () as usize,
        DequeOp::Clear => deque_clear_entry as *const () as usize,
        DequeOp::Count => deque_count_entry as *const () as usize,
        DequeOp::Index => deque_index_entry as *const () as usize,
        DequeOp::Insert => deque_insert_entry as *const () as usize,
        DequeOp::Remove => deque_remove_entry as *const () as usize,
        DequeOp::Rotate => deque_rotate_entry as *const () as usize,
        DequeOp::Reverse => deque_reverse_entry as *const () as usize,
        DequeOp::SetAttr => deque_setattr_entry as *const () as usize,
        DequeOp::Reduce => deque_reduce_entry as *const () as usize,
    }
}

fn deque_arity_matches(op: DequeOp, argc: usize) -> bool {
    match op {
        DequeOp::Init => argc <= 2,
        DequeOp::Pop | DequeOp::Rotate => argc <= 1,
        DequeOp::Index => (1..=3).contains(&argc),
        DequeOp::Repr
        | DequeOp::Len
        | DequeOp::Iter
        | DequeOp::Reversed
        | DequeOp::Copy
        | DequeOp::PopLeft
        | DequeOp::Clear
        | DequeOp::Reverse
        | DequeOp::Reduce => argc == 0,
        DequeOp::Contains
        | DequeOp::GetItem
        | DequeOp::DelItem
        | DequeOp::Eq
        | DequeOp::Ne
        | DequeOp::Lt
        | DequeOp::Le
        | DequeOp::Gt
        | DequeOp::Ge
        | DequeOp::Add
        | DequeOp::IAdd
        | DequeOp::Mul
        | DequeOp::RMul
        | DequeOp::IMul
        | DequeOp::Append
        | DequeOp::AppendLeft
        | DequeOp::Extend
        | DequeOp::ExtendLeft
        | DequeOp::Count
        | DequeOp::Remove => argc == 1,
        DequeOp::SetItem | DequeOp::Insert | DequeOp::SetAttr => argc == 2,
    }
}

fn deque_native_method_matches(class: i64, name: &str, op: DequeOp) -> bool {
    matches!(
        value::class_lookup(class, name),
        Some(value::ClassEntry::Method(MethodKind::Normal, function))
            if value::function_native_name(function) == Some(deque_native_name(name))
                && value::function_full_entry(function) == deque_op_entry(op)
    )
}

/// Bit in [`deque_methods_mask`] set when the exact native deque class does
/// not define a `__bool__` slot (so `bool(d)` follows the native length).
const DEQUE_BOOL_ABSENT_BIT: u64 = 1 << 36;

/// Generation-keyed cached `collections.deque` class, if one has already been
/// materialized in this heap generation. Never constructs the class.
fn resolve_deque_cached_class(generation: u64) -> i64 {
    if DEQUE_CLASS_GEN.load(AtomicOrdering::Acquire) == generation {
        // A zero pointer is a cached miss: a program that never created a
        // deque must not probe the registry on every method call. Creating
        // the class stores the pointer and generation (see `deque_class`).
        return DEQUE_CLASS_PTR.load(AtomicOrdering::Acquire);
    }
    let cached = globals::registry_get("collections.deque.class");
    DEQUE_CLASS_PTR.store(cached.unwrap_or(0), AtomicOrdering::Relaxed);
    DEQUE_CLASS_GEN.store(generation, AtomicOrdering::Release);
    cached.unwrap_or(0)
}

fn resolve_deque_method_mask(epoch: u64) -> u64 {
    if DEQUE_VALID_EPOCH.load(AtomicOrdering::Acquire) == epoch {
        return DEQUE_VALID_MASK.load(AtomicOrdering::Acquire);
    }
    let class = deque_class();
    let mut mask = !DEQUE_BOOL_ABSENT_BIT;
    for &(name, op) in DEQUE_METHOD_NAMES {
        if !deque_native_method_matches(class, name, op) {
            mask &= !deque_op_bit(op);
        }
    }
    if value::class_lookup(class, "__bool__").is_none() {
        mask |= DEQUE_BOOL_ABSENT_BIT;
    }
    DEQUE_VALID_MASK.store(mask, AtomicOrdering::Release);
    DEQUE_VALID_EPOCH.store(epoch, AtomicOrdering::Release);
    mask
}

/// Returns the per-thread deque class/mask cache entry, refreshing whichever
/// component changed since the heap generation or class epoch advanced.
fn deque_meta_entry(resolve_mask: bool) -> DequeMetaCache {
    let generation = heap::generation();
    let cached = DEQUE_META_CACHE.with(std::cell::Cell::get);
    if cached.generation == generation && cached.class != 0 {
        if !resolve_mask {
            return cached;
        }
        let epoch = value::class_epoch();
        if cached.mask_epoch == epoch {
            return cached;
        }
    }
    let mut entry = cached;
    if entry.generation != generation {
        entry.generation = generation;
        entry.class = resolve_deque_cached_class(generation);
        entry.mask_epoch = u64::MAX;
    } else if entry.class == 0 {
        // A cached miss may have been resolved by another thread; re-check the
        // shared generation-keyed class pointer instead of the registry.
        entry.class = if DEQUE_CLASS_GEN.load(AtomicOrdering::Acquire) == generation {
            DEQUE_CLASS_PTR.load(AtomicOrdering::Acquire)
        } else {
            resolve_deque_cached_class(generation)
        };
        if entry.class != 0 {
            entry.mask_epoch = u64::MAX;
        }
    }
    if resolve_mask && entry.class != 0 {
        let epoch = value::class_epoch();
        if entry.mask_epoch != epoch {
            let mask = if DEQUE_VALID_EPOCH.load(AtomicOrdering::Acquire) == epoch {
                DEQUE_VALID_MASK.load(AtomicOrdering::Acquire)
            } else {
                resolve_deque_method_mask(epoch)
            };
            entry.mask_epoch = epoch;
            entry.mask = mask;
        }
    }
    DEQUE_META_CACHE.with(|cell| cell.set(entry));
    entry
}

fn deque_methods_mask() -> u64 {
    deque_meta_entry(true).mask
}

fn deque_method_valid(op: DequeOp) -> bool {
    deque_methods_mask() & deque_op_bit(op) != 0
}

fn deque_cached_class() -> Option<i64> {
    let class = deque_meta_entry(false).class;
    (class != 0).then_some(class)
}

/// Exact native deque instance frame, or `None` for a non-instance or any
/// subclass (subclasses stay on the generic method protocol).
#[inline]
fn deque_exact_instance(obj: i64) -> Option<&'static value::InstanceState> {
    let instance = value::as_instance(obj)?;
    let cached = deque_cached_class()?;
    (instance.class == cached).then_some(instance)
}

fn deque_exact_class(obj: i64) -> bool {
    deque_exact_instance(obj).is_some()
}

pub(crate) fn clear_deque_cache() {
    DEQUE_CLASS_PTR.store(0, AtomicOrdering::Relaxed);
    DEQUE_CLASS_GEN.store(u64::MAX, AtomicOrdering::Release);
    DEQUE_VALID_MASK.store(0, AtomicOrdering::Relaxed);
    DEQUE_VALID_EPOCH.store(u64::MAX, AtomicOrdering::Release);
    DEQUE_STATE_CACHE.with(|cell| cell.set(DEQUE_STATE_CACHE_EMPTY));
    DEQUE_META_CACHE.with(|cell| cell.set(DEQUE_META_CACHE_EMPTY));
}

/// Whether `obj` is a deque instance (exact class or subclass). Exact-class
/// instances answer from the generation-keyed pointer cache without touching
/// the registry or walking the MRO.
pub(crate) fn deque_instance(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    let Some(cached) = deque_cached_class() else {
        return false;
    };
    class == cached || value::is_subclass_of(class, cached)
}

pub(crate) fn deque_exact_len(obj: i64) -> Option<i64> {
    let instance = value::as_instance(obj)?;
    let meta = deque_meta_entry(true);
    if meta.class == 0 || instance.class != meta.class {
        return None;
    }
    if meta.mask & deque_op_bit(DequeOp::Len) == 0 {
        return None;
    }
    let length = match deque_state_handle_exact_at(
        &instance.attrs,
        obj,
        meta.generation,
        meta.mask_epoch,
    ) {
        Some(handle) => deque_state_len(handle),
        None => 0,
    };
    Some(ops::int_result(length as i64))
}

/// Fast truthiness for an exact native deque whose native `__len__` is
/// intact and which defines no `__bool__` override. `None` keeps the generic
/// instance protocol (used by subclasses and monkey-patched classes).
pub(crate) fn deque_exact_truthy_instance(
    obj: i64,
    instance: &value::InstanceState,
) -> Option<bool> {
    let meta = deque_meta_entry(true);
    if meta.class == 0 || instance.class != meta.class {
        return None;
    }
    let required = deque_op_bit(DequeOp::Len) | DEQUE_BOOL_ABSENT_BIT;
    if meta.mask & required != required {
        return None;
    }
    // The mask was just validated for the current epoch, so reuse it for the
    // state-handle cache lookup instead of loading the epoch again.
    let Some(handle) = deque_state_handle_exact_at(
        &instance.attrs,
        obj,
        meta.generation,
        meta.mask_epoch,
    ) else {
        return Some(false);
    };
    Some(deque_state_len(handle) != 0)
}

/// [`deque_exact_truthy_instance`] from a tagged value (used by the generic
/// truthiness helpers that do not already hold the instance frame).
pub(crate) fn deque_exact_truthy(obj: i64) -> Option<bool> {
    let instance = value::as_instance(obj)?;
    deque_exact_truthy_instance(obj, instance)
}

pub(crate) fn deque_plain_method(obj: i64, method: &str) -> bool {
    if deque_exact_instance(obj).is_none() {
        return false;
    }
    let Some(op) = deque_op(method) else {
        return false;
    };
    deque_method_valid(op)
}

/// Raw-bytes exact-deque method predicate for `plain_method_receiver_bytes`.
///
/// Answers from the generation/epoch-validated deque meta cache without
/// touching instance attributes, so exact deque calls never probe reserved
/// payload attributes. Subclasses, overridden methods and monkey-patched
/// deque classes fail the exact-class or method-mask check.
#[inline]
pub(crate) fn deque_plain_method_bytes_known(
    instance: &'static value::InstanceState,
    bytes: &[u8],
) -> bool {
    if bytes.is_empty()
        || bytes == b"__class__"
        || bytes == b"__dict__"
        || bytes == b"__flags__"
    {
        return false;
    }
    let Some(op) = deque_op_bytes(bytes) else {
        return false;
    };
    let cached = DEQUE_META_CACHE.with(std::cell::Cell::get);
    if cached.class != 0
        && cached.class != instance.class
        && cached.generation == heap::generation()
    {
        return false;
    }
    let meta = deque_meta_entry(true);
    if meta.class == 0 || meta.class != instance.class {
        return false;
    }
    meta.mask & deque_op_bit(op) != 0
}

/// Whether subscript syntax on `obj` resolves the native deque slot `op`
/// (exact deque or a subclass inheriting the native method). Subclasses that
/// override the slot keep their override path.
pub(crate) fn deque_syntax_slot_native(obj: i64, op: DequeOp) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    let name = match op {
        DequeOp::GetItem => "__getitem__",
        DequeOp::SetItem => "__setitem__",
        DequeOp::DelItem => "__delitem__",
        _ => return false,
    };
    let meta = deque_meta_entry(true);
    if meta.class == 0 || meta.mask & deque_op_bit(op) == 0 {
        return false;
    }
    if class != meta.class && !value::is_subclass_of(class, meta.class) {
        return false;
    }
    deque_native_method_matches(class, name, op)
}

/// Handler and arity of the hottest exact-deque methods for a call-site cache
/// that has already checked the receiver's class and the class epoch.
pub(crate) fn deque_native_plan(
    instance: &'static value::InstanceState,
    name: &[u8],
) -> Option<(crate::core::native_fast::NativeFastHandler, u8, u8)> {
    if !deque_plain_method_bytes_known(instance, name) {
        return None;
    }
    match name {
        b"append" => Some((deque_append_native, 1, 1)),
        b"appendleft" => Some((deque_appendleft_native, 1, 1)),
        b"popleft" => Some((deque_popleft_native, 0, 0)),
        b"pop" => Some((deque_pop_native, 0, 0)),
        _ => None,
    }
}

fn deque_push_native(obj: i64, args: &[i64], left: bool) -> Option<i64> {
    let instance = value::as_instance(obj)?;
    let item = *args.first()?;
    let (generation, epoch) = (heap::generation(), value::class_epoch());
    deque_push_exact_at(obj, instance, item, left, generation, epoch).then_some(NONE)
}

fn deque_append_native(obj: i64, args: &[i64]) -> Option<i64> {
    deque_push_native(obj, args, false)
}

fn deque_appendleft_native(obj: i64, args: &[i64]) -> Option<i64> {
    deque_push_native(obj, args, true)
}

fn deque_popleft_native(obj: i64, _args: &[i64]) -> Option<i64> {
    let instance = value::as_instance(obj)?;
    let (generation, epoch) = (heap::generation(), value::class_epoch());
    Some(deque_popleft_exact(obj, instance, generation, epoch))
}

fn deque_pop_native(obj: i64, _args: &[i64]) -> Option<i64> {
    let instance = value::as_instance(obj)?;
    let (generation, epoch) = (heap::generation(), value::class_epoch());
    Some(deque_pop_exact(obj, instance, NONE, generation, epoch))
}

/// Maps a raw method-name byte slice to its native deque operation without
/// UTF-8 decoding; exposed for the `core::methods` dispatcher's fast path.
fn deque_op_bytes(name: &[u8]) -> Option<DequeOp> {
    Some(match name {
        b"__init__" => DequeOp::Init,
        b"__repr__" => DequeOp::Repr,
        b"__len__" => DequeOp::Len,
        b"__iter__" => DequeOp::Iter,
        b"__reversed__" => DequeOp::Reversed,
        b"__contains__" => DequeOp::Contains,
        b"__getitem__" => DequeOp::GetItem,
        b"__setitem__" => DequeOp::SetItem,
        b"__delitem__" => DequeOp::DelItem,
        b"__eq__" => DequeOp::Eq,
        b"__ne__" => DequeOp::Ne,
        b"__lt__" => DequeOp::Lt,
        b"__le__" => DequeOp::Le,
        b"__gt__" => DequeOp::Gt,
        b"__ge__" => DequeOp::Ge,
        b"__add__" => DequeOp::Add,
        b"__iadd__" => DequeOp::IAdd,
        b"__mul__" => DequeOp::Mul,
        b"__rmul__" => DequeOp::RMul,
        b"__imul__" => DequeOp::IMul,
        b"__copy__" => DequeOp::Copy,
        b"__reduce__" => DequeOp::Reduce,
        b"__setattr__" => DequeOp::SetAttr,
        b"append" => DequeOp::Append,
        b"appendleft" => DequeOp::AppendLeft,
        b"extend" => DequeOp::Extend,
        b"extendleft" => DequeOp::ExtendLeft,
        b"popleft" => DequeOp::PopLeft,
        b"pop" => DequeOp::Pop,
        b"clear" => DequeOp::Clear,
        b"count" => DequeOp::Count,
        b"index" => DequeOp::Index,
        b"insert" => DequeOp::Insert,
        b"remove" => DequeOp::Remove,
        b"rotate" => DequeOp::Rotate,
        b"reverse" => DequeOp::Reverse,
        b"copy" => DequeOp::Copy,
        _ => return None,
    })
}

/// Raw-name fast dispatch for an exact native deque instance.
///
/// Returns `None` for subclasses, missing/overridden methods and arity
/// mismatches so the generic method protocol reports the exact Python
/// behaviour.
pub(crate) fn deque_try_call_bytes(
    obj: i64,
    name: &[u8],
    argc: usize,
    argv: *const i64,
) -> Option<i64> {
    let instance = deque_exact_instance(obj)?;
    deque_try_call_bytes_known(obj, instance, name, argc, argv)
}

/// Raw-name fast dispatch for an exact native deque whose instance frame the
/// caller already resolved. The hottest operations (`append`, `appendleft`,
/// `popleft`, `pop`) bypass the argument buffer copy and generic operation
/// dispatch entirely; every other operation shares the raw-name path.
pub(crate) fn deque_try_call_bytes_known(
    obj: i64,
    instance: &'static value::InstanceState,
    name: &[u8],
    argc: usize,
    argv: *const i64,
) -> Option<i64> {
    let meta = deque_meta_entry(true);
    if meta.class == 0 || instance.class != meta.class {
        return None;
    }
    let mask = meta.mask;
    let generation = meta.generation;
    let epoch = meta.mask_epoch;
    match name {
        b"append"
            if argc == 1
                && !argv.is_null()
                && mask & deque_op_bit(DequeOp::Append) != 0 =>
        {
            // SAFETY: argc is 1 and argv is non-null per the ABI contract.
            let item = unsafe { *argv };
            let ok = deque_push_exact_at(obj, instance, item, false, generation, epoch);
            return Some(if ok {
                NONE
            } else {
                type_error("deque operation on a non-deque object")
            });
        }
        b"appendleft"
            if argc == 1
                && !argv.is_null()
                && mask & deque_op_bit(DequeOp::AppendLeft) != 0 =>
        {
            // SAFETY: argc is 1 and argv is non-null per the ABI contract.
            let item = unsafe { *argv };
            let ok = deque_push_exact_at(obj, instance, item, true, generation, epoch);
            return Some(if ok {
                NONE
            } else {
                type_error("deque operation on a non-deque object")
            });
        }
        b"popleft" if argc == 0 && mask & deque_op_bit(DequeOp::PopLeft) != 0 => {
            return Some(deque_popleft_exact(obj, instance, generation, epoch));
        }
        b"pop"
            if argc <= 1
                && (argc == 0 || !argv.is_null())
                && mask & deque_op_bit(DequeOp::Pop) != 0 =>
        {
            let index = if argc == 0 {
                NONE
            } else {
                // SAFETY: argc is 1 and argv is non-null per the ABI contract.
                unsafe { *argv }
            };
            return Some(deque_pop_exact(obj, instance, index, generation, epoch));
        }
        _ => {}
    }
    let op = deque_op_bytes(name)?;
    if mask & deque_op_bit(op) == 0 {
        return None;
    }
    if !deque_arity_matches(op, argc) {
        return None;
    }
    if argc > 0 && argv.is_null() {
        return None;
    }
    // Every deque operation accepted above takes at most three arguments
    // besides `self`, so the call buffer fits on the stack without allocating.
    let mut call_args = [NONE; 4];
    call_args[0] = obj;
    if argc > 0 {
        if argc >= call_args.len() {
            return None;
        }
        // SAFETY: argc and argv come from the method binder's argv buffer.
        let rest = unsafe { std::slice::from_raw_parts(argv, argc) };
        call_args[1..=argc].copy_from_slice(rest);
    }
    Some(deque_call_known(op, &call_args[..argc + 1], Some(instance)))
}

pub(crate) fn deque_try_call(
    obj: i64,
    method: &str,
    argc: usize,
    argv: *const i64,
) -> Option<i64> {
    deque_try_call_bytes(obj, method.as_bytes(), argc, argv)
}

/// Identity-stable `collections.deque` class.
pub(crate) fn deque_class() -> i64 {
    if let Some(cached) = deque_cached_class() {
        return cached;
    }
    const KEY: &str = "collections.deque.class";
    let self_only = || vec![deque_param("self", ParamKind::Positional, false)];
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    // `__init__(self, iterable=(), maxlen=None)`: both trailing parameters bind
    // by keyword like CPython's C constructor.
    let init = value::native_function_new("collections", "deque.__init__", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            deque_param("self", ParamKind::Positional, false),
            deque_param("iterable", ParamKind::Positional, true),
            deque_param("maxlen", ParamKind::Positional, true),
        ],
    );
    value::function_set_full_entry(init, deque_init_entry as *const () as usize);
    methods.push(("__init__".to_string(), init, MethodKind::Normal));
    let specs: Vec<(&'static str, Vec<ParamMeta>, usize)> = vec![
        (
            "__repr__",
            self_only(),
            deque_repr_entry as *const () as usize,
        ),
        (
            "__len__",
            self_only(),
            deque_len_entry as *const () as usize,
        ),
        (
            "__iter__",
            self_only(),
            deque_iter_entry as *const () as usize,
        ),
        (
            "__reversed__",
            self_only(),
            deque_reversed_entry as *const () as usize,
        ),
        (
            "__contains__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            deque_contains_entry as *const () as usize,
        ),
        (
            "__getitem__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("index", ParamKind::PosOnly, false),
            ],
            deque_getitem_entry as *const () as usize,
        ),
        (
            "__setitem__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("index", ParamKind::PosOnly, false),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            deque_setitem_entry as *const () as usize,
        ),
        (
            "__delitem__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("index", ParamKind::PosOnly, false),
            ],
            deque_delitem_entry as *const () as usize,
        ),
        (
            "__eq__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_eq_entry as *const () as usize,
        ),
        (
            "__ne__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_ne_entry as *const () as usize,
        ),
        (
            "__lt__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_lt_entry as *const () as usize,
        ),
        (
            "__le__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_le_entry as *const () as usize,
        ),
        (
            "__gt__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_gt_entry as *const () as usize,
        ),
        (
            "__ge__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_ge_entry as *const () as usize,
        ),
        (
            "__add__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_add_entry as *const () as usize,
        ),
        (
            "__iadd__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("other", ParamKind::PosOnly, false),
            ],
            deque_iadd_entry as *const () as usize,
        ),
        (
            "__mul__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("n", ParamKind::PosOnly, false),
            ],
            deque_mul_entry as *const () as usize,
        ),
        (
            "__rmul__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("n", ParamKind::PosOnly, false),
            ],
            deque_rmul_entry as *const () as usize,
        ),
        (
            "__imul__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("n", ParamKind::PosOnly, false),
            ],
            deque_imul_entry as *const () as usize,
        ),
        (
            "__copy__",
            self_only(),
            deque_copy_entry as *const () as usize,
        ),
        (
            "__reduce__",
            self_only(),
            deque_reduce_entry as *const () as usize,
        ),
        (
            "__setattr__",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("name", ParamKind::PosOnly, false),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            deque_setattr_entry as *const () as usize,
        ),
        (
            "append",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("item", ParamKind::PosOnly, false),
            ],
            deque_append_entry as *const () as usize,
        ),
        (
            "appendleft",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("item", ParamKind::PosOnly, false),
            ],
            deque_appendleft_entry as *const () as usize,
        ),
        (
            "extend",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("iterable", ParamKind::PosOnly, false),
            ],
            deque_extend_entry as *const () as usize,
        ),
        (
            "extendleft",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("iterable", ParamKind::PosOnly, false),
            ],
            deque_extendleft_entry as *const () as usize,
        ),
        (
            "popleft",
            self_only(),
            deque_popleft_entry as *const () as usize,
        ),
        (
            "pop",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("index", ParamKind::PosOnly, true),
            ],
            deque_pop_entry as *const () as usize,
        ),
        (
            "clear",
            self_only(),
            deque_clear_entry as *const () as usize,
        ),
        (
            "count",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            deque_count_entry as *const () as usize,
        ),
        (
            "index",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("value", ParamKind::PosOnly, false),
                deque_param("start", ParamKind::PosOnly, true),
                deque_param("stop", ParamKind::PosOnly, true),
            ],
            deque_index_entry as *const () as usize,
        ),
        (
            "insert",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("index", ParamKind::PosOnly, false),
                deque_param("object", ParamKind::PosOnly, false),
            ],
            deque_insert_entry as *const () as usize,
        ),
        (
            "remove",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            deque_remove_entry as *const () as usize,
        ),
        (
            "rotate",
            vec![
                deque_param("self", ParamKind::Positional, false),
                deque_param("n", ParamKind::PosOnly, true),
            ],
            deque_rotate_entry as *const () as usize,
        ),
        (
            "reverse",
            self_only(),
            deque_reverse_entry as *const () as usize,
        ),
        ("copy", self_only(), deque_copy_entry as *const () as usize),
    ];
    for (name, params, entry) in specs {
        methods.push(deque_method(name, params, entry));
    }
    let repr_attrs = take_repr(&mut methods);
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let repr_values: Vec<i64> = repr_attrs.iter().map(|(_, function)| *function).collect();
    let repr_roots = heap::root_values(&repr_values);
    // CPython registers `deque` with `MutableSequence` in
    // `collections/__init__.py`; the native class records the same edge.
    let base = crate::modules::collections_abc::constant("MutableSequence");
    let base_roots = heap::root_values(&[base]);
    let class = value::class_new_full("deque".to_string(), base, methods, repr_attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(base_roots);
    heap::release_roots(repr_roots);
    heap::release_roots(method_roots);
    let generation = heap::generation();
    DEQUE_CLASS_PTR.store(class, AtomicOrdering::Relaxed);
    DEQUE_CLASS_GEN.store(generation, AtomicOrdering::Release);
    DEQUE_META_CACHE.with(|cell| {
        let mut entry = cell.get();
        entry.generation = generation;
        entry.class = class;
        entry.mask_epoch = u64::MAX;
        cell.set(entry);
    });
    class
}

// -------------------------------------------------------------------------
// `collections.ChainMap`
// -------------------------------------------------------------------------

/// Public instance attribute holding the list of chained mappings.
const CHAINMAP_MAPS_ATTR: &str = "maps";

fn chainmap_instance(obj: i64) -> bool {
    value::instance_class_value(obj)
        .is_some_and(|class| value::is_subclass_of(class, chainmap_class()))
}

fn chainmap_maps(obj: i64) -> Vec<i64> {
    value::instance_attr(obj, CHAINMAP_MAPS_ATTR)
        .and_then(value::as_list)
        .map(|maps| maps.to_vec())
        .unwrap_or_default()
}

fn chainmap_set_maps(obj: i64, maps: Vec<i64>) {
    let list = value::list_new(maps);
    let roots = heap::root_values(std::slice::from_ref(&list));
    value::instance_setattr(obj, CHAINMAP_MAPS_ATTR.to_string(), list);
    heap::release_roots(roots);
}

fn chainmap_has(map: i64, key: i64) -> bool {
    value::mapping_pairs(map).is_some_and(|pairs| container::dict_find(pairs, key).is_some())
}

/// Unique keys in CPython's `ChainMap.__iter__` order.
///
/// The reference implementation iterates the maps in reverse (`for mapping in
/// reversed(self.maps)`) so lookups still prefer the first map while the key
/// order starts with the last map's keys.
fn chainmap_keys(obj: i64) -> Vec<i64> {
    let mut keys: Vec<i64> = Vec::new();
    for map in chainmap_maps(obj).into_iter().rev() {
        if let Some(pairs) = value::mapping_pairs(map) {
            for (key, _) in pairs {
                if !keys
                    .iter()
                    .any(|existing| container::equals(*existing, *key) || exc::pending())
                {
                    heap::root_values(&[*key]);
                    keys.push(*key);
                }
                if exc::pending() {
                    return keys;
                }
            }
        }
    }
    keys
}

fn chainmap_lookup(obj: i64, key: i64) -> Option<i64> {
    for map in chainmap_maps(obj) {
        if chainmap_has(map, key) {
            let found = container::subscript(map, key);
            if exc::pending() {
                return None;
            }
            return Some(found);
        }
    }
    None
}

fn chainmap_items(obj: i64) -> Vec<(i64, i64)> {
    let mut items: Vec<(i64, i64)> = Vec::new();
    for key in chainmap_keys(obj) {
        if let Some(found) = chainmap_lookup(obj, key) {
            items.push((key, found));
        }
    }
    items
}

fn chainmap_new(class: i64, maps: Vec<i64>) -> i64 {
    let instance = value::instance_new(class);
    chainmap_set_maps(instance, maps);
    instance
}

fn chainmap_class_of(obj: i64) -> i64 {
    value::instance_class_value(obj).unwrap_or_else(chainmap_class)
}

/// Unique sentinel for an omitted `ChainMap.pop` default, so an explicit
/// `None` stays distinguishable from "no default given".
fn chainmap_missing() -> i64 {
    const KEY: &str = "collections.ChainMap.missing";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let missing = value::namespace_new(Vec::new());
    globals::registry_set(KEY, missing);
    missing
}

#[derive(Clone, Copy)]
enum ChainOp {
    Init,
    Repr,
    Eq,
    Len,
    Iter,
    Contains,
    Bool,
    GetItem,
    SetItem,
    DelItem,
    Get,
    Keys,
    Values,
    Items,
    Pop,
    PopItem,
    SetDefault,
    Clear,
    Copy,
    NewChild,
    Parents,
    FromKeys,
}

fn chainmap_call(op: ChainOp, args: &[i64]) -> i64 {
    if matches!(op, ChainOp::FromKeys) {
        let Some(&class) = args.first() else {
            return type_error("ChainMap.fromkeys() missing required argument 'cls'");
        };
        let Some(&iterable) = args.get(1) else {
            return type_error("ChainMap.fromkeys() missing required argument 'iterable'");
        };
        let item = args.get(2).copied().unwrap_or(NONE);
        let iterator = iter::iter_of(iterable);
        if exc::pending() {
            return NONE;
        }
        let mut pairs: Vec<(i64, i64)> = Vec::new();
        loop {
            let mut key = NONE;
            let status = iter::iter_next(iterator, &mut key);
            if exc::pending() {
                return NONE;
            }
            if status == 0 {
                break;
            }
            heap::root_values(&[key, item]);
            match container::dict_find(&pairs, key) {
                Some(position) => pairs[position].1 = item,
                None => pairs.push((key, item)),
            }
        }
        let map = value::dict_new(pairs);
        let roots = heap::root_values(std::slice::from_ref(&map));
        let instance = value::instance_new(class);
        chainmap_set_maps(instance, vec![map]);
        heap::release_roots(roots);
        return instance;
    }
    let Some(&obj) = args.first() else {
        return type_error("ChainMap method missing required argument 'self'");
    };
    if !chainmap_instance(obj) {
        return type_error(&format!(
            "descriptor for 'ChainMap' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        ));
    }
    match op {
        ChainOp::Init => {
            let sources = args
                .get(1)
                .and_then(|value| value::as_list(*value))
                .map(|maps| maps.to_vec())
                .unwrap_or_default();
            let mut maps = sources;
            if maps.is_empty() {
                maps.push(value::dict_new(Vec::new()));
            }
            chainmap_set_maps(obj, maps);
            NONE
        }
        ChainOp::Repr => {
            let maps = chainmap_maps(obj);
            if maps.is_empty() {
                return value::str_alloc("ChainMap({})".to_string());
            }
            let rendered: Vec<String> = maps.iter().map(|map| value::repr(*map)).collect();
            value::str_alloc(format!("ChainMap({})", rendered.join(", ")))
        }
        ChainOp::Eq => {
            let Some(&other) = args.get(1) else {
                return value::NOT_IMPLEMENTED;
            };
            if value::mapping_pairs(other).is_none() {
                return value::NOT_IMPLEMENTED;
            }
            let ours = value::dict_new(chainmap_items(obj));
            value::bool_value(container::equals(ours, other))
        }
        ChainOp::Len => ops::int_result(chainmap_keys(obj).len() as i64),
        ChainOp::Iter => iter::iter_new(value::list_new(chainmap_keys(obj))),
        ChainOp::Contains => {
            let Some(&key) = args.get(1) else {
                return value::FALSE;
            };
            value::bool_value(chainmap_maps(obj).iter().any(|map| chainmap_has(*map, key)))
        }
        ChainOp::Bool => value::bool_value(!chainmap_keys(obj).is_empty()),
        ChainOp::GetItem => {
            let Some(&key) = args.get(1) else {
                return type_error("ChainMap.__getitem__() missing required argument 'key'");
            };
            match chainmap_lookup(obj, key) {
                Some(found) => found,
                None => exc::raise_key_error(key),
            }
        }
        ChainOp::SetItem => {
            let (Some(&key), Some(&item)) = (args.get(1), args.get(2)) else {
                return type_error("ChainMap.__setitem__() requires a key and a value");
            };
            let Some(&first) = chainmap_maps(obj).first() else {
                return type_error("ChainMap has no maps");
            };
            container::subscript_set(first, key, item)
        }
        ChainOp::DelItem => {
            let Some(&key) = args.get(1) else {
                return type_error("ChainMap.__delitem__() missing required argument 'key'");
            };
            for map in chainmap_maps(obj) {
                if chainmap_has(map, key) {
                    return container::delete_subscript(map, key);
                }
            }
            exc::raise_key_error(key)
        }
        ChainOp::Get => {
            let Some(&key) = args.get(1) else {
                return type_error("ChainMap.get() missing required argument 'key'");
            };
            let default = args.get(2).copied().unwrap_or(NONE);
            chainmap_lookup(obj, key).unwrap_or(default)
        }
        ChainOp::Keys => iter::iter_new(value::list_new(chainmap_keys(obj))),
        ChainOp::Values => {
            let values: Vec<i64> = chainmap_items(obj).into_iter().map(|(_, v)| v).collect();
            iter::iter_new(value::list_new(values))
        }
        ChainOp::Items => {
            let items: Vec<i64> = chainmap_items(obj)
                .into_iter()
                .map(|(key, value)| value::tuple_new(vec![key, value]))
                .collect();
            iter::iter_new(value::list_new(items))
        }
        ChainOp::Pop => {
            let Some(&key) = args.get(1) else {
                return type_error("ChainMap.pop() missing required argument 'key'");
            };
            for map in chainmap_maps(obj) {
                if chainmap_has(map, key) {
                    let popped = container::subscript(map, key);
                    if exc::pending() {
                        return NONE;
                    }
                    container::delete_subscript(map, key);
                    if exc::pending() {
                        return NONE;
                    }
                    return popped;
                }
            }
            match args.get(2).copied() {
                Some(default) if default != chainmap_missing() => default,
                _ => exc::raise_key_error(key),
            }
        }
        ChainOp::PopItem => {
            let Some(&first) = chainmap_maps(obj).first() else {
                return exc::raise_with_message(KEY_ERROR, "popitem(): dictionary is empty");
            };
            let last = value::mapping_pairs(first).and_then(|pairs| pairs.last().copied());
            let Some((key, item)) = last else {
                return exc::raise_with_message(KEY_ERROR, "popitem(): dictionary is empty");
            };
            let roots = heap::root_values(&[key, item]);
            container::delete_subscript(first, key);
            heap::release_roots(roots);
            value::tuple_new(vec![key, item])
        }
        ChainOp::SetDefault => {
            let Some(&key) = args.get(1) else {
                return type_error("ChainMap.setdefault() missing required argument 'key'");
            };
            let default = args.get(2).copied().unwrap_or(NONE);
            if let Some(found) = chainmap_lookup(obj, key) {
                return found;
            }
            let Some(&first) = chainmap_maps(obj).first() else {
                return type_error("ChainMap has no maps");
            };
            container::subscript_set(first, key, default);
            default
        }
        ChainOp::Clear => {
            let Some(&first) = chainmap_maps(obj).first() else {
                return NONE;
            };
            let keys: Vec<i64> = value::mapping_pairs(first)
                .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
                .unwrap_or_default();
            for key in keys {
                container::delete_subscript(first, key);
                if exc::pending() {
                    return NONE;
                }
            }
            NONE
        }
        ChainOp::Copy => {
            let class = chainmap_class_of(obj);
            chainmap_new(class, chainmap_maps(obj))
        }
        ChainOp::NewChild => {
            let source = args.get(1).copied().unwrap_or(NONE);
            let kwargs = args.get(2).copied().unwrap_or(NONE);
            let mut maps = Vec::new();
            let child = if source == NONE {
                value::dict_new(Vec::new())
            } else {
                source
            };
            let roots = heap::root_values(std::slice::from_ref(&child));
            if let Some(pairs) = value::mapping_pairs(kwargs) {
                let entries = pairs.to_vec();
                for (key, item) in entries {
                    container::subscript_set(child, key, item);
                }
            }
            maps.push(child);
            maps.extend(chainmap_maps(obj));
            let class = chainmap_class_of(obj);
            let instance = value::instance_new(class);
            chainmap_set_maps(instance, maps);
            heap::release_roots(roots);
            instance
        }
        ChainOp::Parents => {
            let maps = chainmap_maps(obj);
            let class = chainmap_class_of(obj);
            let parents = maps.into_iter().skip(1).collect();
            chainmap_new(class, parents)
        }
        ChainOp::FromKeys => value::NOT_IMPLEMENTED,
    }
}

macro_rules! chain_entry {
    ($entry:ident, $op:expr, $arity:expr) => {
        extern "C" fn $entry(argv: *const i64) -> i64 {
            // SAFETY: the binder passes exactly the signature length.
            let args = unsafe { std::slice::from_raw_parts(argv, $arity) };
            chainmap_call($op, args)
        }
    };
}

chain_entry!(chain_init_entry, ChainOp::Init, 2);
chain_entry!(chain_repr_entry, ChainOp::Repr, 1);
chain_entry!(chain_eq_entry, ChainOp::Eq, 2);
chain_entry!(chain_len_entry, ChainOp::Len, 1);
chain_entry!(chain_iter_entry, ChainOp::Iter, 1);
chain_entry!(chain_contains_entry, ChainOp::Contains, 2);
chain_entry!(chain_bool_entry, ChainOp::Bool, 1);
chain_entry!(chain_getitem_entry, ChainOp::GetItem, 2);
chain_entry!(chain_setitem_entry, ChainOp::SetItem, 3);
chain_entry!(chain_delitem_entry, ChainOp::DelItem, 2);
chain_entry!(chain_get_entry, ChainOp::Get, 3);
chain_entry!(chain_keys_entry, ChainOp::Keys, 1);
chain_entry!(chain_values_entry, ChainOp::Values, 1);
chain_entry!(chain_items_entry, ChainOp::Items, 1);
chain_entry!(chain_pop_entry, ChainOp::Pop, 3);
chain_entry!(chain_popitem_entry, ChainOp::PopItem, 1);
chain_entry!(chain_setdefault_entry, ChainOp::SetDefault, 3);
chain_entry!(chain_clear_entry, ChainOp::Clear, 1);
chain_entry!(chain_copy_entry, ChainOp::Copy, 1);
chain_entry!(chain_new_child_entry, ChainOp::NewChild, 3);
chain_entry!(chain_parents_entry, ChainOp::Parents, 1);
chain_entry!(chain_fromkeys_entry, ChainOp::FromKeys, 3);

fn chainmap_native_name(name: &str) -> &'static str {
    match name {
        "__init__" => "ChainMap.__init__",
        "__repr__" => "ChainMap.__repr__",
        "__eq__" => "ChainMap.__eq__",
        "__len__" => "ChainMap.__len__",
        "__iter__" => "ChainMap.__iter__",
        "__contains__" => "ChainMap.__contains__",
        "__bool__" => "ChainMap.__bool__",
        "__getitem__" => "ChainMap.__getitem__",
        "__setitem__" => "ChainMap.__setitem__",
        "__delitem__" => "ChainMap.__delitem__",
        "get" => "ChainMap.get",
        "keys" => "ChainMap.keys",
        "values" => "ChainMap.values",
        "items" => "ChainMap.items",
        "pop" => "ChainMap.pop",
        "popitem" => "ChainMap.popitem",
        "setdefault" => "ChainMap.setdefault",
        "clear" => "ChainMap.clear",
        "copy" => "ChainMap.copy",
        "new_child" => "ChainMap.new_child",
        "parents" => "ChainMap.parents",
        "fromkeys" => "ChainMap.fromkeys",
        _ => "ChainMap.method",
    }
}

fn chainmap_method(
    name: &'static str,
    kind: MethodKind,
    params: Vec<ParamMeta>,
    entry: usize,
) -> (String, i64, MethodKind) {
    let function =
        value::native_function_new("collections", chainmap_native_name(name), params.len());
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry);
    (name.to_string(), function, kind)
}

/// Identity-stable `collections.ChainMap` class.
pub(crate) fn chainmap_class() -> i64 {
    const KEY: &str = "collections.ChainMap.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let this = || deque_param("self", ParamKind::Positional, false);
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    let key_param = || deque_param("key", ParamKind::PosOnly, false);
    let specs: Vec<(&'static str, MethodKind, Vec<ParamMeta>, usize)> = vec![
        (
            "__init__",
            MethodKind::Normal,
            vec![this(), deque_param("maps", ParamKind::VarArg, false)],
            chain_init_entry as *const () as usize,
        ),
        (
            "__repr__",
            MethodKind::Normal,
            vec![this()],
            chain_repr_entry as *const () as usize,
        ),
        (
            "__eq__",
            MethodKind::Normal,
            vec![this(), deque_param("other", ParamKind::PosOnly, false)],
            chain_eq_entry as *const () as usize,
        ),
        (
            "__len__",
            MethodKind::Normal,
            vec![this()],
            chain_len_entry as *const () as usize,
        ),
        (
            "__iter__",
            MethodKind::Normal,
            vec![this()],
            chain_iter_entry as *const () as usize,
        ),
        (
            "__contains__",
            MethodKind::Normal,
            vec![this(), key_param()],
            chain_contains_entry as *const () as usize,
        ),
        (
            "__bool__",
            MethodKind::Normal,
            vec![this()],
            chain_bool_entry as *const () as usize,
        ),
        (
            "__getitem__",
            MethodKind::Normal,
            vec![this(), key_param()],
            chain_getitem_entry as *const () as usize,
        ),
        (
            "__setitem__",
            MethodKind::Normal,
            vec![
                this(),
                key_param(),
                deque_param("value", ParamKind::PosOnly, false),
            ],
            chain_setitem_entry as *const () as usize,
        ),
        (
            "__delitem__",
            MethodKind::Normal,
            vec![this(), key_param()],
            chain_delitem_entry as *const () as usize,
        ),
        (
            "get",
            MethodKind::Normal,
            vec![
                this(),
                key_param(),
                deque_param("default", ParamKind::PosOnly, true),
            ],
            chain_get_entry as *const () as usize,
        ),
        (
            "keys",
            MethodKind::Normal,
            vec![this()],
            chain_keys_entry as *const () as usize,
        ),
        (
            "values",
            MethodKind::Normal,
            vec![this()],
            chain_values_entry as *const () as usize,
        ),
        (
            "items",
            MethodKind::Normal,
            vec![this()],
            chain_items_entry as *const () as usize,
        ),
        (
            "pop",
            MethodKind::Normal,
            vec![
                this(),
                key_param(),
                ParamMeta {
                    name: "default".to_string(),
                    kind: ParamKind::PosOnly,
                    default: Some(chainmap_missing()),
                },
            ],
            chain_pop_entry as *const () as usize,
        ),
        (
            "popitem",
            MethodKind::Normal,
            vec![this()],
            chain_popitem_entry as *const () as usize,
        ),
        (
            "setdefault",
            MethodKind::Normal,
            vec![
                this(),
                key_param(),
                deque_param("default", ParamKind::PosOnly, true),
            ],
            chain_setdefault_entry as *const () as usize,
        ),
        (
            "clear",
            MethodKind::Normal,
            vec![this()],
            chain_clear_entry as *const () as usize,
        ),
        (
            "copy",
            MethodKind::Normal,
            vec![this()],
            chain_copy_entry as *const () as usize,
        ),
        (
            "new_child",
            MethodKind::Normal,
            vec![
                this(),
                deque_param("m", ParamKind::Positional, true),
                deque_param("kwargs", ParamKind::KwArg, false),
            ],
            chain_new_child_entry as *const () as usize,
        ),
        (
            "parents",
            MethodKind::Property,
            vec![this()],
            chain_parents_entry as *const () as usize,
        ),
        (
            "fromkeys",
            MethodKind::Classmethod,
            vec![
                deque_param("cls", ParamKind::Positional, false),
                deque_param("iterable", ParamKind::PosOnly, false),
                deque_param("value", ParamKind::PosOnly, true),
            ],
            chain_fromkeys_entry as *const () as usize,
        ),
    ];
    for (name, kind, params, entry) in specs {
        methods.push(chainmap_method(name, kind, params, entry));
    }
    let repr_attrs = take_repr(&mut methods);
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let repr_values: Vec<i64> = repr_attrs.iter().map(|(_, function)| *function).collect();
    let repr_roots = heap::root_values(&repr_values);
    let base = crate::modules::collections_abc::constant("MutableMapping");
    let base_roots = heap::root_values(&[base]);
    let class = value::class_new_full("ChainMap".to_string(), base, methods, repr_attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(base_roots);
    heap::release_roots(repr_roots);
    heap::release_roots(method_roots);
    class
}

pub(crate) fn collections_abc_module() -> i64 {
    registry_lookup("collections.abc")
        .unwrap_or_else(|| value::module_value("collections.abc".to_string()))
}

/// Cached `collections.defaultdict` class value.
///
/// The constructor call still lowers to the module's `defaultdict` function
/// (`collections::defaultdict_function`), but the *value* the module exposes
/// must be a class carrying a `__repr__` member: `pprint` reads
/// `_collections.defaultdict.__repr__` and compares it with
/// `type(defaultdict_instance).__repr__`. The cached class is the very value
/// `type()` reports for a defaultdict, and the `__repr__` attribute is stored
/// as plain data, so both reads share one identity.
fn collections_defaultdict_class() -> i64 {
    const KEY: &str = "collections.defaultdict.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // Use the exact class value `type()` reports for a defaultdict, so
    // `type(value) is collections.defaultdict` holds. A probe materialises the
    // value layer's cached class; the probe itself is released normally.
    let probe = value::defaultdict_new(NONE, Vec::new());
    let probe_roots = heap::root_values(&[probe]);
    let class = value::type_class(probe);
    heap::release_roots(probe_roots);
    let repr = value::native_function_new("collections", "defaultdict.__repr__", 1);
    repr_attr_signature(repr, defaultdict_repr_entry as *const () as usize);
    let copy = value::native_function_new("collections", "defaultdict.__copy__", 1);
    repr_attr_signature(copy, defaultdict_copy_entry as *const () as usize);
    let reduce = value::native_function_new("collections", "defaultdict.__reduce__", 1);
    repr_attr_signature(reduce, defaultdict_reduce_entry as *const () as usize);
    let roots = heap::root_values(&[repr, copy, reduce, class]);
    let _ = value::class_set_attr(class, "__repr__".to_string(), repr);
    let _ = value::class_set_attr(class, "__copy__".to_string(), copy);
    let _ = value::class_set_attr(class, "__reduce__".to_string(), reduce);
    globals::registry_set(KEY, class);
    heap::release_roots(roots);
    class
}

/// `defaultdict.__repr__` stored as a class attribute (a stable identity for
/// `pprint`'s dispatch table). The base storage value renders itself; a
/// subclass instance is an ordinary attribute-bag object and is rendered here
/// without re-entering `value::repr`.
extern "C" fn defaultdict_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the receiver.
    let obj = unsafe { *argv };
    if value::as_defaultdict(obj).is_some() {
        return value::str_alloc(value::repr(obj));
    }
    let name = value::instance_class_name(obj).unwrap_or("defaultdict");
    let factory = value::instance_attr(obj, "default_factory").unwrap_or(NONE);
    let factory_text = if factory == NONE {
        "None".to_string()
    } else {
        value::repr(factory)
    };
    value::str_alloc(format!("{name}({factory_text}, {{}})"))
}

/// `defaultdict.__copy__`: a shallow copy keeping the factory.
extern "C" fn defaultdict_copy_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the receiver.
    defaultdict_copy_value(unsafe { *argv })
}

fn defaultdict_copy_value(obj: i64) -> i64 {
    let Some((pairs, factory)) = value::as_defaultdict(obj) else {
        return type_error("descriptor '__copy__' for 'defaultdict' objects doesn't apply");
    };
    let pairs = pairs.to_vec();
    let roots = heap::root_values(&[factory]);
    let result = value::defaultdict_new(factory, pairs);
    heap::release_roots(roots);
    result
}

/// `defaultdict.__reduce__`: `(type(self), (factory, dict(self)))`.
extern "C" fn defaultdict_reduce_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the receiver.
    defaultdict_reduce_value(unsafe { *argv })
}

fn defaultdict_reduce_ex_value(obj: i64) -> i64 {
    let Some((pairs, factory)) = value::as_defaultdict(obj) else {
        return exc::raise_with_message(TYPE_ERROR, "cannot pickle 'instance' object");
    };
    let class = value::type_class(obj);
    let pairs = pairs.to_vec();
    let roots = heap::root_values(&[class, factory]);
    let args = value::tuple_new(vec![factory]);
    let args_roots = heap::root_values(&[args]);
    let items: Vec<i64> = pairs
        .iter()
        .map(|(key, item)| value::tuple_new(vec![*key, *item]))
        .collect();
    let items_roots = heap::root_values(&items);
    let dictiter = crate::core::iter::iter_new(value::list_new(items));
    let dictiter_roots = heap::root_values(&[dictiter]);
    let result = value::tuple_new(vec![class, args, value::NONE, value::NONE, dictiter]);
    heap::release_roots(dictiter_roots);
    heap::release_roots(items_roots);
    heap::release_roots(args_roots);
    heap::release_roots(roots);
    result
}

fn defaultdict_reduce_value(obj: i64) -> i64 {
    let Some((pairs, factory)) = value::as_defaultdict(obj) else {
        return exc::raise_with_message(TYPE_ERROR, "cannot pickle 'instance' object");
    };
    let class = value::type_class(obj);
    let pairs = pairs.to_vec();
    let roots = heap::root_values(&[class, factory]);
    let dict = value::dict_new(pairs);
    let dict_roots = heap::root_values(&[dict]);
    let args = value::tuple_new(vec![factory, dict]);
    let args_roots = heap::root_values(&[args]);
    let result = value::tuple_new(vec![class, args]);
    heap::release_roots(args_roots);
    heap::release_roots(dict_roots);
    heap::release_roots(roots);
    result
}

/// Instance `__repr__` bodies for the placeholder `collections` classes.
///
/// The class attributes are stored as plain data, so a read through the class
/// returns the same function value (the shape `pprint` keys its dispatch table
/// by). Calling that value directly re-enters the module dispatcher, so the
/// real `deque`/`ChainMap` renderers are wired back here as well.
fn collections_repr_call(function: &str, args: &[i64]) -> Option<i64> {
    match function {
        // Direct module-level calls of the stored `__repr__` functions bypass
        // the receiver binder; render the actual receiver instead of a fixed
        // placeholder.
        "defaultdict.__repr__" | "deque.__repr__" | "ChainMap.__repr__" => {
            let Some(&obj) = args.first() else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__repr__' needs an argument",
                ));
            };
            Some(value::str_alloc(value::repr(obj)))
        }
        // `copy.copy` reads `cls.__copy__` and calls it with the receiver;
        // pickle reads `x.__reduce__()`. Both spellings reach the same body.
        "defaultdict.__copy__" => {
            let Some(&obj) = args.first() else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__copy__' needs an argument",
                ));
            };
            Some(defaultdict_copy_value(obj))
        }
        "defaultdict.__reduce__" => {
            let Some(&obj) = args.first() else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__reduce__' needs an argument",
                ));
            };
            Some(defaultdict_reduce_value(obj))
        }
        _ => None,
    }
}

mod specs;

/// `UserString.__hash__` shares the supplemental table even though it is the
/// only member outside `deque`; the central spec table has no entry for it.
static USERSTRING_HASH_SPEC: stdlib::FunctionSpec = native_member("UserString.__hash__", 1, 1);

/// `UserList`'s ordering methods.
///
/// Like the comparison operators on `deque`, the operator machinery calls the
/// class's native function value through the module dispatcher instead of the
/// class binder, so each body needs an arity entry the central spec table does
/// not carry.
static USERLIST_ORDER_SPECS: &[stdlib::FunctionSpec] = &[
    native_member("UserList.__lt__", 2, 2),
    native_member("UserList.__le__", 2, 2),
    native_member("UserList.__gt__", 2, 2),
    native_member("UserList.__ge__", 2, 2),
];

/// `ModuleDef.function_spec` for `collections`: native bodies implemented in
/// this file (`deque`'s whole surface, `UserString.__hash__` and `UserList`'s
/// ordering methods) first, then the supplemental table in `specs`.
fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    if name == USERSTRING_HASH_SPEC.name {
        return Some(&USERSTRING_HASH_SPEC);
    }
    USERLIST_ORDER_SPECS
        .iter()
        .chain(DEQUE_SPECS)
        .find(|spec| spec.name == name)
        .or_else(|| specs::function_spec(name))
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    call_kw: Some(call_kw),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// Positional dispatch shared by the `collections` and `_collections`
/// spellings: the cached `__repr__` bodies come first, then the module's own
/// table.
fn call_module(_module: &str, function: &str, args: &[i64]) -> i64 {
    match collections_repr_call(function, args) {
        Some(result) => result,
        None => call(function, args),
    }
}

/// `constant_value`'s `collections` arm: the module raises `AttributeError`
/// itself for unknown names, so every lookup reports a value.
///
/// `collections.abc` resolves to the nested module; `_collections` keeps
/// raising for `abc`, so [`constant_value`] must not swallow it.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if module == "collections" && name == "abc" {
        return Some(collections_abc_module());
    }
    constant_value(name)
}

fn constant_value(name: &str) -> Option<i64> {
    if name == "abc" {
        return None;
    }
    Some(constant(name))
}

/// `module_get_default_named`'s `collections` block, identical for both
/// spellings: the cached class values and the cached `_count_elements`
/// function object.
fn getattr_module(_module: &str, name: &str) -> Option<i64> {
    Some(match name {
        "defaultdict" => collections_defaultdict_class(),
        "OrderedDict" => ordereddict_class(),
        "Counter" => counter_class(),
        "UserDict" => userdict_class(),
        "UserList" => userlist_class(),
        "UserString" => userstring_class(),
        // CPython's deque is a real class with native methods; the placeholder
        // only existed while element storage was missing.
        "deque" => deque_class(),
        "ChainMap" => chainmap_class(),
        "_count_elements" => count_elements_function(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;


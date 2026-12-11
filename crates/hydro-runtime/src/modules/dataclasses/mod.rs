//! `dataclasses` runtime surface.
//!
//! The frontend expands `@dataclass` and synthesizes `__init__`; the runtime
//! values here exist for the class-body evaluation of `field(...)` and for the
//! module-level helpers (`fields`, `asdict`, `replace`, `is_dataclass`).

use super::ModuleDef;
use super::*;

/// Native dispatch names for the `__class_getitem__` classmethods CPython
/// installs on `Field` and `InitVar`. They are not module attributes, so the
/// per-module function table below is their only resolution site.
const GETITEM_FIELD: &str = "Field.__class_getitem__";
const GETITEM_INITVAR: &str = "InitVar.__class_getitem__";

fn dataclasses_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "field" => dataclasses_field(args, Vec::new()),
        "replace" => dataclasses_replace(args[0], Vec::new()),
        "is_dataclass" => dataclasses_is_dataclass(args[0]),
        "fields" => dataclasses_fields(args[0]),
        "asdict" => dataclasses_asdict(args, &[]),
        // `Field[int]`/`InitVar[int]`: CPython installs
        // `__class_getitem__ = classmethod(types.GenericAlias)`, so the bound
        // owner and the subscript index become the alias origin/arguments.
        GETITEM_FIELD | GETITEM_INITVAR => {
            let owner = args.first().copied().unwrap_or(NONE);
            let index = args.get(1).copied().unwrap_or(NONE);
            crate::modules::typing::generic_alias_of_class(owner, index)
        }
        _ => missing_attribute("dataclasses", function),
    }
}

/// Keyword-aware `dataclasses` dispatch: `field` and `replace` bind names.
fn dataclasses_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    match function {
        "field" => dataclasses_field(args, keywords),
        "replace" => dataclasses_replace(args[0], keywords),
        "asdict" => dataclasses_asdict(args, &keywords),
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("dataclasses.{function}() does not accept keyword arguments"),
        ),
    }
}

/// Builds a `dataclasses` helper class carrying CPython's
/// `__class_getitem__ = classmethod(types.GenericAlias)` hook, so
/// `Field[int]`/`InitVar[int]` produce a generic alias instead of
/// `TypeError: type '...' is not subscriptable`.
fn dataclasses_getitem_class(name: &str, getitem: &'static str) -> i64 {
    let function = value::native_function_new("dataclasses", getitem, 2);
    let roots = heap::root_values(&[function]);
    let class = value::class_new_full(
        name.to_string(),
        NONE,
        vec![(
            "__class_getitem__".to_string(),
            function,
            hydro_ir::MethodKind::Classmethod,
        )],
        Vec::new(),
    );
    heap::release_roots(roots);
    class
}

/// Cached `dataclasses.Field` class. Instances are the objects `field()`
/// returns; `isinstance(field(), dataclasses.Field)` and `type(...)` observe
/// this identity.
fn dataclasses_field_class() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses.Field") {
        return cached;
    }
    let class = dataclasses_getitem_class("Field", GETITEM_FIELD);
    globals::registry_set("dataclasses.Field", class);
    class
}

/// Cached `dataclasses.InitVar` class.
///
/// CPython defines it as a plain class with the same `__class_getitem__`
/// classmethod as `Field`; annotations use the subscripted form.
fn dataclasses_initvar_class() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses.InitVar") {
        return cached;
    }
    let class = dataclasses_getitem_class("InitVar", GETITEM_INITVAR);
    globals::registry_set("dataclasses.InitVar", class);
    class
}

/// The `dataclasses.MISSING` sentinel shared by omitted `field()` settings.
///
/// It is exposed as the module attribute `dataclasses.MISSING`, and the
/// `Field` attributes carry the same unique object on every field, which is
/// the observable CPython behavior.
fn dataclasses_missing() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses.MISSING") {
        return cached;
    }
    let class = if let Some(class) = globals::registry_get("dataclasses._MISSING_TYPE.class") {
        class
    } else {
        let class = value::class_new("_MISSING_TYPE".to_string(), NONE, Vec::new());
        globals::registry_set("dataclasses._MISSING_TYPE.class", class);
        class
    };
    let missing = value::instance_new(class);
    globals::registry_set("dataclasses.MISSING", missing);
    missing
}

/// The private `dataclasses._HAS_DEFAULT_FACTORY` marker.
///
/// CPython uses a dedicated sentinel (distinct from `MISSING`) while binding
/// synthesized `__init__` defaults. Pydantic inspects it by identity, so the
/// object must be stable for the process lifetime.
fn dataclasses_has_default_factory() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses._HAS_DEFAULT_FACTORY") {
        return cached;
    }
    let class = value::class_new("_HAS_DEFAULT_FACTORY_CLASS".to_string(), NONE, Vec::new());
    let sentinel = value::instance_new(class);
    globals::registry_set("dataclasses._HAS_DEFAULT_FACTORY_CLASS", class);
    globals::registry_set("dataclasses._HAS_DEFAULT_FACTORY", sentinel);
    sentinel
}

/// `dataclasses.field(...)`: builds a `Field` instance.
///
/// CPython's `field` is keyword-only (the spec declares no positional slots, so
/// the generic binder never shifts `default_factory` into the `default` slot).
/// Omitted `default`/`default_factory`/`kw_only` become the MISSING sentinel,
/// supplying both defaults raises CPython's `ValueError`, and `metadata=None`
/// becomes a fresh empty dict (the runtime has no `mappingproxy`, a documented
/// representational limit).
fn dataclasses_field(args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    let missing = dataclasses_missing();
    let mut default = args.first().copied().unwrap_or(missing);
    let mut default_factory = args.get(1).copied().unwrap_or(missing);
    let mut default_bound = !args.is_empty();
    let mut factory_bound = args.len() > 1;
    if args.len() > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "field() takes at most 2 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    let mut init = TRUE;
    let mut repr = TRUE;
    let mut hash = NONE;
    let mut compare = TRUE;
    let mut metadata = NONE;
    let mut kw_only = missing;
    let mut doc = NONE;
    for (name, value) in keywords {
        match name.as_str() {
            "default" => {
                if default_bound {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "field() got multiple values for argument 'default'",
                    );
                }
                default = value;
                default_bound = true;
            }
            "default_factory" => {
                if factory_bound {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "field() got multiple values for argument 'default_factory'",
                    );
                }
                default_factory = value;
                factory_bound = true;
            }
            "init" => init = value,
            "repr" => repr = value,
            "hash" => hash = value,
            "compare" => compare = value,
            "metadata" => metadata = value,
            "kw_only" => kw_only = value,
            "doc" => doc = value,
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("field() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    if default_bound && factory_bound {
        return exc::raise_with_message(
            VALUE_ERROR,
            "cannot specify both default and default_factory",
        );
    }
    let metadata = if metadata == NONE {
        value::dict_new(Vec::new())
    } else if value::as_dict(metadata).is_some() {
        metadata
    } else {
        return exc::raise_with_message(TYPE_ERROR, "metadata must be a mapping");
    };
    let values = [
        missing,
        metadata,
        default,
        default_factory,
        init,
        repr,
        hash,
        compare,
        kw_only,
        doc,
    ];
    let roots = crate::heap::root_values(&values);
    let instance = value::instance_new(dataclasses_field_class());
    let instance_roots = crate::heap::root_values(&[instance]);
    for (name, value) in [
        ("name", NONE),
        ("type", NONE),
        ("default", default),
        ("default_factory", default_factory),
        ("repr", repr),
        ("hash", hash),
        ("init", init),
        ("compare", compare),
        ("metadata", metadata),
        ("kw_only", kw_only),
        ("doc", doc),
        ("_field_type", NONE),
    ] {
        value::instance_setattr(instance, name.to_string(), value);
    }
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    instance
}

/// `dataclasses.is_dataclass(obj)`: true for a class or instance carrying the
/// `__dataclass_fields__` marker.
///
/// CPython's predicate is exactly that attribute check. Hydro's frontend
/// currently synthesizes dataclass `__init__` methods without materializing
/// `__dataclass_fields__`, so a Hydro `@dataclass` class reports false until
/// such metadata exists; the check is nevertheless truthful (it recognises a
/// user class that defines the attribute, as CPython would).
fn dataclasses_is_dataclass(object: i64) -> i64 {
    let class = if value::as_class(object).is_some() {
        object
    } else if let Some(class) = value::instance_class_value(object) {
        class
    } else {
        return FALSE;
    };
    value::bool_value(value::class_lookup(class, "__dataclass_fields__").is_some())
}

/// `dataclasses.fields(class_or_instance)`: tuple of the declared `Field`
/// objects in declaration order.
///
/// The mapping comes from `__dataclass_fields__`, looked up on the instance
/// first and then on its class (so an inherited mapping behaves like CPython's
/// `getattr`). Values are the `field()` instances stored by the caller; when a
/// stored field's `name` is unset, the mapping key supplies it. A class or
/// instance without a dict metadata attribute gets CPython's `TypeError`
/// instead of fabricated fields.
fn dataclasses_fields(object: i64) -> i64 {
    let class = if value::as_class(object).is_some() {
        Some(object)
    } else {
        value::instance_class_value(object)
    };
    let metadata = value::instance_attr(object, "__dataclass_fields__").or_else(|| {
        class.and_then(
            |class| match value::class_lookup(class, "__dataclass_fields__") {
                Some(value::ClassEntry::Attr(metadata)) => Some(metadata),
                _ => None,
            },
        )
    });
    let Some(pairs) = metadata.and_then(value::as_dict) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "fields() should be called with a dataclass type or instance",
        );
    };
    let pairs = pairs.to_vec();
    let mut fields = Vec::with_capacity(pairs.len());
    for (key, field) in pairs {
        if value::as_instance(field).is_some()
            && matches!(value::instance_attr(field, "name"), None | Some(NONE))
        {
            value::instance_setattr(field, "name".to_string(), key);
        }
        fields.push(field);
    }
    let roots = crate::heap::root_values(&fields);
    let result = value::tuple_new(fields);
    crate::heap::release_roots(roots);
    result
}

/// `dataclasses.replace(obj, **changes)`: shallow copy of an instance's
/// attribute table with the named slots replaced or added.
fn dataclasses_replace(instance: i64, changes: Vec<(String, i64)>) -> i64 {
    match value::instance_replace(instance, changes) {
        Some(copy) => copy,
        None => exc::raise_with_message(
            TYPE_ERROR,
            "replace() should be called on dataclass instances",
        ),
    }
}

/// Nesting depth [`asdict_inner`] accepts before reporting `RecursionError`
/// (CPython raises it from the interpreter's recursion limit).
const MAX_ASDICT_DEPTH: usize = 64;

/// `dataclasses.asdict(obj, *, dict_factory=dict)`: recursively converts a
/// dataclass instance to a mapping.
///
/// Fields come from the `__dataclass_fields__` metadata in declaration order;
/// nested dataclass instances, lists, tuples and dicts are converted
/// recursively, and any other value is returned as-is. CPython's leaf
/// `copy.deepcopy` is the one documented deviation: Hydro has no `copy`
/// module yet, so a mutable leaf is shared rather than duplicated.
/// `dict_factory` receives the list of `(name, value)` tuples, exactly like
/// CPython.
fn dataclasses_asdict(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut object = args.first().copied();
    let mut dict_factory: Option<i64> = None;
    for (keyword, item) in keywords {
        match keyword.as_str() {
            "obj" => {
                if object.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "asdict() got multiple values for argument 'obj'",
                    );
                }
                object = Some(*item);
            }
            "dict_factory" => {
                if dict_factory.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "asdict() got multiple values for argument 'dict_factory'",
                    );
                }
                dict_factory = Some(*item);
            }
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("asdict() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    let Some(object) = object else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "asdict() missing required argument 'obj' (pos 1)",
        );
    };
    if !dataclasses_is_instance(object) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "asdict() should be called on dataclass instances",
        );
    }
    let roots = heap::root_values(&[object]);
    let result = asdict_inner(object, dict_factory, 0);
    heap::release_roots(roots);
    result
}

/// Whether `object` is a dataclass *instance* (not the class itself), which is
/// CPython's `_is_dataclass_instance` predicate.
fn dataclasses_is_instance(object: i64) -> bool {
    if value::as_class(object).is_some() {
        return false;
    }
    let Some(class) = value::instance_class_value(object) else {
        return false;
    };
    value::class_lookup(class, "__dataclass_fields__").is_some()
}

fn asdict_inner(item: i64, dict_factory: Option<i64>, depth: usize) -> i64 {
    if depth > MAX_ASDICT_DEPTH {
        return exc::raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
    }
    if dataclasses_is_instance(item) {
        return asdict_dataclass(item, dict_factory, depth);
    }
    if let Some(items) = value::as_tuple(item) {
        let items = items.to_vec();
        return asdict_sequence(&items, true, dict_factory, depth);
    }
    if let Some(items) = value::as_list(item) {
        let items = items.to_vec();
        return asdict_sequence(&items, false, dict_factory, depth);
    }
    if let Some(pairs) = value::as_dict(item) {
        let pairs = pairs.to_vec();
        return asdict_mapping(&pairs, dict_factory, depth);
    }
    item
}

/// Converts a list/tuple, preserving the concrete type (`list` stays a list,
/// `tuple` a tuple). A rooted list accumulator keeps already-converted
/// elements reachable while later siblings allocate.
fn asdict_sequence(items: &[i64], as_tuple: bool, dict_factory: Option<i64>, depth: usize) -> i64 {
    let accumulator = value::list_new(Vec::with_capacity(items.len()));
    let roots = heap::root_values(&[accumulator]);
    for item in items {
        let converted = asdict_inner(*item, dict_factory, depth + 1);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        container::list_append(accumulator, converted);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    let result = if as_tuple {
        crate::core::builtins::tuple_from(accumulator)
    } else {
        accumulator
    };
    heap::release_roots(roots);
    result
}

/// Converts a dict's keys and values recursively, preserving insertion order.
fn asdict_mapping(pairs: &[(i64, i64)], dict_factory: Option<i64>, depth: usize) -> i64 {
    let accumulator = value::dict_new(Vec::new());
    let roots = heap::root_values(&[accumulator]);
    for (key, item) in pairs {
        let key = asdict_inner(*key, dict_factory, depth + 1);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let key_roots = heap::root_values(&[key]);
        let item = asdict_inner(*item, dict_factory, depth + 1);
        if exc::pending() {
            heap::release_roots(key_roots);
            heap::release_roots(roots);
            return NONE;
        }
        container::dict_set(accumulator, key, item);
        heap::release_roots(key_roots);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    heap::release_roots(roots);
    accumulator
}

/// Converts one dataclass instance: one `(name, value)` pair per metadata
/// field, then `dict_factory(pairs)` (or a plain dict when no factory was
/// given).
fn asdict_dataclass(instance: i64, dict_factory: Option<i64>, depth: usize) -> i64 {
    let fields = dataclasses_fields(instance);
    if exc::pending() {
        return NONE;
    }
    let Some(fields) = value::as_tuple(fields) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "asdict() should be called on dataclass instances",
        );
    };
    // Copy the field tuple: the slice must not outlive the metadata walk when
    // a later allocation triggers a collection.
    let fields = fields.to_vec();
    let field_count = fields.len();
    let pairs_list = value::list_new(Vec::with_capacity(field_count));
    let roots = heap::root_values(&[pairs_list]);
    for field in fields {
        let Some(name) = value::instance_attr(field, "name")
            .and_then(value::as_str)
            .map(str::to_string)
        else {
            heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, "asdict() field is missing its name");
        };
        let raw = crate::core::methods::getattr(instance, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let raw_roots = heap::root_values(&[raw]);
        let converted = asdict_inner(raw, dict_factory, depth + 1);
        heap::release_roots(raw_roots);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let converted_roots = heap::root_values(&[converted]);
        let key = value::str_alloc(name);
        let key_roots = heap::root_values(&[key]);
        let pair = value::tuple_new(vec![key, converted]);
        heap::release_roots(key_roots);
        heap::release_roots(converted_roots);
        container::list_append(pairs_list, pair);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    let result = match dict_factory {
        Some(factory) => {
            let factory_roots = heap::root_values(&[factory]);
            let arguments = [pairs_list];
            let result = crate::core::builtins::call(factory, 1, arguments.as_ptr());
            heap::release_roots(factory_roots);
            result
        }
        None => {
            let mut pairs = Vec::with_capacity(field_count);
            for pair in value::as_list(pairs_list).unwrap_or(&[]) {
                let Some(items) = value::as_tuple(*pair) else {
                    continue;
                };
                if let [key, item] = items {
                    pairs.push((*key, *item));
                }
            }
            value::dict_new(pairs)
        }
    };
    heap::release_roots(roots);
    result
}

/// Materialises a `dataclasses` constant; `None` means the name is not one of
/// this module's constants.
fn dataclasses_constant(name: &str) -> Option<i64> {
    match name {
        // The `@dataclass` decorator is expanded by the frontend; the runtime
        // value only has to exist for the import.
        "dataclass" => Some(NONE),
        "InitVar" => Some(dataclasses_initvar_class()),
        // `Field` is a real class: `dataclasses.field()` returns instances of
        // it and `isinstance`/`type` observe the cached class.
        "Field" => Some(dataclasses_field_class()),
        // `MISSING` is the unique sentinel omitted `field()` settings carry,
        // so `field().default is MISSING` holds.
        "MISSING" => Some(dataclasses_missing()),
        "_HAS_DEFAULT_FACTORY" => Some(dataclasses_has_default_factory()),
        _ => None,
    }
}

/// Adapter from the registry's borrowed keyword slice to the legacy
/// by-value signature.
fn dataclasses_call_kw_hook(
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    dataclasses_call_kw(function, args, keywords.to_vec())
}

/// Arity table for the classmethod hooks the central spec does not model
/// (they are class attributes, not module functions).
static CLASS_GETITEM_SPECS: &[stdlib::FunctionSpec] = &[
    native_member(GETITEM_FIELD, 2, 2),
    native_member(GETITEM_INITVAR, 2, 2),
];

fn dataclasses_function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    CLASS_GETITEM_SPECS.iter().find(|spec| spec.name == name)
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(dataclasses_call),
    call_kw: Some(dataclasses_call_kw_hook),
    constant: Some(dataclasses_constant),
    function_spec: Some(dataclasses_function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

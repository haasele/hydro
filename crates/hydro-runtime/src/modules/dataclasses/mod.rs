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
        "astuple" => dataclasses_astuple(args, &[]),
        "dataclass" => dataclasses_dataclass(args, Vec::new()),
        "make_dataclass" => dataclasses_make_dataclass(args, &[]),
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

/// Keyword-aware `dataclasses` dispatch: `field` and `replace` bind names,
/// `dataclass` binds its decorator options and `make_dataclass` its
/// keyword-only constructor settings.
fn dataclasses_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    match function {
        "field" => dataclasses_field(args, keywords),
        "replace" => dataclasses_replace(args[0], keywords),
        "asdict" => dataclasses_asdict(args, &keywords),
        "astuple" => dataclasses_astuple(args, &keywords),
        "dataclass" => dataclasses_dataclass(args, keywords),
        "make_dataclass" => dataclasses_make_dataclass(args, &keywords),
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
    // Internal frontend protocol: the synthesized `__dataclass_fields__`
    // marks an `InitVar[T]` pseudo-field so `fields()`/`repr` skip it while the
    // synthesized `__init__` still forwards it to `__post_init__`.
    let mut initvar = false;
    // Internal frontend protocol: the evaluated annotation, published as the
    // `Field.type` CPython's `fields()` reports.
    let mut annotation_type = NONE;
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
            "_initvar" => initvar = value != NONE && value != FALSE,
            "_type" => annotation_type = value,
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
    let field_type = if initvar {
        dataclass_initvar_marker()
    } else {
        NONE
    };
    let instance_roots = crate::heap::root_values(&[instance, field_type, annotation_type]);
    for (name, value) in [
        ("name", NONE),
        ("type", annotation_type),
        ("default", default),
        ("default_factory", default_factory),
        ("repr", repr),
        ("hash", hash),
        ("init", init),
        ("compare", compare),
        ("metadata", metadata),
        ("kw_only", kw_only),
        ("doc", doc),
        ("_field_type", field_type),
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
    let initvar = dataclass_initvar_marker();
    let mut fields = Vec::with_capacity(pairs.len());
    for (key, field) in pairs {
        // `fields()` reports real fields only; an InitVar pseudo-field is
        // still bound by the synthesized constructor and forwarded to
        // `__post_init__`.
        if value::instance_attr(field, "_field_type") == Some(initvar) {
            continue;
        }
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

/// `dataclasses.astuple(obj)`: recursively converts a dataclass instance to a
/// tuple of its field values.
fn dataclasses_astuple(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut object = args.first().copied();
    for (keyword, item) in keywords {
        match keyword.as_str() {
            "obj" => {
                if object.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "astuple() got multiple values for argument 'obj'",
                    );
                }
                object = Some(*item);
            }
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("astuple() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    let Some(object) = object else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "astuple() missing required argument 'obj' (pos 1)",
        );
    };
    if !dataclasses_is_instance(object) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "astuple() should be called on dataclass instances",
        );
    }
    let roots = heap::root_values(&[object]);
    let result = astuple_inner(object, 0);
    heap::release_roots(roots);
    result
}

fn astuple_inner(item: i64, depth: usize) -> i64 {
    if depth > MAX_ASDICT_DEPTH {
        return exc::raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
    }
    if dataclasses_is_instance(item) {
        return astuple_dataclass(item, depth);
    }
    if let Some(items) = value::as_tuple(item) {
        let items = items.to_vec();
        return astuple_sequence(&items, true, depth);
    }
    if let Some(items) = value::as_list(item) {
        let items = items.to_vec();
        return astuple_sequence(&items, false, depth);
    }
    if let Some(pairs) = value::as_dict(item) {
        let pairs = pairs.to_vec();
        let accumulator = value::dict_new(Vec::new());
        let roots = heap::root_values(&[accumulator]);
        for (key, value) in pairs {
            let converted = astuple_inner(value, depth + 1);
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
            container::dict_set(accumulator, key, converted);
        }
        heap::release_roots(roots);
        return accumulator;
    }
    item
}

fn astuple_sequence(items: &[i64], as_tuple: bool, depth: usize) -> i64 {
    let accumulator = value::list_new(Vec::with_capacity(items.len()));
    let roots = heap::root_values(&[accumulator]);
    for item in items {
        let converted = astuple_inner(*item, depth + 1);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        container::list_append(accumulator, converted);
    }
    let result = if as_tuple {
        crate::core::builtins::tuple_from(accumulator)
    } else {
        accumulator
    };
    heap::release_roots(roots);
    result
}

fn astuple_dataclass(instance: i64, depth: usize) -> i64 {
    let fields = dataclasses_fields(instance);
    if exc::pending() {
        return NONE;
    }
    let Some(fields) = value::as_tuple(fields) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "astuple() should be called on dataclass instances",
        );
    };
    let fields = fields.to_vec();
    let accumulator = value::list_new(Vec::with_capacity(fields.len()));
    let roots = heap::root_values(&[accumulator]);
    for field in fields {
        let Some(name) = value::instance_attr(field, "name")
            .and_then(value::as_str)
            .map(str::to_string)
        else {
            heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, "astuple() field is missing its name");
        };
        let raw = crate::core::methods::getattr(instance, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let raw_roots = heap::root_values(&[raw]);
        let converted = astuple_inner(raw, depth + 1);
        heap::release_roots(raw_roots);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        container::list_append(accumulator, converted);
    }
    let result = crate::core::builtins::tuple_from(accumulator);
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

/// The cached `dataclasses.KW_ONLY` sentinel: a unique `_KW_ONLY_TYPE`
/// instance, matching CPython's singleton identity.
fn dataclasses_kw_only() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses.KW_ONLY") {
        return cached;
    }
    let class = if let Some(class) = globals::registry_get("dataclasses._KW_ONLY_TYPE.class") {
        class
    } else {
        let class = value::class_new("_KW_ONLY_TYPE".to_string(), NONE, Vec::new());
        globals::registry_set("dataclasses._KW_ONLY_TYPE.class", class);
        class
    };
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    let instance = value::instance_new(class);
    let roots = crate::heap::root_values(std::slice::from_ref(&instance));
    globals::registry_set("dataclasses.KW_ONLY", instance);
    crate::heap::release_roots(roots);
    crate::heap::release_roots(class_roots);
    instance
}

/// The `@dataclass` keyword options, in CPython's declaration order.
///
/// The order is also the fixed capture layout of the decorator closure that a
/// keyword call such as `@dataclass(frozen=True)` returns, and the attribute
/// order of `__dataclass_params__`.
const DATACLASS_OPTION_NAMES: [&str; 10] = [
    "init",
    "repr",
    "eq",
    "order",
    "unsafe_hash",
    "frozen",
    "match_args",
    "kw_only",
    "slots",
    "weakref_slot",
];

/// The parsed `@dataclass` options.
///
/// `init` and `kw_only` drive the synthesized `__init__`; `repr`/`eq` (and the
/// hash decision) are applied when the class does not define the method
/// itself. `order`, `slots`, `weakref_slot` and `frozen` are accepted for
/// signature compatibility: the runtime synthesizes no ordering methods, has
/// no `__slots__` storage and does not enforce frozen writes (the same limits
/// the statically compiled frontend documents).
#[derive(Clone, Copy, Debug)]
struct DataclassOptions {
    init: bool,
    repr: bool,
    eq: bool,
    order: bool,
    unsafe_hash: bool,
    frozen: bool,
    match_args: bool,
    kw_only: bool,
    slots: bool,
    weakref_slot: bool,
}

impl Default for DataclassOptions {
    fn default() -> Self {
        Self {
            init: true,
            repr: true,
            eq: true,
            order: false,
            unsafe_hash: false,
            frozen: false,
            match_args: true,
            kw_only: false,
            slots: false,
            weakref_slot: false,
        }
    }
}

impl DataclassOptions {
    /// Binds one option by name. Returns `false` for an unknown name.
    fn set(&mut self, name: &str, item: i64) -> bool {
        let flag = value::truthy(item);
        match name {
            "init" => self.init = flag,
            "repr" => self.repr = flag,
            "eq" => self.eq = flag,
            "order" => self.order = flag,
            "unsafe_hash" => self.unsafe_hash = flag,
            "frozen" => self.frozen = flag,
            "match_args" => self.match_args = flag,
            "kw_only" => self.kw_only = flag,
            "slots" => self.slots = flag,
            "weakref_slot" => self.weakref_slot = flag,
            _ => return false,
        }
        true
    }

    /// The option value named by [`DATACLASS_OPTION_NAMES`].
    fn get(self, name: &str) -> bool {
        match name {
            "init" => self.init,
            "repr" => self.repr,
            "eq" => self.eq,
            "order" => self.order,
            "unsafe_hash" => self.unsafe_hash,
            "frozen" => self.frozen,
            "match_args" => self.match_args,
            "kw_only" => self.kw_only,
            "slots" => self.slots,
            "weakref_slot" => self.weakref_slot,
            _ => false,
        }
    }
}

/// The `dataclasses.dataclass` callable value, cached for process lifetime so
/// attribute reads and `from dataclasses import dataclass` share identity.
fn dataclass_function() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses.dataclass") {
        return cached;
    }
    let function = value::native_function_new("dataclasses", "dataclass", 1);
    let roots = heap::root_values(&[function]);
    globals::registry_set("dataclasses.dataclass", function);
    heap::release_roots(roots);
    function
}

/// The extra `FunctionSpec` for `dataclasses.dataclass`, which the central
/// spec declares only as a constant. It is positional-or-keyword `cls` plus
/// arbitrary decorator options.
static DATACLASS_FUNCTION_SPEC: hydro_ir::stdlib::FunctionSpec =
    hydro_ir::stdlib::FunctionSpec {
        name: "dataclass",
        min_args: 0,
        max_args: 1,
        ret: hydro_ir::Type::Any,
        params: &["cls"],
        dynamic_keywords: true,
    };

/// `dataclasses.dataclass(...)`: the decorator in its bare, called and
/// functional forms.
///
/// - `@dataclass` (the class argument directly) and `dataclass(cls)` apply the
///   default options and return the same class;
/// - `@dataclass()` returns the cached decorator value itself, which applies
///   the defaults when it is called with the class;
/// - `@dataclass(frozen=True)` builds a closure carrying the option values and
///   returns it, so the class is processed when the decorator applies it.
fn dataclasses_dataclass(args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    // The option values and the class stay reachable while the decorator
    // allocates field metadata, functions and strings.
    let mut source = args.to_vec();
    source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = heap::root_values(&source);
    let result = dataclasses_dataclass_inner(args, &keywords);
    heap::release_roots(roots);
    result
}

fn dataclasses_dataclass_inner(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut options = DataclassOptions::default();
    let mut class = args.first().copied();
    let mut saw_options = false;
    for (name, item) in keywords {
        if name == "cls" {
            if class.is_some() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "dataclass() got multiple values for argument 'cls'",
                );
            }
            class = Some(*item);
            continue;
        }
        saw_options = true;
        if !options.set(name, *item) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("dataclass() got an unexpected keyword argument '{name}'"),
            );
        }
    }
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "dataclass() takes from 0 to 1 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    match class {
        None | Some(NONE) => {
            if saw_options {
                dataclass_decorator_new(options)
            } else {
                dataclass_function()
            }
        }
        Some(class) => {
            if value::as_class(class).is_none() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "dataclass() should be called on a class",
                );
            }
            apply_dataclass(class, options)
        }
    }
}

/// Builds the option-carrying decorator closure returned by
/// `dataclass(**options)`.
fn dataclass_decorator_new(options: DataclassOptions) -> i64 {
    let captures: Vec<i64> = DATACLASS_OPTION_NAMES
        .iter()
        .map(|name| value::bool_value(options.get(name)))
        .collect();
    let roots = heap::root_values(&captures);
    let function = value::closure_new_with_flags(
        dataclass_decorator_entry as *const () as usize,
        1,
        "dataclass.<locals>.wrap".to_string(),
        captures,
        0,
    );
    heap::release_roots(roots);
    function
}

/// Entry of the option-carrying decorator closure: the captures are the ten
/// option values followed by the class.
extern "C" fn dataclass_decorator_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass decorator needs a class");
    }
    let mut options = DataclassOptions::default();
    for (index, name) in DATACLASS_OPTION_NAMES.iter().enumerate() {
        // SAFETY: the wrapper receives exactly the captured options followed
        // by the single `cls` argument.
        let item = unsafe { *argv.add(index) };
        options.set(name, item);
    }
    // SAFETY: see above; the class follows the capture slots.
    let class = unsafe { *argv.add(DATACLASS_OPTION_NAMES.len()) };
    apply_dataclass(class, options)
}

/// `Field` instance check that keeps the cached class identity.
fn is_field_instance(item: i64) -> bool {
    value::instance_class_value(item) == Some(dataclasses_field_class())
}

/// One `Field` attribute with a fallback for a field built by the statically
/// compiled frontend (which may leave `kw_only` at `MISSING`).
fn field_flag(field: i64, name: &str, default: bool) -> bool {
    let missing = dataclasses_missing();
    match value::instance_attr(field, name) {
        Some(item) if item != NONE && item != missing => value::truthy(item),
        _ => default,
    }
}

fn field_kw_only(field: i64, default: bool) -> bool {
    let missing = dataclasses_missing();
    match value::instance_attr(field, "kw_only") {
        Some(item) if item != NONE && item != missing => value::truthy(item),
        _ => default,
    }
}

fn field_has_default(field: i64) -> bool {
    let missing = dataclasses_missing();
    let default = value::instance_attr(field, "default").unwrap_or(missing);
    let factory = value::instance_attr(field, "default_factory").unwrap_or(missing);
    default != missing || factory != missing
}

/// The `__init__` parameter default for `field`: the literal default, the
/// `_HAS_DEFAULT_FACTORY` marker when only a factory exists, or `None` for a
/// required parameter.
fn field_parameter_default(field: i64) -> Option<i64> {
    let missing = dataclasses_missing();
    let default = value::instance_attr(field, "default").unwrap_or(missing);
    if default != missing {
        return Some(default);
    }
    let factory = value::instance_attr(field, "default_factory").unwrap_or(missing);
    (factory != missing).then(dataclasses_has_default_factory)
}

/// Whether an annotation is the `KW_ONLY` marker.
///
/// A class body under `from __future__ import annotations` (or one whose
/// annotation scope cannot be evaluated) stores the source spelling instead of
/// the sentinel, so the qualified string form is recognized too (CPython does
/// the same string-based check in `_is_kw_only`).
fn annotation_is_kw_only(annotation: i64, sentinel: i64) -> bool {
    if annotation == sentinel {
        return true;
    }
    value::as_str(annotation).is_some_and(|text| {
        let text = text.trim();
        text == "KW_ONLY" || text.ends_with(".KW_ONLY")
    })
}

/// Whether an annotation is `typing.ClassVar` (bare or subscribed). CPython
/// excludes ClassVars from the constructor and from `fields()`.
fn annotation_is_classvar(annotation: i64) -> bool {
    let origin = if value::class_display_name(annotation).is_some() {
        annotation
    } else {
        value::instance_attr(annotation, "__origin__").unwrap_or(NONE)
    };
    if value::class_display_name(origin) == Some("ClassVar") {
        return true;
    }
    value::as_str(annotation).is_some_and(|text| {
        let text = text.trim();
        text == "ClassVar"
            || text.starts_with("ClassVar[")
            || text.ends_with(".ClassVar")
            || text.contains(".ClassVar[")
    })
}

/// The `Field` objects published by `__dataclass_fields__`, in declaration
/// order, paired with their names.
fn dataclass_metadata_pairs(class: i64) -> Vec<(String, i64)> {
    let Some(value::ClassEntry::Attr(metadata)) = value::class_lookup(class, "__dataclass_fields__")
    else {
        return Vec::new();
    };
    let Some(pairs) = value::as_dict(metadata) else {
        return Vec::new();
    };
    pairs
        .iter()
        .filter_map(|(key, field)| value::as_str(*key).map(|name| (name.to_string(), *field)))
        .collect()
}

/// Keeps the first position of an existing name while replacing its field,
/// matching CPython's `fields[f.name] = f` on an ordered dict.
fn upsert_field(fields: &mut Vec<(String, i64)>, name: String, field: i64) {
    if let Some(entry) = fields
        .iter_mut()
        .find(|(existing, _)| existing.as_str() == name.as_str())
    {
        entry.1 = field;
    } else {
        fields.push((name, field));
    }
}

fn ensure_field_name(field: i64, name: &str) {
    if matches!(value::instance_attr(field, "name"), None | Some(NONE)) {
        let text = value::str_alloc(name.to_string());
        let roots = heap::root_values(&[text]);
        value::instance_setattr(field, "name".to_string(), text);
        heap::release_roots(roots);
    }
}

/// The cached `dataclasses._DataclassParams` class.
fn dataclasses_params_class() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses._DataclassParams.class") {
        return cached;
    }
    let class = value::class_new("_DataclassParams".to_string(), NONE, Vec::new());
    let roots = heap::root_values(&[class]);
    globals::registry_set("dataclasses._DataclassParams.class", class);
    heap::release_roots(roots);
    class
}

/// Installs (or replaces) a method on an existing class.
///
/// A class namespace is immutable once the class is created, so the runtime
/// exposes no `class_set_method`; the class payload is single-mutator state
/// owned by the executing runtime thread (`value::restore_method_kinds` relies
/// on the same invariant when a metaclass rebuilds its class). The new edge is
/// published through the collector's insertion barrier.
pub(crate) fn install_class_method(
    class: i64,
    name: &str,
    function: i64,
    kind: hydro_ir::MethodKind,
) {
    if !value::is_heap(class) || (class & !value::TAG_MASK) == 0 {
        return;
    }
    // SAFETY: `class` is a live class value; only the runtime thread mutates
    // class payloads, and the collector frees only unreachable objects.
    unsafe {
        let object = &mut *((class & !value::TAG_MASK) as *mut value::HydroObj);
        if object.kind != value::KIND_CLASS {
            return;
        }
        let value::ObjDataMut::Class(state) = object.data_mut() else {
            return;
        };
        if let Some(entry) = state.methods.iter_mut().find(|entry| entry.0 == name) {
            entry.1 = function;
            entry.2 = kind;
        } else {
            let position = state.methods.len();
            state.methods.push((name.to_string(), function, kind));
            state.method_positions.insert(name.to_string(), position);
        }
    }
    value::bump_class_epoch();
    heap::write_barrier_edge(class, function);
}

/// Applies the dataclass transformation to `class` in place, matching
/// CPython's decorator: the class object keeps its identity (a runtime class
/// body's `__class__` cell, bases and instances all keep observing it).
fn apply_dataclass(class: i64, options: DataclassOptions) -> i64 {
    let roots = heap::root_values(&[class]);
    let result = apply_dataclass_inner(class, options);
    heap::release_roots(roots);
    result
}

fn apply_dataclass_inner(class: i64, options: DataclassOptions) -> i64 {
    if value::as_class(class).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass() should be called on a class");
    }
    if options.order && !options.eq {
        return exc::raise_with_message(VALUE_ERROR, "eq must be true if order is true");
    }
    if options.weakref_slot && !options.slots {
        return exc::raise_with_message(TYPE_ERROR, "weakref_slot is True but slots is False");
    }
    let missing = dataclasses_missing();
    let kw_only_sentinel = dataclasses_kw_only();

    // A class compiled by the frontend already published its authoritative
    // `__dataclass_fields__` (including inherited fields and `InitVar`
    // markers). Use it verbatim instead of re-deriving fields from
    // `__annotations__`, which a static dataclass does not publish.
    if let Some(value::ClassEntry::Attr(metadata)) =
        value::class_own_lookup(class, "__dataclass_fields__")
    {
        if let Some(pairs) = value::as_dict(metadata) {
            let pairs = pairs.to_vec();
            let mut fields: Vec<(String, i64)> = Vec::new();
            for (key, field) in pairs {
                let Some(name) = value::as_str(key).map(str::to_string) else {
                    continue;
                };
                heap::push_scoped_root(field);
                ensure_field_name(field, &name);
                upsert_field(&mut fields, name, field);
            }
            return apply_dataclass_tail(class, options, fields);
        }
    }

    // Inherited fields, in reverse MRO order so a more derived base wins.
    let mut fields: Vec<(String, i64)> = Vec::new();
    for &ancestor in value::class_mro(class).iter().skip(1).rev() {
        let Some(value::ClassEntry::Attr(metadata)) =
            value::class_own_lookup(ancestor, "__dataclass_fields__")
        else {
            continue;
        };
        let Some(pairs) = value::as_dict(metadata) else {
            continue;
        };
        // Copy the borrowed pairs before allocating: a later field object can
        // trigger a collection.
        let pairs = pairs.to_vec();
        for (key, field) in pairs {
            let Some(name) = value::as_str(key).map(str::to_string) else {
                continue;
            };
            heap::push_scoped_root(field);
            ensure_field_name(field, &name);
            upsert_field(&mut fields, name, field);
        }
    }

    // Annotations declared by this class only (not inherited ones).
    let annotations: Vec<(i64, i64)> = match value::class_own_lookup(class, "__annotations__") {
        Some(value::ClassEntry::Attr(items)) => value::as_dict(items)
            .map(|pairs| pairs.to_vec())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut annotated_names: Vec<String> = Vec::with_capacity(annotations.len());
    let mut kw_only = options.kw_only;
    let mut kw_only_seen = false;
    for (key, annotation) in annotations {
        let Some(name) = value::as_str(key).map(str::to_string) else {
            return exc::raise_with_message(TYPE_ERROR, "annotations must be strings");
        };
        annotated_names.push(name.clone());
        if annotation_is_kw_only(annotation, kw_only_sentinel) {
            if kw_only_seen {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{name:?} is KW_ONLY, but KW_ONLY has already been specified"),
                );
            }
            kw_only_seen = true;
            kw_only = true;
            continue;
        }
        if annotation_is_classvar(annotation) {
            continue;
        }
        let initvar = annotation_is_initvar(annotation);
        let existing = match value::class_lookup(class, &name) {
            Some(value::ClassEntry::Attr(item)) => Some(item),
            _ => None,
        };
        let existing_is_field = existing.map(is_field_instance).unwrap_or(false);
        let field = if existing_is_field {
            existing.unwrap_or(NONE)
        } else {
            let created = match existing {
                Some(default) => dataclasses_field(&[default], Vec::new()),
                None => dataclasses_field(&[], Vec::new()),
            };
            heap::push_scoped_root(created);
            created
        };
        heap::push_scoped_root(field);
        let name_value = value::str_alloc(name.clone());
        heap::push_scoped_root(name_value);
        value::instance_setattr(field, "name".to_string(), name_value);
        value::instance_setattr(field, "type".to_string(), annotation);
        value::instance_setattr(
            field,
            "_field_type".to_string(),
            if initvar {
                dataclass_initvar_marker()
            } else {
                NONE
            },
        );
        if value::instance_attr(field, "kw_only") == Some(missing) {
            value::instance_setattr(field, "kw_only".to_string(), value::bool_value(kw_only));
        }
        // A `Field` marker in the class body is not the attribute value: the
        // real default replaces it, and a factory / missing default removes
        // it (CPython's `_process_class`).
        if existing_is_field {
            let default = value::instance_attr(field, "default").unwrap_or(missing);
            if default == missing {
                value::class_delete_attr(class, &name);
            } else {
                value::class_set_attr(class, name.clone(), default);
            }
        }
        upsert_field(&mut fields, name, field);
    }

    // A `Field` in the body without an annotation is CPython's TypeError.
    for (name, item) in value::class_namespace(class) {
        if is_field_instance(item) && !annotated_names.contains(&name) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("{name:?} is a field but has no type annotation"),
            );
        }
    }

    // Non-default positional parameters may not follow default ones (CPython
    // validates `std_fields` only; keyword-only parameters may appear in any
    // default/non-default order since Python 3.14).
    let mut seen_default: Option<String> = None;
    for (name, field) in &fields {
        if !field_flag(*field, "init", true) || field_kw_only(*field, false) {
            continue;
        }
        if field_has_default(*field) {
            seen_default = Some(name.clone());
        } else if let Some(previous) = seen_default.as_deref() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("non-default argument {name:?} follows default argument {previous:?}"),
            );
        }
    }

    apply_dataclass_tail(class, options, fields)
}

/// Installs the generated metadata and methods for a dataclass whose `fields`
/// are already resolved (from annotations or the compiled frontend metadata).
fn apply_dataclass_tail(
    class: i64,
    options: DataclassOptions,
    fields: Vec<(String, i64)>,
) -> i64 {
    let class_name = value::class_display_name(class).unwrap_or("type").to_string();
    // The compiled frontend publishes the evaluated annotations separately (a
    // static dataclass has no eager `__annotations__`); use them to fill the
    // `Field.type` values `fields()` reports.
    if let Some(value::ClassEntry::Attr(values)) =
        value::class_own_lookup(class, "__dataclass_annotations__")
    {
        if let Some(pairs) = value::as_dict(values) {
            let pairs = pairs.to_vec();
            for (key, annotation) in pairs {
                let Some(name) = value::as_str(key) else {
                    continue;
                };
                let Some((_, field)) = fields.iter().find(|(field_name, _)| field_name == name)
                else {
                    continue;
                };
                if matches!(value::instance_attr(*field, "type"), None | Some(NONE)) {
                    heap::push_scoped_root(annotation);
                    value::instance_setattr(*field, "type".to_string(), annotation);
                }
            }
        }
    }
    // Publish the merged field mapping; `is_dataclass`/`fields`/`asdict` and
    // the synthesized methods all read it.
    let metadata = value::dict_new(Vec::new());
    heap::push_scoped_root(metadata);
    for (name, field) in &fields {
        let key = value::str_alloc(name.clone());
        heap::push_scoped_root(key);
        container::dict_set(metadata, key, *field);
    }
    value::class_set_attr(class, "__dataclass_fields__".to_string(), metadata);

    if value::class_own_lookup(class, "__dataclass_params__").is_none() {
        let params = value::instance_new(dataclasses_params_class());
        heap::push_scoped_root(params);
        for name in DATACLASS_OPTION_NAMES {
            value::instance_setattr(
                params,
                name.to_string(),
                value::bool_value(options.get(name)),
            );
        }
        value::class_set_attr(class, "__dataclass_params__".to_string(), params);
    }

    let init_fields: Vec<(String, i64)> = fields
        .iter()
        .filter(|(_, field)| field_flag(*field, "init", true))
        .cloned()
        .collect();

    if options.init && value::class_own_lookup(class, "__init__").is_none() {
        let self_name = if fields.iter().any(|(name, _)| name == "self") {
            "__dataclass_self__"
        } else {
            "self"
        };
        let entry = dataclass_init_entry as *const () as usize;
        let function = value::function_new(
            entry,
            init_fields.len() + 1,
            format!("{class_name}.__init__"),
        );
        heap::push_scoped_root(function);
        let mut signature = Vec::with_capacity(init_fields.len() + 1);
        signature.push(value::ParamMeta {
            name: self_name.to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: None,
        });
        for (name, field) in &init_fields {
            let kind = if field_kw_only(*field, false) {
                hydro_ir::ParamKind::KwOnly
            } else {
                hydro_ir::ParamKind::Positional
            };
            let default = field_parameter_default(*field);
            if let Some(item) = default {
                heap::push_scoped_root(item);
            }
            signature.push(value::ParamMeta {
                name: name.clone(),
                kind,
                default,
            });
        }
        value::function_set_signature(function, signature);
        value::function_set_full_entry(function, entry);
        install_class_method(class, "__init__", function, hydro_ir::MethodKind::Normal);
    }

    if options.repr && value::class_own_lookup(class, "__repr__").is_none() {
        let entry = dataclass_repr_entry as *const () as usize;
        let function = value::function_new(entry, 1, format!("{class_name}.__repr__"));
        heap::push_scoped_root(function);
        value::function_set_signature(
            function,
            vec![value::ParamMeta {
                name: "self".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(function, entry);
        install_class_method(class, "__repr__", function, hydro_ir::MethodKind::Normal);
    }

    if options.eq && value::class_own_lookup(class, "__eq__").is_none() {
        let entry = dataclass_eq_entry as *const () as usize;
        let function = value::function_new(entry, 2, format!("{class_name}.__eq__"));
        heap::push_scoped_root(function);
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "other".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, entry);
        install_class_method(class, "__eq__", function, hydro_ir::MethodKind::Normal);
    }

    // `@dataclass(order=True)` generates the four comparison methods from the
    // same `compare=True` field tuple.
    if options.order {
        for (name, entry) in [
            ("__lt__", dataclass_lt_entry as *const () as usize),
            ("__le__", dataclass_le_entry as *const () as usize),
            ("__gt__", dataclass_gt_entry as *const () as usize),
            ("__ge__", dataclass_ge_entry as *const () as usize),
        ] {
            if value::class_own_lookup(class, name).is_some() {
                continue;
            }
            let function = value::function_new(entry, 2, format!("{class_name}.{name}"));
            heap::push_scoped_root(function);
            value::function_set_signature(
                function,
                vec![
                    value::ParamMeta {
                        name: "self".to_string(),
                        kind: hydro_ir::ParamKind::Positional,
                        default: None,
                    },
                    value::ParamMeta {
                        name: "other".to_string(),
                        kind: hydro_ir::ParamKind::Positional,
                        default: None,
                    },
                ],
            );
            value::function_set_full_entry(function, entry);
            install_class_method(class, name, function, hydro_ir::MethodKind::Normal);
        }
    }

    // CPython's hash table: an explicit hash is never overwritten; an
    // `eq=True` class is unhashable unless it is frozen or requests a hash.
    let explicit_hash = value::class_own_lookup(class, "__hash__").is_some();
    if options.unsafe_hash && explicit_hash {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("Cannot overwrite attribute __hash__ in class {class_name}"),
        );
    }
    if !explicit_hash {
        if options.unsafe_hash || (options.eq && options.frozen) {
            let entry = dataclass_hash_entry as *const () as usize;
            let function = value::function_new(entry, 1, format!("{class_name}.__hash__"));
            heap::push_scoped_root(function);
            value::function_set_signature(
                function,
                vec![value::ParamMeta {
                    name: "self".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                }],
            );
            value::function_set_full_entry(function, entry);
            install_class_method(class, "__hash__", function, hydro_ir::MethodKind::Normal);
        } else if options.eq {
            value::class_set_attr(class, "__hash__".to_string(), NONE);
        }
    }

    // A frozen dataclass rejects writes and deletes through its own
    // `__setattr__`/`__delattr__`; the native `__init__` bypasses them.
    if options.frozen {
        for (name, entry, arity) in [
            (
                "__setattr__",
                dataclass_frozen_setattr_entry as *const () as usize,
                3usize,
            ),
            (
                "__delattr__",
                dataclass_frozen_delattr_entry as *const () as usize,
                2usize,
            ),
        ] {
            if value::class_own_lookup(class, name).is_some() {
                continue;
            }
            let function = value::function_new(entry, arity, format!("{class_name}.{name}"));
            heap::push_scoped_root(function);
            let mut signature = vec![value::ParamMeta {
                name: "self".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            }];
            signature.push(value::ParamMeta {
                name: "name".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            });
            if arity == 3 {
                signature.push(value::ParamMeta {
                    name: "value".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                });
            }
            value::function_set_signature(function, signature);
            value::function_set_full_entry(function, entry);
            install_class_method(class, name, function, hydro_ir::MethodKind::Normal);
        }
    }

    if options.match_args && value::class_own_lookup(class, "__match_args__").is_none() {
        let mut names = Vec::new();
        for (name, field) in &fields {
            if !field_flag(*field, "init", true) || field_kw_only(*field, false) {
                continue;
            }
            let item = value::str_alloc(name.clone());
            heap::push_scoped_root(item);
            names.push(item);
        }
        let names = value::tuple_new(names);
        heap::push_scoped_root(names);
        value::class_set_attr(class, "__match_args__".to_string(), names);
    }

    class
}

/// Synthesized `__init__`: assigns every `init=True` field from the bound
/// parameter slots (in metadata order), materializes default factories, then
/// calls `__post_init__` when the class has one.
extern "C" fn dataclass_init_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass __init__ needs a receiver");
    }
    // SAFETY: the wrapper/full-entry ABI passes the receiver in slot 0.
    let receiver = unsafe { *argv };
    let Some(class) = value::instance_class_value(receiver) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dataclass __init__ called on a non-instance",
        );
    };
    let sentinel = dataclasses_has_default_factory();
    let pairs = dataclass_metadata_pairs(class);
    let roots = heap::root_values(&[receiver]);
    let mut position = 1usize;
    let mut initvars: Vec<i64> = Vec::new();
    for (name, field) in &pairs {
        if !field_flag(*field, "init", true) {
            continue;
        }
        // SAFETY: the binder filled one slot per init parameter, in metadata
        // order, after the receiver.
        let mut item = unsafe { *argv.add(position) };
        position += 1;
        if item == sentinel {
            let factory = value::instance_attr(*field, "default_factory").unwrap_or(NONE);
            item = crate::builtins::call(factory, 0, std::ptr::null());
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
        }
        if field_is_initvar(*field) {
            // An InitVar is an `__init__` parameter only: it is forwarded to
            // `__post_init__`, never stored on the instance.
            heap::push_scoped_root(item);
            initvars.push(item);
            continue;
        }
        let item_roots = heap::root_values(&[item]);
        value::instance_setattr(receiver, name.clone(), item);
        heap::release_roots(item_roots);
    }
    if value::class_lookup(class, "__post_init__").is_some() {
        crate::core::methods::call(
            receiver,
            b"__post_init__".as_ptr(),
            "__post_init__".len(),
            initvars.len(),
            initvars.as_ptr(),
        );
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    // A frozen class becomes immutable only after initialization; the
    // generated `__setattr__` checks this marker.
    if let Some(value::ClassEntry::Attr(params)) =
        value::class_lookup(class, "__dataclass_params__")
    {
        if value::instance_attr(params, "frozen").is_some_and(value::truthy) {
            value::instance_setattr(receiver, DATACLASS_INIT_MARKER.to_string(), TRUE);
        }
    }
    heap::release_roots(roots);
    NONE
}

thread_local! {
    /// Recursion depth of the synthesized `__repr__`, which renders `...` on
    /// a self-referential field like CPython's `reprlib.recursive_repr`.
    static DATACLASS_REPR_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Synthesized `__repr__`: `Name(field=value, ...)` for `repr=True` fields.
extern "C" fn dataclass_repr_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass __repr__ needs a receiver");
    }
    // SAFETY: the wrapper/full-entry ABI passes the receiver in slot 0.
    let receiver = unsafe { *argv };
    let Some(class) = value::instance_class_value(receiver) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dataclass __repr__ called on a non-instance",
        );
    };
    let depth = DATACLASS_REPR_DEPTH.with(|cell| {
        let depth = cell.get();
        cell.set(depth + 1);
        depth
    });
    let result = dataclass_repr_build(receiver, class, depth);
    DATACLASS_REPR_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
    result
}

fn dataclass_repr_build(receiver: i64, class: i64, depth: usize) -> i64 {
    if depth >= 64 {
        return value::str_alloc("...".to_string());
    }
    let class_name = value::class_display_name(class).unwrap_or("type");
    let mut text = String::with_capacity(class_name.len() + 16);
    text.push_str(class_name);
    text.push('(');
    let pairs = dataclass_metadata_pairs(class);
    let roots = heap::root_values(&[receiver]);
    let mut first = true;
    for (name, field) in pairs {
        if field_is_initvar(field) || !field_flag(field, "repr", true) {
            continue;
        }
        let item = crate::core::methods::getattr(receiver, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if !first {
            text.push_str(", ");
        }
        first = false;
        text.push_str(&name);
        text.push('=');
        text.push_str(&value::repr(item));
    }
    text.push(')');
    heap::release_roots(roots);
    value::str_alloc(text)
}

/// Synthesized `__eq__`: identity first, then class identity, then the
/// `compare=True` fields (CPython returns `NotImplemented` for another class).
extern "C" fn dataclass_eq_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass __eq__ needs a receiver");
    }
    // SAFETY: the method binder passes `self` then `other`.
    let receiver = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    if receiver == other {
        return TRUE;
    }
    let Some(class) = value::instance_class_value(receiver) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::instance_class_value(other) != Some(class) {
        return value::NOT_IMPLEMENTED;
    }
    let pairs = dataclass_metadata_pairs(class);
    let roots = heap::root_values(&[receiver, other]);
    for (name, field) in pairs {
        if field_is_initvar(field) || !field_flag(field, "compare", true) {
            continue;
        }
        let left = crate::core::methods::getattr(receiver, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let right = crate::core::methods::getattr(other, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let pair_roots = heap::root_values(&[left, right]);
        let equal = crate::ops::binop(crate::ops::OP_EQ, left, right);
        heap::release_roots(pair_roots);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        if !value::truthy(equal) {
            heap::release_roots(roots);
            return FALSE;
        }
    }
    heap::release_roots(roots);
    TRUE
}

/// One synthesized ordering method (`__lt__`/`__le__`/`__gt__`/`__ge__`).
extern "C" fn dataclass_lt_entry(argv: *const i64) -> i64 {
    dataclass_order(argv, crate::ops::OP_LT)
}

extern "C" fn dataclass_le_entry(argv: *const i64) -> i64 {
    dataclass_order(argv, crate::ops::OP_LE)
}

extern "C" fn dataclass_gt_entry(argv: *const i64) -> i64 {
    dataclass_order(argv, crate::ops::OP_GT)
}

extern "C" fn dataclass_ge_entry(argv: *const i64) -> i64 {
    dataclass_order(argv, crate::ops::OP_GE)
}

/// Compares the `compare=True` field tuple of two same-class instances, like
/// CPython's generated ordering methods (a different class yields
/// `NotImplemented`).
fn dataclass_order(argv: *const i64, op: u32) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass comparison needs a receiver");
    }
    // SAFETY: the method binder passes `self` then `other`.
    let receiver = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    let Some(class) = value::instance_class_value(receiver) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::instance_class_value(other) != Some(class) {
        return value::NOT_IMPLEMENTED;
    }
    let pairs = dataclass_metadata_pairs(class);
    let roots = heap::root_values(&[receiver, other]);
    let mut left = Vec::with_capacity(pairs.len());
    let mut right = Vec::with_capacity(pairs.len());
    for (name, field) in pairs {
        if field_is_initvar(field) || !field_flag(field, "compare", true) {
            continue;
        }
        let left_value = crate::core::methods::getattr(receiver, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let right_value = crate::core::methods::getattr(other, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let pair_roots = heap::root_values(&[left_value, right_value]);
        left.push(left_value);
        right.push(right_value);
        heap::release_roots(pair_roots);
    }
    let left_tuple = value::tuple_new(left);
    let right_tuple = value::tuple_new(right);
    let tuple_roots = heap::root_values(&[left_tuple, right_tuple]);
    let result = crate::ops::binop(op, left_tuple, right_tuple);
    heap::release_roots(tuple_roots);
    heap::release_roots(roots);
    result
}

/// Hidden marker a frozen dataclass sets after its initializer finishes.
const DATACLASS_INIT_MARKER: &str = "\u{0}dataclass_initialized";

/// Frozen dataclass `__setattr__`: the initializing writes (before the marker
/// is set) are allowed through `object.__setattr__`; every later write raises
/// `FrozenInstanceError`.
extern "C" fn dataclass_frozen_setattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name, value)`.
    let (receiver, name, new_value) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    if name == DATACLASS_INIT_MARKER {
        value::instance_setattr(receiver, name.to_string(), new_value);
        return NONE;
    }
    if value::instance_attr(receiver, DATACLASS_INIT_MARKER).is_some() {
        return raise_frozen_instance_error(&format!("cannot assign to field {name:?}"));
    }
    value::instance_setattr(receiver, name.to_string(), new_value);
    NONE
}

/// Frozen dataclass `__delattr__`: every delete raises `FrozenInstanceError`.
extern "C" fn dataclass_frozen_delattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name)`.
    let name = unsafe { *argv.add(1) };
    let name = value::as_str(name).unwrap_or("");
    raise_frozen_instance_error(&format!("cannot delete field {name:?}"))
}

/// The cached `dataclasses.FrozenInstanceError` class (`AttributeError`).
fn frozen_instance_error_class() -> i64 {
    const KEY: &str = "dataclasses.FrozenInstanceError.class";
    const GENERATION: &str = "dataclasses.FrozenInstanceError.generation";
    let generation =
        value::encode_int(i64::try_from(crate::heap::generation()).unwrap_or(i64::MAX))
            .unwrap_or(NONE);
    if globals::registry_get(GENERATION) == Some(generation) {
        if let Some(class) = globals::registry_get(KEY) {
            return class;
        }
    }
    let base = exc::exception_class(exc::ATTRIBUTE_ERROR);
    let class = value::class_new("FrozenInstanceError".to_string(), base, Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    globals::registry_set(GENERATION, generation);
    heap::release_roots(roots);
    class
}

/// Raises `FrozenInstanceError(message)`.
fn raise_frozen_instance_error(message: &str) -> i64 {
    let class = frozen_instance_error_class();
    let text = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[class, text]);
    let instance = crate::builtins::call(class, 1, &text as *const i64);
    let result = if exc::pending() {
        NONE
    } else {
        exc::raise_value(instance)
    };
    heap::release_roots(roots);
    result
}

/// Synthesized `__hash__`: `hash(tuple(field values))` over the compared (or
/// per-field-hash-overridden) fields, like CPython's `_hash_add`.
extern "C" fn dataclass_hash_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "dataclass __hash__ needs a receiver");
    }
    // SAFETY: the wrapper/full-entry ABI passes the receiver in slot 0.
    let receiver = unsafe { *argv };
    let Some(class) = value::instance_class_value(receiver) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dataclass __hash__ called on a non-instance",
        );
    };
    let missing = dataclasses_missing();
    let pairs = dataclass_metadata_pairs(class);
    let roots = heap::root_values(&[receiver]);
    let mut values = Vec::with_capacity(pairs.len());
    for (name, field) in pairs {
        if field_is_initvar(field) {
            continue;
        }
        let include = match value::instance_attr(field, "hash") {
            Some(item) if item != NONE && item != missing => value::truthy(item),
            _ => field_flag(field, "compare", true),
        };
        if !include {
            continue;
        }
        let item = crate::core::methods::getattr(receiver, name.as_ptr(), name.len());
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        heap::push_scoped_root(item);
        values.push(item);
    }
    let values = value::tuple_new(values);
    let value_roots = heap::root_values(&[values]);
    let result = crate::core::builtins::hash(values);
    heap::release_roots(value_roots);
    heap::release_roots(roots);
    result
}

/// The keyword-only tail of `make_dataclass`, in declaration order; positions
/// 2 and later of the argument vector map onto it.
const MAKE_DATACLASS_TAIL: [&str; 14] = [
    "bases",
    "namespace",
    "init",
    "repr",
    "eq",
    "order",
    "unsafe_hash",
    "frozen",
    "match_args",
    "kw_only",
    "slots",
    "weakref_slot",
    "module",
    "decorator",
];

/// `dataclasses.make_dataclass(cls_name, fields, *, ...)`: builds a class from
/// `(name[, type[, field]])` descriptors and applies the dataclass
/// transformation (or the supplied `decorator`).
fn dataclasses_make_dataclass(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut source = args.to_vec();
    source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = heap::root_values(&source);
    let result = dataclasses_make_dataclass_inner(args, keywords);
    heap::release_roots(roots);
    result
}

fn dataclasses_make_dataclass_inner(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() < 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            "make_dataclass() missing required arguments",
        );
    }
    let Some(class_name) = value::as_str(args[0]).map(str::to_string) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "make_dataclass() argument 'cls_name' must be str",
        );
    };
    let mut slots: Vec<i64> = args[2..].to_vec();
    for (name, item) in keywords {
        let Some(index) = MAKE_DATACLASS_TAIL
            .iter()
            .position(|parameter| *parameter == name.as_str())
        else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("make_dataclass() got an unexpected keyword argument '{name}'"),
            );
        };
        while slots.len() <= index {
            slots.push(NONE);
        }
        slots[index] = *item;
    }
    if slots.len() > MAKE_DATACLASS_TAIL.len() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "make_dataclass() takes 2 positional arguments but {} were given",
                args.len()
            ),
        );
    }
    let slot = |index: usize| slots.get(index).copied().unwrap_or(NONE);

    // Bases: a tuple/list of classes, or a single class for convenience.
    let bases_value = slot(0);
    let bases: Vec<i64> = if bases_value == NONE {
        Vec::new()
    } else if let Some(items) = value::as_tuple(bases_value).or_else(|| value::as_list(bases_value))
    {
        items.to_vec()
    } else if value::as_class(bases_value).is_some() {
        vec![bases_value]
    } else {
        return exc::raise_with_message(TYPE_ERROR, "bases must be a tuple of types");
    };
    for &base in &bases {
        if value::as_class(base).is_none() {
            return exc::raise_with_message(TYPE_ERROR, "bases must be a tuple of types");
        }
    }

    let namespace_value = slot(1);
    let namespace_pairs: Vec<(i64, i64)> = if namespace_value == NONE {
        Vec::new()
    } else {
        match value::as_dict(namespace_value) {
            Some(pairs) => pairs.to_vec(),
            None => {
                return exc::raise_with_message(TYPE_ERROR, "namespace must be a dict");
            }
        }
    };

    let mut options = DataclassOptions::default();
    for (index, name) in DATACLASS_OPTION_NAMES.iter().enumerate() {
        let item = slot(2 + index);
        if item != NONE {
            options.set(name, item);
        }
    }
    let module = slot(12);
    let decorator = slot(13);

    let field_items: Vec<i64> = match value::as_list(args[1])
        .map(|items| items.to_vec())
        .or_else(|| value::as_tuple(args[1]).map(|items| items.to_vec()))
    {
        Some(items) => items,
        None => match crate::builtins::star_sequence(args[1]) {
            Ok(items) => {
                for &item in &items {
                    heap::push_scoped_root(item);
                }
                items
            }
            Err(error) => return error,
        },
    };

    let annotations = value::dict_new(Vec::new());
    heap::push_scoped_root(annotations);
    let defaults = value::dict_new(Vec::new());
    heap::push_scoped_root(defaults);
    let mut seen: Vec<String> = Vec::with_capacity(field_items.len());
    for item in field_items {
        let parts: Option<Vec<i64>> = value::as_tuple(item)
            .map(|parts| parts.to_vec())
            .or_else(|| value::as_list(item).map(|parts| parts.to_vec()));
        let (name, annotation, spec) = match (value::as_str(item), parts) {
            (Some(text), _) => (text.to_string(), NONE, NONE),
            (None, Some(parts)) if parts.len() == 2 => {
                let Some(name) = value::as_str(parts[0]).map(str::to_string) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "Field names must be strings",
                    );
                };
                (name, parts[1], NONE)
            }
            (None, Some(parts)) if parts.len() == 3 => {
                let Some(name) = value::as_str(parts[0]).map(str::to_string) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "Field names must be strings",
                    );
                };
                (name, parts[1], parts[2])
            }
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("Invalid field: {}", value::repr(item)),
                );
            }
        };
        if !is_python_identifier(&name) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("Field names must be valid identifiers: {name:?}"),
            );
        }
        if seen.contains(&name) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("Field name duplicated: {name:?}"),
            );
        }
        seen.push(name.clone());
        let key = value::str_alloc(name.clone());
        heap::push_scoped_root(key);
        container::dict_set(annotations, key, annotation);
        if spec != NONE {
            let default_key = value::str_alloc(name);
            heap::push_scoped_root(default_key);
            container::dict_set(defaults, default_key, spec);
        }
    }

    // Build the class namespace: user entries first, then the field defaults,
    // then the annotations the decorator reads.
    let namespace = value::dict_new(Vec::new());
    heap::push_scoped_root(namespace);
    for (key, item) in namespace_pairs {
        container::dict_set(namespace, key, item);
    }
    let default_pairs = value::as_dict(defaults)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    for (key, item) in default_pairs {
        container::dict_set(namespace, key, item);
    }
    let annotations_key = value::str_alloc("__annotations__".to_string());
    heap::push_scoped_root(annotations_key);
    container::dict_set(namespace, annotations_key, annotations);

    let name_value = value::str_alloc(class_name);
    heap::push_scoped_root(name_value);
    let bases = value::tuple_new(bases);
    heap::push_scoped_root(bases);
    let class = crate::builtins::type_build_class_keywords(
        NONE,
        name_value,
        bases,
        namespace,
        &[],
    );
    if exc::pending() {
        return NONE;
    }
    heap::push_scoped_root(class);

    if module != NONE {
        if value::as_str(module).is_none() {
            return exc::raise_with_message(TYPE_ERROR, "module must be str");
        }
        value::class_set_attr(class, "__module__".to_string(), module);
    }

    if decorator == NONE {
        return apply_dataclass(class, options);
    }
    // Forward the option set exactly like CPython's `decorator(cls, ...)`.
    let mut words = Vec::with_capacity(DATACLASS_OPTION_NAMES.len() * 2);
    for name in DATACLASS_OPTION_NAMES {
        let key = value::str_alloc(name.to_string());
        heap::push_scoped_root(key);
        words.push(key);
        words.push(value::bool_value(options.get(name)));
    }
    let arguments = [class];
    crate::builtins::call_kw(
        decorator,
        1,
        arguments.as_ptr(),
        DATACLASS_OPTION_NAMES.len(),
        words.as_ptr(),
    )
}

/// Whether `name` is a Python identifier (`make_dataclass` validation).
fn is_python_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first == '_' || first.is_alphabetic()) {
        return false;
    }
    characters.all(|character| character == '_' || character.is_alphanumeric())
}

/// The private `_FIELD_INITVAR` marker stored in a synthesized field's
/// `_field_type`; `fields()`/`asdict()` skip such pseudo-fields, while the
/// generated `__init__` still binds them and forwards them to `__post_init__`.
fn dataclass_initvar_marker() -> i64 {
    if let Some(cached) = globals::registry_get("dataclasses._FIELD_INITVAR") {
        return cached;
    }
    let class = if let Some(class) = globals::registry_get("dataclasses._FieldType.class") {
        class
    } else {
        let class = value::class_new("_FieldType".to_string(), NONE, Vec::new());
        let class_roots = heap::root_values(&[class]);
        globals::registry_set("dataclasses._FieldType.class", class);
        heap::release_roots(class_roots);
        class
    };
    let class_roots = heap::root_values(&[class]);
    let marker = value::instance_new(class);
    let roots = heap::root_values(&[marker]);
    globals::registry_set("dataclasses._FIELD_INITVAR", marker);
    heap::release_roots(roots);
    heap::release_roots(class_roots);
    marker
}

/// Whether an annotation is `dataclasses.InitVar` (bare, or the class that
/// `InitVar[...]` yields in this runtime).
fn annotation_is_initvar(annotation: i64) -> bool {
    if value::class_display_name(annotation) == Some("InitVar") {
        return true;
    }
    if value::instance_class_value(annotation)
        .and_then(value::class_display_name)
        == Some("InitVar")
    {
        return true;
    }
    value::as_str(annotation).is_some_and(|text| {
        let text = text.trim();
        text == "InitVar"
            || text.starts_with("InitVar[")
            || text.ends_with(".InitVar")
            || text.contains(".InitVar[")
    })
}

fn field_is_initvar(field: i64) -> bool {
    value::instance_attr(field, "_field_type") == Some(dataclass_initvar_marker())
}

/// Materialises a `dataclasses` constant; `None` means the name is not one of
/// this module's constants.
fn dataclasses_constant(name: &str) -> Option<i64> {
    match name {
        // The frontend expands a statically visible `@dataclass`; a module
        // compiled at runtime evaluates the decorator expression, so the
        // module attribute is the real callable.
        "dataclass" => Some(dataclass_function()),
        "InitVar" => Some(dataclasses_initvar_class()),
        // `Field` is a real class: `dataclasses.field()` returns instances of
        // it and `isinstance`/`type` observe the cached class.
        "Field" => Some(dataclasses_field_class()),
        // `MISSING` is the unique sentinel omitted `field()` settings carry,
        // so `field().default is MISSING` holds.
        "MISSING" => Some(dataclasses_missing()),
        // `KW_ONLY`: the pseudo-field annotation that switches the following
        // dataclass fields to keyword-only parameters.
        "KW_ONLY" => Some(dataclasses_kw_only()),
        "_HAS_DEFAULT_FACTORY" => Some(dataclasses_has_default_factory()),
        // `FrozenInstanceError`: the exception a frozen write raises.
        "FrozenInstanceError" => Some(frozen_instance_error_class()),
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

fn dataclasses_function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    if name == "dataclass" {
        return Some(&DATACLASS_FUNCTION_SPEC);
    }
    CLASS_GETITEM_SPECS.iter().find(|spec| spec.name == name)
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(dataclasses_call),
    call_kw: Some(dataclasses_call_kw_hook),
    constant: Some(dataclasses_constant),
    // `dataclasses.dataclass` is also a callable value (the module constant),
    // so a call through that value resolves its arity and keyword support
    // here; the central spec only declares the constant.
    function_spec: Some(dataclasses_function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod synthesis_tests {
    use super::*;
    use crate::modules::helpers::test_support::{call, call_kw, get, int, message, string};

    fn call_value(function: i64, args: &[i64]) -> i64 {
        crate::builtins::call(function, args.len(), args.as_ptr())
    }

    fn call_value_kw(function: i64, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
        let mut words = Vec::with_capacity(keywords.len() * 2);
        for (name, item) in keywords {
            words.push(string(name));
            words.push(*item);
        }
        crate::builtins::call_kw(
            function,
            args.len(),
            args.as_ptr(),
            keywords.len(),
            words.as_ptr(),
        )
    }

    fn annotated_class(name: &str, annotations: Vec<(&str, i64)>) -> i64 {
        let class = value::class_new(name.to_string(), value::NONE, Vec::new());
        let pairs: Vec<(i64, i64)> = annotations
            .into_iter()
            .map(|(field, annotation)| (string(field), annotation))
            .collect();
        value::class_set_attr(
            class,
            "__annotations__".to_string(),
            value::dict_new(pairs),
        );
        class
    }

    #[test]
    fn dataclass_synthesizes_init_repr_eq_and_field_order() {
        exc::init();
        let class = annotated_class("Point", vec![("x", int(0)), ("y", int(0))]);
        value::class_set_attr(class, "y".to_string(), int(2));

        let decorated = call("dataclasses", "dataclass", &[class]);
        assert_eq!(decorated, class);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(call("dataclasses", "is_dataclass", &[class]), TRUE);

        let fields = value::as_tuple(call("dataclasses", "fields", &[class])).expect("field tuple");
        assert_eq!(fields.len(), 2);
        assert_eq!(
            value::instance_attr(fields[0], "name").and_then(value::as_str),
            Some("x")
        );
        assert_eq!(
            value::instance_attr(fields[1], "name").and_then(value::as_str),
            Some("y")
        );
        assert_eq!(value::instance_attr(fields[1], "default"), Some(int(2)));

        let instance = call_value(class, &[int(1)]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "x"), Some(int(1)));
        assert_eq!(value::instance_attr(instance, "y"), Some(int(2)));
        assert_eq!(value::repr(instance), "Point(x=1, y=2)");

        let same = call_value(class, &[int(1)]);
        assert_eq!(
            crate::ops::binop(crate::ops::OP_EQ, instance, same),
            TRUE
        );
        let different = call_value(class, &[int(9)]);
        assert_eq!(
            crate::ops::binop(crate::ops::OP_EQ, instance, different),
            FALSE
        );

        let by_keyword = call_value_kw(class, &[], &[("x", int(4)), ("y", int(5))]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(by_keyword, "x"), Some(int(4)));
        assert_eq!(value::instance_attr(by_keyword, "y"), Some(int(5)));

        // A missing required field is the binder's TypeError, not a `None`
        // stored on the instance.
        exc::init();
        assert_eq!(call_value(class, &[]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn dataclass_kw_only_and_default_factory() {
        exc::init();
        let class = annotated_class(
            "Kw",
            vec![
                ("a", int(0)),
                ("_", get("dataclasses", "KW_ONLY")),
                ("b", int(0)),
            ],
        );
        let factory = value::builtin_function_new(hydro_ir::Builtin::List);
        let factory_field = call_kw("dataclasses", "field", &[], &[("default_factory", factory)]);
        value::class_set_attr(class, "b".to_string(), factory_field);

        assert_eq!(call("dataclasses", "dataclass", &[class]), class);
        assert!(!exc::pending(), "{}", message());

        let instance = call_value(class, &[int(1)]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "a"), Some(int(1)));
        assert_eq!(
            value::as_list(value::instance_attr(instance, "b").expect("b factory result"))
                .map(|items| items.len()),
            Some(0)
        );

        // `b` sits after `_: KW_ONLY`, so a second positional argument is
        // rejected.
        exc::init();
        assert_eq!(call_value(class, &[int(1), int(2)]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        exc::init();
        let by_keyword =
            call_value_kw(class, &[int(1)], &[("b", value::list_new(vec![int(7)]))]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(
            value::as_list(value::instance_attr(by_keyword, "b").expect("b"))
                .map(|items| items.to_vec()),
            Some(vec![int(7)])
        );
    }

    extern "C" fn mark_post_init(argv: *const i64) -> i64 {
        // SAFETY: a bound method receives its receiver in slot 0.
        let receiver = unsafe { *argv };
        value::instance_setattr(receiver, "post".to_string(), int(1));
        NONE
    }

    #[test]
    fn dataclass_calls_post_init_and_make_dataclass_builds_a_class() {
        exc::init();
        let post_init = value::function_new(
            mark_post_init as *const () as usize,
            1,
            "__post_init__".to_string(),
        );
        let class = value::class_new(
            "WithPost".to_string(),
            value::NONE,
            vec![("__post_init__".to_string(), post_init)],
        );
        value::class_set_attr(
            class,
            "__annotations__".to_string(),
            value::dict_new(vec![(string("x"), int(0))]),
        );
        assert_eq!(call("dataclasses", "dataclass", &[class]), class);
        assert!(!exc::pending(), "{}", message());
        let instance = call_value(class, &[int(3)]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "x"), Some(int(3)));
        assert_eq!(value::instance_attr(instance, "post"), Some(int(1)));

        // `make_dataclass("Made", ["x", ("y", int, field(default=7))])`.
        let default_field = call_kw("dataclasses", "field", &[], &[("default", int(7))]);
        let fields = value::list_new(vec![
            string("x"),
            value::tuple_new(vec![string("y"), int(0), default_field]),
        ]);
        let roots = crate::heap::root_values(&[fields, default_field]);
        let made = call("dataclasses", "make_dataclass", &[string("Made"), fields]);
        crate::heap::release_roots(roots);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(call("dataclasses", "is_dataclass", &[made]), TRUE);
        let field_objects =
            value::as_tuple(call("dataclasses", "fields", &[made])).expect("field tuple");
        assert_eq!(field_objects.len(), 2);
        assert_eq!(
            value::instance_attr(field_objects[0], "name").and_then(value::as_str),
            Some("x")
        );
        assert_eq!(
            value::instance_attr(field_objects[1], "name").and_then(value::as_str),
            Some("y")
        );
        let instance = call_value(made, &[int(1)]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "x"), Some(int(1)));
        assert_eq!(value::instance_attr(instance, "y"), Some(int(7)));
    }

    #[test]
    fn dataclass_accepts_decorator_options_and_returns_a_decorator() {
        exc::init();
        let class = annotated_class("Opt", vec![("v", int(0))]);
        let decorator = call_kw(
            "dataclasses",
            "dataclass",
            &[],
            &[("frozen", TRUE), ("kw_only", TRUE)],
        );
        assert!(value::as_function(decorator).is_some());
        assert_eq!(call_value(decorator, &[class]), class);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(call("dataclasses", "is_dataclass", &[class]), TRUE);
        assert_eq!(
            value::as_tuple(call("dataclasses", "fields", &[class])).map(|items| items.len()),
            Some(1)
        );

        // `kw_only=True` makes the only field keyword-only.
        exc::init();
        assert_eq!(call_value(class, &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        exc::init();
        let instance = call_value_kw(class, &[], &[("v", int(5))]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "v"), Some(int(5)));

        // The zero-argument call form also returns the decorator value.
        assert!(value::as_function(call("dataclasses", "dataclass", &[])).is_some());
    }
}

#[cfg(test)]
mod tests;

//! `__future__`: the compile-time feature records.
//!
//! `from __future__ import ...` statements are handled by the parser and never
//! re-exported at runtime. The module attributes are CPython's `_Feature`
//! instances (not booleans): `pydoc` and the CPython tests test them with
//! `isinstance(obj, __future__._Feature)` and read
//! `getOptionalRelease()`/`getMandatoryRelease()`. Each record is a real
//! instance of the `_Feature` class the parent module registers, with the
//! documented `optional`, `mandatory` and `compiler_flag` attributes, and it is
//! cached per heap generation so repeated reads observe one object (CPython
//! module attributes are singletons).
//!
//! `all_feature_names` and `__all__` return fresh lists on every access, like
//! the mutable module attributes. The `CO_*` compiler-flag constants carry
//! CPython's values.

use super::ModuleDef;

use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR};
use crate::heap;
use crate::ops;
use crate::value::{self, NONE};

/// `all_feature_names`, in CPython's declaration order.
const ALL_FEATURE_NAMES: &[&str] = &[
    "nested_scopes",
    "generators",
    "division",
    "absolute_import",
    "with_statement",
    "print_function",
    "unicode_literals",
    "barry_as_FLUFL",
    "generator_stop",
    "annotations",
];

/// One `_Feature` declaration: release tuples and the compiler flag.
///
/// A release tuple is `(major, minor, micro, level, serial)`; `mandatory` is
/// `None` for `annotations`.
struct Feature {
    name: &'static str,
    optional: (i64, i64, i64, &'static str, i64),
    mandatory: Option<(i64, i64, i64, &'static str, i64)>,
    compiler_flag: i64,
}

const FEATURES: &[Feature] = &[
    Feature {
        name: "nested_scopes",
        optional: (2, 1, 0, "beta", 1),
        mandatory: Some((2, 2, 0, "alpha", 0)),
        compiler_flag: 0x0010,
    },
    Feature {
        name: "generators",
        optional: (2, 2, 0, "alpha", 1),
        mandatory: Some((2, 3, 0, "final", 0)),
        compiler_flag: 0,
    },
    Feature {
        name: "division",
        optional: (2, 2, 0, "alpha", 2),
        mandatory: Some((3, 0, 0, "alpha", 0)),
        compiler_flag: 0x20000,
    },
    Feature {
        name: "absolute_import",
        optional: (2, 5, 0, "alpha", 1),
        mandatory: Some((3, 0, 0, "alpha", 0)),
        compiler_flag: 0x40000,
    },
    Feature {
        name: "with_statement",
        optional: (2, 5, 0, "alpha", 1),
        mandatory: Some((2, 6, 0, "alpha", 0)),
        compiler_flag: 0x80000,
    },
    Feature {
        name: "print_function",
        optional: (2, 6, 0, "alpha", 2),
        mandatory: Some((3, 0, 0, "alpha", 0)),
        compiler_flag: 0x100000,
    },
    Feature {
        name: "unicode_literals",
        optional: (2, 6, 0, "alpha", 2),
        mandatory: Some((3, 0, 0, "alpha", 0)),
        compiler_flag: 0x200000,
    },
    Feature {
        name: "barry_as_FLUFL",
        optional: (3, 1, 0, "alpha", 2),
        mandatory: Some((4, 0, 0, "alpha", 0)),
        compiler_flag: 0x400000,
    },
    Feature {
        name: "generator_stop",
        optional: (3, 5, 0, "beta", 1),
        mandatory: Some((3, 7, 0, "alpha", 0)),
        compiler_flag: 0x800000,
    },
    Feature {
        name: "annotations",
        optional: (3, 7, 0, "beta", 1),
        mandatory: None,
        compiler_flag: 0x1000000,
    },
];

/// Names exported by `__future__.__all__`: `all_feature_names` plus every
/// feature name, matching `Lib/__future__.py`.
const DUNDER_ALL: &[&str] = &[
    "all_feature_names",
    "nested_scopes",
    "generators",
    "division",
    "absolute_import",
    "with_statement",
    "print_function",
    "unicode_literals",
    "barry_as_FLUFL",
    "generator_stop",
    "annotations",
];

fn feature(name: &str) -> Option<&'static Feature> {
    FEATURES.iter().find(|entry| entry.name == name)
}

/// Builds one Python string list, rooting the list while it grows.
fn string_list(items: &[&str]) -> i64 {
    let list = value::list_new(Vec::with_capacity(items.len()));
    let roots = heap::root_values(&[list]);
    for &item in items {
        let text = value::str_alloc(item.to_string());
        container::list_append(list, text);
    }
    heap::release_roots(roots);
    list
}

/// `all_feature_names`: a fresh list on every access.
fn all_feature_names() -> i64 {
    string_list(ALL_FEATURE_NAMES)
}

fn cache_generation_key() -> &'static str {
    "__future__.generation"
}

fn cached_feature(name: &str) -> Option<i64> {
    let generation = ops::int_result(heap::generation() as i64);
    if globals::registry_get(cache_generation_key()) != Some(generation) {
        return None;
    }
    globals::registry_get(&format!("__future__.feature.{name}"))
}

fn cache_feature(name: &str, instance: i64) {
    globals::registry_set(
        cache_generation_key(),
        ops::int_result(heap::generation() as i64),
    );
    globals::registry_set(&format!("__future__.feature.{name}"), instance);
}

fn version_tuple(release: (i64, i64, i64, &'static str, i64)) -> i64 {
    let major = ops::int_result(release.0);
    let minor = ops::int_result(release.1);
    let micro = ops::int_result(release.2);
    let level = value::str_alloc(release.3.to_string());
    let serial = ops::int_result(release.4);
    let roots = heap::root_values(&[level]);
    let tuple = value::tuple_new(vec![major, minor, micro, level, serial]);
    heap::release_roots(roots);
    tuple
}

/// The cached `_Feature` instance for `entry`.
fn feature_instance(entry: &'static Feature) -> i64 {
    if let Some(cached) = cached_feature(entry.name) {
        return cached;
    }
    // The class value is owned (and cached) by this module; reading it here
    // keeps `isinstance(x, __future__._Feature)` true.
    let class = future_feature_class();
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[class]);
    let optional = version_tuple(entry.optional);
    heap::push_scoped_root(optional);
    let mandatory = match entry.mandatory {
        Some(release) => version_tuple(release),
        None => NONE,
    };
    heap::push_scoped_root(mandatory);
    let compiler_flag = ops::int_result(entry.compiler_flag);
    let instance = value::instance_new(class);
    heap::push_scoped_root(instance);
    value::instance_setattr(instance, "optional".to_string(), optional);
    value::instance_setattr(instance, "mandatory".to_string(), mandatory);
    value::instance_setattr(instance, "compiler_flag".to_string(), compiler_flag);
    cache_feature(entry.name, instance);
    heap::release_roots(roots);
    instance
}

/// Materialises the module constant `name`.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "all_feature_names" => all_feature_names(),
        "__all__" => string_list(DUNDER_ALL),
        _ => {
            if let Some(entry) = feature(name) {
                return feature_instance(entry);
            }
            let flag = match name {
                "CO_NESTED" => Some(0x0010),
                "CO_GENERATOR_ALLOWED" => Some(0),
                "CO_FUTURE_DIVISION" => Some(0x20000),
                "CO_FUTURE_ABSOLUTE_IMPORT" => Some(0x40000),
                "CO_FUTURE_WITH_STATEMENT" => Some(0x80000),
                "CO_FUTURE_PRINT_FUNCTION" => Some(0x100000),
                "CO_FUTURE_UNICODE_LITERALS" => Some(0x200000),
                "CO_FUTURE_BARRY_AS_BDFL" => Some(0x400000),
                "CO_FUTURE_GENERATOR_STOP" => Some(0x800000),
                "CO_FUTURE_ANNOTATIONS" => Some(0x1000000),
                _ => None,
            };
            match flag {
                Some(flag) => ops::int_result(flag),
                None => exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    &format!("module '__future__' has no attribute '{name}'"),
                ),
            }
        }
    }
}

extern "C" fn future_feature_init_entry(argv: *const i64) -> i64 {
    // SAFETY: four declared parameter slots.
    let args = unsafe { std::slice::from_raw_parts(argv, 4) };
    let instance = args[0];
    value::instance_setattr(instance, "optional".to_string(), args[1]);
    value::instance_setattr(instance, "mandatory".to_string(), args[2]);
    value::instance_setattr(instance, "compiler_flag".to_string(), args[3]);
    NONE
}

/// `_Feature.getOptionalRelease()`.
extern "C" fn future_feature_optional_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter.
    value::instance_attr(unsafe { *argv }, "optional").unwrap_or(NONE)
}

/// `_Feature.getMandatoryRelease()`.
extern "C" fn future_feature_mandatory_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter.
    value::instance_attr(unsafe { *argv }, "mandatory").unwrap_or(NONE)
}

/// `_Feature.__repr__`: `_Feature(optional, mandatory, compiler_flag)`.
extern "C" fn future_feature_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter.
    let instance = unsafe { *argv };
    let optional = value::instance_attr(instance, "optional").unwrap_or(NONE);
    let mandatory = value::instance_attr(instance, "mandatory").unwrap_or(NONE);
    let compiler_flag = value::instance_attr(instance, "compiler_flag").unwrap_or(NONE);
    value::str_alloc(format!(
        "_Feature({}, {}, {})",
        value::repr(optional),
        value::repr(mandatory),
        value::repr(compiler_flag)
    ))
}

/// Cached `__future__._Feature` class value.
///
/// `pydoc` uses it as an `isinstance` target; the real class also constructs
/// instances with the three documented attributes and their getters.
fn future_feature_class() -> i64 {
    const KEY: &str = "__future__._Feature";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let self_param = || value::ParamMeta {
        name: "self".to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    };
    let positional = |name: &str| value::ParamMeta {
        name: name.to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    };
    let init = value::native_function_new("__future__", "_Feature.__init__", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            self_param(),
            positional("optionalRelease"),
            positional("mandatoryRelease"),
            positional("compiler_flag"),
        ],
    );
    value::function_set_full_entry(init, future_feature_init_entry as *const () as usize);
    let optional = value::native_function_new("__future__", "_Feature.getOptionalRelease", 1);
    value::function_set_signature(optional, vec![self_param()]);
    value::function_set_full_entry(
        optional,
        future_feature_optional_entry as *const () as usize,
    );
    let mandatory = value::native_function_new("__future__", "_Feature.getMandatoryRelease", 1);
    value::function_set_signature(mandatory, vec![self_param()]);
    value::function_set_full_entry(
        mandatory,
        future_feature_mandatory_entry as *const () as usize,
    );
    let repr = value::native_function_new("__future__", "_Feature.__repr__", 1);
    value::function_set_signature(repr, vec![self_param()]);
    value::function_set_full_entry(repr, future_feature_repr_entry as *const () as usize);
    let roots = heap::root_values(&[init, optional, mandatory, repr]);
    let class = value::class_new_full(
        "_Feature".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
            (
                "getOptionalRelease".to_string(),
                optional,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "getMandatoryRelease".to_string(),
                mandatory,
                hydro_ir::MethodKind::Normal,
            ),
            ("__repr__".to_string(), repr, hydro_ir::MethodKind::Normal),
        ],
        Vec::new(),
    );
    heap::release_roots(roots);
    globals::registry_set(KEY, class);
    class
}

/// Adapts [`constant`] to the registry constant hook, keeping the legacy
/// `("__future__", "_Feature")` arm ahead of the generic name lookup.
fn constant_adapter(name: &str) -> Option<i64> {
    match name {
        "_Feature" => Some(future_feature_class()),
        _ => Some(constant(name)),
    }
}

/// Attributes the legacy module-get block materialises before the central
/// spec lookup.
fn getattr(name: &str) -> Option<i64> {
    match name {
        "CO_FUTURE_BARRY_AS_BDFL" => Some(crate::modules::encode_int(0x400000)),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    constant: Some(constant_adapter),
    getattr: Some(getattr),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;


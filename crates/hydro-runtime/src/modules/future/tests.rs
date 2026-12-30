#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

fn strings(list: i64) -> Vec<&'static str> {
    value::as_list(list)
        .expect("list value")
        .iter()
        .map(|item| value::as_str(*item).expect("string element"))
        .collect()
}

fn class_name(instance: i64) -> String {
    value::instance_class_value(instance)
        .and_then(|class| value::as_class(class).map(|class| class.name.clone()))
        .unwrap_or_default()
}

#[test]
fn features_are_feature_instances() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    for entry in FEATURES {
        let instance = constant(entry.name);
        assert!(!exc::pending(), "{}", entry.name);
        assert_eq!(class_name(instance), "_Feature", "{}", entry.name);
        let optional = value::instance_attr(instance, "optional").expect("optional");
        assert_eq!(
            value::as_tuple(optional).map(<[i64]>::len),
            Some(5),
            "{}",
            entry.name
        );
        let flag = value::instance_attr(instance, "compiler_flag").expect("flag");
        assert_eq!(
            value::as_integer(flag),
            Some(entry.compiler_flag),
            "{}",
            entry.name
        );
    }
}

#[test]
fn feature_instances_are_stable_and_barry_is_disabled_value() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let first = constant("annotations");
    let second = constant("annotations");
    assert_eq!(first, second, "feature records are module singletons");
    let mandatory = value::instance_attr(first, "mandatory").expect("mandatory");
    assert_eq!(mandatory, NONE);
    assert_eq!(
        value::as_integer(constant("CO_FUTURE_BARRY_AS_BDFL")),
        Some(0x400000)
    );
}

#[test]
fn all_feature_names_and_dunder_all_are_fresh_lists() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let first = constant("all_feature_names");
    let second = constant("all_feature_names");
    assert_ne!(first, second, "each lookup allocates a new list");
    assert_eq!(strings(first), ALL_FEATURE_NAMES);
    assert_eq!(strings(constant("__all__")), DUNDER_ALL);
    assert!(!exc::pending());
}

#[test]
fn unknown_names_raise_attribute_error() {
    exc::init();
    constant("missing");
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn future_and_types_are_reachable() {
    exc::init();
    // CPython exposes every feature as a `__future__._Feature` instance
    // (never a boolean); the record's `compiler_flag` identifies it.
    for (name, flag) in [
        ("annotations", 0x1000000),
        ("generator_stop", 0x800000),
        ("division", 0x20000),
        ("absolute_import", 0x40000),
        ("print_function", 0x100000),
        ("unicode_literals", 0x200000),
    ] {
        let feature = get("__future__", name);
        assert!(!exc::pending(), "{name}");
        assert_eq!(
            value::instance_class_name(feature),
            Some("_Feature"),
            "{name} must be a _Feature instance"
        );
        assert_eq!(
            value::instance_attr(feature, "compiler_flag"),
            Some(int(flag)),
            "{name} compiler_flag"
        );
    }
    // `barry_as_FLUFL` is a feature record too, not `False`.
    assert_eq!(
        value::instance_class_name(get("__future__", "barry_as_FLUFL")),
        Some("_Feature")
    );

    let class = value::as_class(get("types", "TracebackType")).expect("class value");
    assert_eq!(class.name, "traceback");

    let mapping = value::dict_new(vec![(string("a"), int(1))]);
    let namespace = call("types", "SimpleNamespace", &[mapping]);
    // `SimpleNamespace` is a real instance with a live `__dict__`, so the
    // constructor mapping lands in the instance attribute table.
    assert_eq!(value::instance_attr(namespace, "a"), Some(int(1)));
    assert_eq!(
        value::instance_class_name(namespace),
        Some("SimpleNamespace")
    );
    assert!(!exc::pending());
}

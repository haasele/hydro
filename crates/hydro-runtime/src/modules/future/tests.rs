use super::*;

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

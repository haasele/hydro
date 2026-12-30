#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{as_dict, as_str, dict_new, encode_int, str_alloc};

fn text(value_in: &str) -> i64 {
    str_alloc(value_in.to_string())
}

fn integer(value_in: i64) -> i64 {
    encode_int(value_in).expect("small integer")
}

fn pair(dict: i64, name: &str) -> Option<i64> {
    as_dict(dict)?
        .iter()
        .find_map(|(key, item)| (as_str(*key) == Some(name)).then_some(*item))
}

fn class_with_annotations(entries: &[(&str, i64)]) -> i64 {
    let pairs: Vec<(i64, i64)> = entries
        .iter()
        .map(|(name, item)| (text(name), *item))
        .collect();
    let annotations = dict_new(pairs);
    let roots = heap::root_values(&[annotations]);
    let class = value::class_new("Model".to_string(), NONE, Vec::new());
    let class_roots = heap::root_values(&[class]);
    value::class_set_attr(class, "__annotations__".to_string(), annotations);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

#[test]
fn format_members_are_the_intenum_values() {
    exc::init();
    assert_eq!(value::as_integer(constant("VALUE")), Some(1));
    assert_eq!(value::as_integer(constant("FORWARDREF")), Some(3));
    assert_eq!(value::as_integer(constant("STRING")), Some(4));
    let format = constant("Format");
    assert!(value::as_class(format).is_some());
    let member = methods::getattr(format, "FORWARDREF".as_ptr(), 10);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    // The members are `IntEnum`-like instances: `.value` is the integer
    // and `__eq__`/`__int__` accept it as one.
    assert_eq!(
        value::instance_attr(member, "value").and_then(value::as_integer),
        Some(3)
    );
    assert_eq!(
        value::instance_attr(member, "name").and_then(value::as_str),
        Some("FORWARDREF")
    );
    assert_eq!(format_member(member), Some(3));
}

#[test]
fn get_annotations_returns_a_fresh_copy_of_class_annotations() {
    exc::init();
    let string_type = value::class_new("str".to_string(), NONE, Vec::new());
    let model = class_with_annotations(&[("name", string_type), ("age", integer(0))]);
    let first = get_annotations(&[model], &[]);
    assert!(!exc::pending());
    assert_eq!(pair(first, "name"), Some(string_type));
    assert_eq!(pair(first, "age"), Some(integer(0)));
    let second = get_annotations(&[model], &[]);
    assert_ne!(first, second, "each call returns a fresh dictionary");
}

#[test]
fn class_annotations_are_per_class_and_not_inherited() {
    exc::init();
    let string_type = value::class_new("str".to_string(), NONE, Vec::new());
    let base = class_with_annotations(&[("name", string_type)]);
    let roots = heap::root_values(&[base]);
    let child = value::class_new("Child".to_string(), base, Vec::new());
    heap::release_roots(roots);
    let annotations = get_annotations(&[child], &[]);
    assert!(!exc::pending());
    assert!(
        value::as_dict(annotations).is_some_and(|pairs| pairs.is_empty()),
        "a subclass without its own annotations must report an empty mapping"
    );
    let inherited = get_annotations(&[base], &[]);
    assert_eq!(pair(inherited, "name"), Some(string_type));
}

#[test]
fn forwardref_format_keeps_evaluated_values() {
    exc::init();
    let string_type = value::class_new("str".to_string(), NONE, Vec::new());
    let model = class_with_annotations(&[("name", string_type)]);
    let result = get_annotations(
        &[model],
        &[("format".to_string(), integer(FORMAT_FORWARDREF))],
    );
    assert!(!exc::pending());
    assert_eq!(pair(result, "name"), Some(string_type));
}

#[test]
fn string_format_renders_annotation_values() {
    exc::init();
    let string_type = value::class_new("str".to_string(), NONE, Vec::new());
    let model = class_with_annotations(&[
        ("name", string_type),
        ("literal", text("AlreadyAForwardRef")),
    ]);
    let result = get_annotations(&[model], &[("format".to_string(), integer(FORMAT_STRING))]);
    assert!(!exc::pending());
    assert_eq!(
        pair(result, "name").and_then(as_str),
        Some("str"),
        "a builtin class renders by its plain name"
    );
    assert_eq!(
        pair(result, "literal").and_then(as_str),
        Some("AlreadyAForwardRef"),
        "string annotations pass through unchanged"
    );
}

#[test]
fn unsupported_and_fake_global_formats_raise_value_error() {
    exc::init();
    let model = class_with_annotations(&[]);
    let _ = get_annotations(&[model], &[("format".to_string(), integer(9))]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    let _ = exc::clear();
    let _ = get_annotations(
        &[model],
        &[(
            "format".to_string(),
            integer(FORMAT_VALUE_WITH_FAKE_GLOBALS),
        )],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    let _ = exc::clear();
}

extern "C" fn annotate_wrapper(argv: *const i64) -> i64 {
    // SAFETY: `call_annotate` passes exactly one format argument.
    let _format = unsafe { *argv };
    dict_new(vec![(text("x"), integer(1))])
}

extern "C" fn two_key_annotate(_argv: *const i64) -> i64 {
    dict_new(vec![(text("x"), integer(1))])
}

#[test]
fn class_annotate_is_evaluated_once_and_cached() {
    exc::init();
    let annotate = value::function_new_with_flags(
        two_key_annotate as *const () as usize,
        1,
        "annotate".to_string(),
        0,
    );
    let roots = heap::root_values(&[annotate]);
    let class = value::class_new("Protocol".to_string(), NONE, Vec::new());
    let class_roots = heap::root_values(&[class]);
    value::class_set_attr(class, "__annotate__".to_string(), annotate);

    let first = value::class_annotations(class).expect("evaluated mapping");
    assert!(!exc::pending());
    assert_eq!(pair(first, "x"), Some(integer(1)));
    match value::class_own_lookup(class, "__annotations__") {
        Some(value::ClassEntry::Attr(cached)) => {
            assert_eq!(
                cached, first,
                "the evaluated mapping is cached on the class"
            )
        }
        _ => panic!("`__annotations__` must be stored after evaluation"),
    }
    assert_eq!(value::class_annotations(class), Some(first));

    // `get_annotations` reports the cached mapping through a fresh copy.
    let copy = get_annotations(&[class], &[]);
    assert_eq!(pair(copy, "x"), Some(integer(1)));
    assert_ne!(copy, first);

    // The callable is per-class: a subclass reports its own empty mapping
    // instead of inheriting the base's annotations or `__annotate__`.
    let child = value::class_new("Child".to_string(), class, Vec::new());
    let child_roots = heap::root_values(&[child]);
    let child_annotations = value::class_annotations(child).expect("empty mapping");
    assert!(as_dict(child_annotations).is_some_and(<[(i64, i64)]>::is_empty));
    assert!(!exc::pending());

    heap::release_roots(child_roots);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
}

#[test]
fn call_annotate_function_invokes_a_generated_annotate_function() {
    exc::init();
    let annotate = value::function_new_with_flags(
        annotate_wrapper as *const () as usize,
        1,
        "annotate".to_string(),
        0,
    );
    let roots = heap::root_values(&[annotate]);
    let result = call_annotate(&[annotate, integer(FORMAT_VALUE)], &[]);
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(pair(result, "x"), Some(integer(1)));
}

#[test]
fn call_annotate_function_rejects_a_non_callable() {
    exc::init();
    let _ = call_annotate(&[text("not a function"), integer(FORMAT_VALUE)], &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    let _ = exc::clear();
}

#[test]
fn namespace_helper_reads_both_spellings() {
    exc::init();
    let annotate = value::native_function_new("annotationlib", "annotate", 1);
    let namespace = dict_new(vec![(text("__annotate__"), annotate)]);
    let roots = heap::root_values(&[annotate, namespace]);
    assert_eq!(get_annotate_from_namespace(&[namespace]), annotate);
    let legacy = dict_new(vec![(text("__annotate_func__"), annotate)]);
    assert_eq!(get_annotate_from_namespace(&[legacy]), annotate);
    heap::release_roots(roots);
}

#[test]
fn annotations_to_string_returns_a_fresh_dict() {
    exc::init();
    let source = dict_new(vec![(text("x"), text("Forward")), (text("y"), integer(2))]);
    let roots = heap::root_values(&[source]);
    let rendered = annotations_to_string_call(&[source]);
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(pair(rendered, "x").and_then(as_str), Some("Forward"));
    assert_eq!(pair(rendered, "y").and_then(as_str), Some("2"));
}

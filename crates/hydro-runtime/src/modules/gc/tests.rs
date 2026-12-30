#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[test]
fn garbage_is_one_persistent_empty_list() {
    // Keep a concurrent `hydro_runtime_init` reset from clearing the
    // registry between the two reads.
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let first = constant("garbage");
    assert!(!exc::pending());
    let second = constant("garbage");
    assert!(!exc::pending());
    assert_eq!(first, second, "gc.garbage must keep a single identity");
    assert_eq!(value::as_list(first).map(|items| items.len()), Some(0));

    // The list is mutable, like CPython's module-level `gc.garbage`;
    // put it back the way it was so repeated runs see the empty list.
    let item = ops::int_result(7);
    if let Some(mut items) = value::list_items_mut(first) {
        items.push(item);
    }
    assert_eq!(
        value::as_list(constant("garbage")).map(|items| items.len()),
        Some(1)
    );
    if let Some(mut items) = value::list_items_mut(first) {
        items.pop();
    }
    assert_eq!(
        value::as_list(constant("garbage")).map(|items| items.len()),
        Some(0)
    );
}

#[test]
fn debug_flags_round_trip() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    assert_eq!(set_debug(ops::int_result(DEBUG_LEAK)), NONE);
    assert_eq!(get_debug(), ops::int_result(DEBUG_LEAK));
    assert_eq!(set_debug(ops::int_result(0)), NONE);
    assert_eq!(get_debug(), ops::int_result(0));
    assert!(!exc::pending());
}

#[test]
fn thresholds_round_trip() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let args = [ops::int_result(1), ops::int_result(2), ops::int_result(3)];
    assert_eq!(set_threshold(&args), NONE);
    let values = call("get_threshold", &[]);
    let items = value::as_tuple(values).expect("threshold tuple");
    assert_eq!(value::as_integer(items[0]), Some(1));
    assert_eq!(value::as_integer(items[1]), Some(2));
    assert_eq!(value::as_integer(items[2]), Some(3));
    assert!(!exc::pending());
}

#[test]
fn referents_cover_containers_and_scalars() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let one = ops::int_result(1);
    let two = ops::int_result(2);
    let list = value::list_new(vec![one, two]);
    let got = call("get_referents", &[list]);
    let items = value::as_list(got).expect("referents list");
    assert_eq!(items.len(), 2);
    assert_eq!((items[0], items[1]), (one, two));
    assert_eq!(
        value::as_list(call("get_referents", &[one])).map(|items| items.len()),
        Some(0)
    );
    assert!(!exc::pending());
}

#[test]
fn freeze_pins_and_unfreezes() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    // A fresh test thread starts with an empty heap, and `freeze()` only
    // pins objects that are already live, so keep one allocated first.
    let _live = value::list_new(vec![ops::int_result(1)]);
    let before = get_freeze_count();
    assert_eq!(before, ops::int_result(0));
    call("freeze", &[]);
    assert!(
        value::as_integer(call("get_freeze_count", &[])).unwrap_or(0) > 0,
        "freeze pins live objects"
    );
    call("unfreeze", &[]);
    assert_eq!(call("get_freeze_count", &[]), ops::int_result(0));
    assert!(!exc::pending());
}

#[test]
fn is_tracked_matches_cpython_classification() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let tracked = [
        value::list_new(Vec::new()),
        value::dict_new(Vec::new()),
        value::set_new(Vec::new()),
        value::instance_new(value::class_new("T".to_string(), NONE, Vec::new())),
    ];
    for object in tracked {
        assert_eq!(
            is_tracked(object),
            value::TRUE,
            "{object:#x} must be tracked"
        );
    }

    let untracked = [
        NONE,
        value::TRUE,
        ops::int_result(7),
        value::str_alloc("text".to_string()),
        value::bytes_new(b"bytes".to_vec()),
        value::float_new(1.5),
        value::bytearray_new(Vec::new()),
        value::tuple_new(Vec::new()),
        value::instance_new(value::object_class()),
    ];
    for object in untracked {
        assert_eq!(
            is_tracked(object),
            value::FALSE,
            "{object:#x} must not be tracked"
        );
    }
    assert!(!exc::pending());
}

#[test]
fn unknown_constants_raise_attribute_error() {
    exc::init();
    assert_eq!(constant("missing"), NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

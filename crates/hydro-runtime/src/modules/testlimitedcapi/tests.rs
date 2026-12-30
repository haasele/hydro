#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::exc::{INDEX_ERROR, TYPE_ERROR};
use crate::modules::helpers::test_support::*;

fn take_index_error() -> String {
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    let message = value::to_string(exc::pending_value());
    exc::clear();
    message
}

#[test]
fn module_is_importable() {
    exc::init();
    assert!(
        hydro_ir::stdlib::module("_testlimitedcapi").is_some(),
        "_testlimitedcapi must be declared in the stdlib spec table"
    );
    assert_ne!(module_handle("_testlimitedcapi"), NONE);
}

#[test]
fn sequence_getitem_uses_raw_indices() {
    exc::init();
    let items = value::list_new(vec![int(10), int(20)]);
    let args = [items, int(0)];
    assert_eq!(
        as_int(call("_testlimitedcapi", "sequence_getitem", &args)),
        10
    );

    let args = [items, int(-1)];
    assert_eq!(call("_testlimitedcapi", "sequence_getitem", &args), NONE);
    assert_eq!(take_index_error(), "list index out of range");

    let args = [items, int(2)];
    assert_eq!(call("_testlimitedcapi", "sequence_getitem", &args), NONE);
    assert_eq!(take_index_error(), "list index out of range");
}

#[test]
fn sequence_setitem_and_delitem_use_raw_indices() {
    exc::init();
    let items = value::list_new(vec![int(1), int(2), int(3)]);

    let args = [items, int(1), int(100)];
    assert_eq!(call("_testlimitedcapi", "sequence_setitem", &args), NONE);
    assert_eq!(
        value::as_list(items)
            .map(|items| items.iter().map(|item| as_int(*item)).collect::<Vec<_>>()),
        Some(vec![1, 100, 3])
    );

    // `PySequence_SetItem` normalises a negative index like the mapping
    // protocol; only the raw `sq_item` read keeps CPython's raw semantics.
    let args = [items, int(-1), int(5)];
    assert_eq!(call("_testlimitedcapi", "sequence_setitem", &args), NONE);
    assert!(!exc::pending());
    assert_eq!(
        value::as_list(items)
            .map(|items| items.iter().map(|item| as_int(*item)).collect::<Vec<_>>()),
        Some(vec![1, 100, 5])
    );

    let args = [items, int(0)];
    assert_eq!(call("_testlimitedcapi", "sequence_delitem", &args), NONE);
    assert_eq!(
        value::as_list(items)
            .map(|items| items.iter().map(|item| as_int(*item)).collect::<Vec<_>>()),
        Some(vec![100, 5])
    );

    let args = [items, int(-2)];
    assert_eq!(call("_testlimitedcapi", "sequence_delitem", &args), NONE);
    assert!(!exc::pending());
    assert_eq!(
        value::as_list(items)
            .map(|items| items.iter().map(|item| as_int(*item)).collect::<Vec<_>>()),
        Some(vec![5])
    );
}

#[test]
fn sequence_helpers_cover_bytearray() {
    exc::init();
    let bytes = value::bytearray_new(vec![42, 43]);
    let args = [bytes, int(0)];
    assert_eq!(
        as_int(call("_testlimitedcapi", "sequence_getitem", &args)),
        42
    );

    let args = [bytes, int(1), int(99)];
    assert_eq!(call("_testlimitedcapi", "sequence_setitem", &args), NONE);

    let args = [bytes, int(1)];
    assert_eq!(call("_testlimitedcapi", "sequence_delitem", &args), NONE);
    assert_eq!(
        value::as_bytearray(bytes).map(|bytes| bytes.to_vec()),
        Some(vec![42])
    );

    let args = [bytes, int(-1)];
    assert_eq!(call("_testlimitedcapi", "sequence_getitem", &args), NONE);
    assert_eq!(take_index_error(), "bytearray index out of range");
}

#[test]
fn sequence_helpers_reject_non_sequences() {
    exc::init();
    let dictionary = value::dict_new(vec![]);
    let args = [dictionary, int(0)];
    assert_eq!(call("_testlimitedcapi", "sequence_getitem", &args), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

use crate::modules::helpers::test_support::attribute;

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable")
}

fn string(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

fn new_cfield(type_class: i64, name: &str) -> i64 {
    let field = value::instance_new(cfield_class());
    let result = call(CFIELD_INIT, &[field, type_class, string(name)]);
    assert_eq!(result, NONE, "CField construction failed");
    assert!(!exc::pending(), "CField construction raised");
    field
}

#[test]
fn errno_round_trips_through_the_thread_slot() {
    exc::init();
    let previous = call("get_errno", &[]);
    assert_eq!(call("set_errno", &[int(32)]), NONE);
    assert_eq!(call("get_errno", &[]), int(32));
    // The copy is ctypes-private: it does not alias the system `errno`.
    #[cfg(target_os = "linux")]
    {
        // SAFETY: writing this thread's errno slot.
        unsafe { *libc::__errno_location() = 7 };
        assert_eq!(call("get_errno", &[]), int(32));
        // A `use_errno=True` call refreshes the copy from the system
        // value (`save_errno` is the post-call hook).
        // SAFETY: writing this thread's errno slot.
        unsafe { *libc::__errno_location() = 42 };
        save_errno();
        assert_eq!(call("get_errno", &[]), int(42));
    }
    assert_eq!(call("set_errno", &[previous]), NONE);
    assert_eq!(call("get_errno", &[]), previous);
    assert!(!exc::pending());
}

#[test]
fn set_errno_rejects_out_of_range_values() {
    exc::init();
    let huge = value::bigint_new(num_bigint::BigInt::from(i64::MAX));
    assert_eq!(call("set_errno", &[huge]), NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), i64::from(OVERFLOW_ERROR));
    exc::clear();
}

#[test]
fn cfield_records_the_declared_layout() {
    exc::init();
    let c_int = constant("c_int");
    let field = new_cfield(c_int, "value");
    assert_eq!(
        value::instance_attr(field, "name").and_then(value::as_str),
        Some("value")
    );
    assert_eq!(value::instance_attr(field, "type"), Some(c_int));
    assert_eq!(attr_int(field, "byte_size"), Some(4));
    assert_eq!(attr_int(field, "byte_offset"), Some(0));
    assert_eq!(attr_int(field, "size"), Some(4));
    assert_eq!(attr_int(field, "offset"), Some(0));
    assert_eq!(attr_int(field, "bit_size"), Some(32));
    assert_eq!(attr_int(field, "bit_offset"), Some(0));
    assert_eq!(attr_int(field, "index"), Some(0));
    assert!(!value::instance_attr(field, "is_bitfield").is_some_and(value::truthy));
    // The class is cached, so `ctypes.CField` is a stable identity.
    assert_eq!(constant("CField"), cfield_class());
    assert!(!exc::pending());
}

#[test]
fn cfield_accepts_the_legacy_type_first_form() {
    exc::init();
    let c_byte = constant("c_byte");
    let field = value::instance_new(cfield_class());
    assert_eq!(call(CFIELD_INIT, &[field, c_byte, string("x")]), NONE);
    assert_eq!(attr_int(field, "byte_size"), Some(1));
    assert_eq!(cfield_name(field).as_deref(), Ok("x"));
    assert!(!exc::pending());
}

#[test]
fn cfield_rejects_a_mismatched_byte_size() {
    exc::init();
    let field = value::instance_new(cfield_class());
    let c_byte = constant("c_byte");
    assert_eq!(
        call(
            CFIELD_INIT,
            &[
                field,
                string("a"),
                c_byte,
                int(2),
                int(2),
                NONE,
                NONE,
                int(1)
            ]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    let message = exc::render_exception(exc::pending_value()).expect("message");
    assert!(message.contains("does not match type size"), "{message}");
    exc::clear();
}

#[test]
fn cfield_rejects_an_overflowing_bitfield() {
    exc::init();
    let field = value::instance_new(cfield_class());
    let c_byte = constant("c_byte");
    assert_eq!(
        call(
            CFIELD_INIT,
            &[field, string("x"), c_byte, int(1), int(0), int(7), int(2)]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    let message = exc::render_exception(exc::pending_value()).expect("message");
    assert!(message.contains("overflows its type"), "{message}");
    exc::clear();
}

#[test]
fn cfield_descriptor_reads_and_writes_field_views() {
    exc::init();
    let c_int = constant("c_int");
    let field = new_cfield(c_int, "value");
    let structure = value::instance_new(structure_class());
    let view = call("_cdata_init", &[value::instance_new(c_int)]);
    assert_eq!(call("_cdata_set_value", &[view, int(1)]), NONE);
    value::instance_setattr(structure, "value".to_string(), view);

    // Class access returns the descriptor itself.
    assert_eq!(call(CFIELD_GET, &[field, NONE]), field);
    assert_eq!(call(CFIELD_GET, &[field, NONE, NONE]), field);
    // Instance access returns the materialised field view.
    assert_eq!(call(CFIELD_GET, &[field, structure]), view);
    // Assignment goes through the view's conversion rules.
    assert_eq!(call(CFIELD_SET, &[field, structure, int(7)]), NONE);
    assert_eq!(call("_cdata_get_value", &[view]), int(7));
    assert!(!exc::pending());
}

#[test]
fn cfield_descriptor_rejects_non_ctypes_instances() {
    exc::init();
    let field = new_cfield(constant("c_int"), "value");
    assert_eq!(call(CFIELD_GET, &[field, string("wrong type self")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
    assert_eq!(
        call(CFIELD_SET, &[field, string("wrong type self"), int(1)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn cfield_repr_names_the_field_and_its_type() {
    exc::init();
    let field = new_cfield(constant("c_int"), "value");
    let rendered = value::as_str(call(CFIELD_REPR, &[field])).expect("repr");
    assert!(rendered.contains("name=\"value\""), "{rendered}");
    assert!(rendered.contains("c_int"), "{rendered}");
    assert!(!exc::pending());
}

#[test]
fn dlopen_returns_a_real_handle() {
    exc::init();
    // `None` opens the main program, so the handle is a real `dlopen`
    // result rather than a fabricated one.
    let handle = call("dlopen", &[NONE]);
    assert!(handle > 0, "dlopen(None) returned {handle}");
    assert!(!exc::pending());
}

#[test]
fn dlopen_reports_missing_libraries() {
    exc::init();
    assert_eq!(
        call("dlopen", &[string("/nonexistent/hydro-missing.so")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(OS_ERROR));
    exc::clear();
}

#[cfg(not(windows))]
#[test]
fn windows_only_entries_raise_platform_errors() {
    exc::init();
    for (name, args) in [
        ("FreeLibrary", vec![int(1)]),
        ("GetLastError", Vec::new()),
        ("WinError", Vec::new()),
    ] {
        assert_eq!(call(name, &args), NONE, "{name} must raise on non-Windows");
        assert_eq!(exc::pending_tag(), i64::from(OS_ERROR), "{name}");
        let message = exc::render_exception(exc::pending_value()).expect("message");
        assert!(message.contains("only available on Windows"), "{message}");
        exc::clear();
    }
}

#[test]
fn wintypes_exposes_the_portable_aliases() {
    exc::init();
    let module = constant("wintypes");
    let state = value::as_module(module).expect("module value");
    assert_eq!(state.name(), "ctypes.wintypes");
    let dword = crate::modules::module_attr(state, "DWORD");
    assert_eq!(dword, simple_class(Simple::U64));
    let handle = crate::modules::module_attr(state, "HANDLE");
    assert_eq!(handle, simple_class(Simple::VoidP));
    assert_eq!(crate::modules::module_attr(state, "MAX_PATH"), int(260));
    // Pointer aliases are real `POINTER` classes.
    let lpdword = crate::modules::module_attr(state, "LPDWORD");
    assert_eq!(class_kind(lpdword), Some("pointer"));
    // The structure aliases carry their declared fields.
    let rect = crate::modules::module_attr(state, "RECT");
    assert_eq!(class_kind(rect), Some("struct"));
    let long_size =
        value::as_integer(call("sizeof", &[simple_class(Simple::I64)])).expect("c_long size");
    assert_eq!(
        value::as_integer(call("sizeof", &[rect])),
        Some(long_size * 4)
    );
    // Repeated access returns the same module value.
    assert_eq!(constant("wintypes"), module);
    assert!(!exc::pending());
}

#[test]
fn com_error_is_an_oserror_subclass_with_the_documented_attributes() {
    exc::init();
    let class = constant("COMError");
    assert!(!exc::pending(), "COMError is missing");
    // `_ctypes` and `ctypes` share one class value.
    assert_eq!(constant("COMError"), class);

    let details = value::tuple_new(vec![string("description")]);
    let instance = crate::builtins::call(class, 3, [int(-1), string("text"), details].as_ptr());
    assert!(!exc::pending(), "COMError() raised");
    assert_eq!(value::as_integer(attribute(instance, "hresult")), Some(-1));
    assert_eq!(value::as_str(attribute(instance, "text")), Some("text"));
    let stored = attribute(instance, "details");
    assert!(!exc::pending(), "COMError attribute getters must not raise");
    assert_eq!(value::as_tuple(stored).map(|items| items.len()), Some(1));

    // `OSError` is the base class, so `except OSError` catches it.
    let oserror = crate::exc::exception_class(OS_ERROR);
    let isinstance = crate::modules::module_get_by_name("builtins", "isinstance");
    let matched = crate::builtins::call(isinstance, 2, [instance, oserror].as_ptr());
    assert!(!exc::pending(), "isinstance raised");
    assert_eq!(matched, value::TRUE);
}

use super::*;
use crate::exc::{NOT_IMPLEMENTED_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::modules::helpers::test_support::*;

fn text(value: &str) -> i64 {
    string(value)
}

/// Asserts the pending exception tag and returns its message, clearing it.
fn take_error(tag: u32) -> String {
    assert_eq!(
        exc::pending_tag(),
        i64::from(tag),
        "unexpected pending exception"
    );
    let message = value::to_string(exc::pending_value());
    exc::clear();
    message
}

#[test]
fn module_is_importable_and_lists_allocator_flags() {
    exc::init();
    assert!(
        hydro_ir::stdlib::module("_testcapi").is_some(),
        "_testcapi must be declared in the stdlib spec table"
    );
    let module = module_handle("_testcapi");
    assert_ne!(module, NONE);
    // Hydro objects live in the Rust allocator, not pymalloc/mimalloc.
    assert_eq!(get("_testcapi", "WITH_PYMALLOC"), FALSE);
    assert_eq!(get("_testcapi", "WITH_MIMALLOC"), FALSE);
}

#[test]
fn c_integer_limits_match_the_platform_types() {
    exc::init();
    let uchar_max = as_int(get("_testcapi", "UCHAR_MAX"));
    assert_eq!(uchar_max, u8::MAX as i64);
    let int_min = as_int(get("_testcapi", "INT_MIN"));
    assert_eq!(int_min, std::os::raw::c_int::MIN as i64);
    let ssize_max = as_int(get("_testcapi", "PY_SSIZE_T_MAX"));
    assert_eq!(ssize_max, isize::MAX as i64);
    // Values above the tagged-immediate range are real big integers.
    let ullong_max = as_big(get("_testcapi", "ULLONG_MAX"));
    assert_eq!(ullong_max, num_bigint::BigInt::from(u64::MAX));
}

#[test]
fn config_get_reports_no_debug_ranges() {
    exc::init();
    // Hydro code objects keep empty `co_positions`/`co_lines`.
    assert_eq!(
        call("_testcapi", "config_get", &[text("code_debug_ranges")]),
        FALSE
    );
    assert!(!exc::pending());
}

#[test]
fn config_get_rejects_unknown_options_like_pyconfig_get() {
    exc::init();
    assert_eq!(
        call("_testcapi", "config_get", &[text("NONEXISTENT_KEY")]),
        NONE
    );
    assert_eq!(
        take_error(VALUE_ERROR),
        "unknown config option name: NONEXISTENT_KEY"
    );
}

#[test]
fn config_get_requires_a_string_name() {
    exc::init();
    assert_eq!(call("_testcapi", "config_get", &[int(1)]), NONE);
    assert_eq!(
        take_error(TYPE_ERROR),
        "config_get(): argument 1 must be str, not int"
    );
}

#[test]
fn await_type_wraps_one_object_and_returns_it_from_await() {
    exc::init();
    // `getattr(_testcapi, 'awaitType')` resolves to a cached native class.
    let class = get("_testcapi", "awaitType");
    assert!(value::as_class(class).is_some(), "awaitType must be a class");
    assert_eq!(value::class_display_name(class), Some("awaitType"));
    assert_eq!(
        get("_testcapi", "awaitType"),
        class,
        "the class value must be cached, not rebuilt per lookup"
    );

    // `at(iter([1]))` stores the iterator itself; `__await__()` returns the
    // exact object, so `next(at(iter([1])).__await__())` sees the first item.
    let iterator = value::iter_new(value::list_new(vec![int(1)]));
    let roots = crate::heap::root_values(std::slice::from_ref(&iterator));
    let wrapped = call_value(class, &[iterator]);
    assert_eq!(value::instance_class_value(wrapped), Some(class));
    let method_roots = crate::heap::root_values(&[wrapped, iterator]);
    let await_method = attribute(wrapped, "__await__");
    let returned = call_value(await_method, &[]);
    crate::heap::release_roots(method_roots);
    assert_eq!(returned, iterator, "__await__() must return the stored object");
    let mut item = NONE;
    assert_eq!(crate::iter::iter_next(returned, &mut item), 1);
    crate::heap::release_roots(roots);
    assert_eq!(item, int(1));
    assert!(!exc::pending());
}

#[test]
fn unimplementable_allocator_and_subinterpreter_hooks_raise() {
    exc::init();
    assert_eq!(call("_testcapi", "set_nomemory", &[int(1), int(2)]), NONE);
    let message = take_error(NOT_IMPLEMENTED_ERROR);
    assert!(message.contains("allocation failures"), "{message}");

    assert_eq!(
        call("_testcapi", "run_in_subinterp", &[text("x = 1")]),
        NONE
    );
    let message = take_error(NOT_IMPLEMENTED_ERROR);
    assert!(message.contains("single interpreter"), "{message}");

    // No hooks are ever installed, so removing them is a true no-op.
    assert_eq!(call("_testcapi", "remove_mem_hooks", &[]), NONE);
    assert!(!exc::pending());
}

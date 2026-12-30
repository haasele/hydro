#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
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

#[test]
fn module_level_calling_conventions_return_the_module_as_self() {
    exc::init();
    let module = module_handle("_testcapi");

    let result = call("_testcapi", "meth_varargs", &[int(1), int(2)]);
    let outer = value::as_tuple(result).expect("(self, args)");
    assert_eq!(outer[0], module);
    assert_eq!(
        value::as_tuple(outer[1]).expect("args tuple").to_vec(),
        vec![int(1), int(2)]
    );

    // Empty `*args` and empty kwargs report an empty tuple and `None`.
    let result = call("_testcapi", "meth_fastcall_keywords", &[]);
    let outer = value::as_tuple(result).expect("(self, args, None)");
    assert_eq!(outer[0], module);
    assert!(value::as_tuple(outer[1]).expect("args").is_empty());
    assert_eq!(outer[2], NONE);

    let result = call("_testcapi", "meth_noargs", &[]);
    assert_eq!(result, module);
    let result = call("_testcapi", "meth_o", &[int(7)]);
    let outer = value::as_tuple(result).expect("(self, obj)");
    assert_eq!(outer[0], module);
    assert_eq!(outer[1], int(7));
    assert!(!exc::pending());
}

#[test]
fn keyword_calling_conventions_keep_the_keyword_names() {
    exc::init();
    let module = module_handle("_testcapi");
    let result = call_kw(
        "_testcapi",
        "meth_varargs_keywords",
        &[int(1)],
        &[("a", int(3)), ("b", int(4))],
    );
    let outer = value::as_tuple(result).expect("(self, args, kwargs)");
    assert_eq!(outer[0], module);
    assert_eq!(
        value::as_tuple(outer[1]).expect("args").to_vec(),
        vec![int(1)]
    );
    let keywords = value::as_dict(outer[2]).expect("kwargs dict");
    assert_eq!(keywords.len(), 2);
    assert_eq!(value::as_str(keywords[0].0), Some("a"));
    assert_eq!(keywords[0].1, int(3));
    assert_eq!(value::as_str(keywords[1].0), Some("b"));
    assert_eq!(keywords[1].1, int(4));
    assert!(!exc::pending());
}

#[test]
fn calling_convention_errors_match_cpython_messages() {
    exc::init();
    assert_eq!(call("_testcapi", "meth_noargs", &[int(1)]), NONE);
    assert_eq!(
        take_error(TYPE_ERROR),
        "meth_noargs() takes no arguments (1 given)"
    );
    assert_eq!(call("_testcapi", "meth_o", &[]), NONE);
    assert_eq!(
        take_error(TYPE_ERROR),
        "meth_o() takes exactly one argument (0 given)"
    );
    assert_eq!(
        call_kw(
            "_testcapi",
            "meth_varargs",
            &[int(1)],
            &[("k", int(2))]
        ),
        NONE
    );
    assert_eq!(
        take_error(TYPE_ERROR),
        "meth_varargs() takes no keyword arguments"
    );
}

#[test]
fn instance_class_and_static_methods_bind_the_expected_self() {
    exc::init();

    let instance_class = get("_testcapi", "MethInstance");
    assert!(value::as_class(instance_class).is_some());
    assert_eq!(
        get("_testcapi", "MethInstance"),
        instance_class,
        "the class value must keep one identity"
    );
    let instance = call_value(instance_class, &[]);
    assert_eq!(value::instance_class_value(instance), Some(instance_class));
    let varargs = attribute(instance, "meth_varargs");
    let outer = value::as_tuple(call_value(varargs, &[int(1), int(2)])).expect("(self, args)");
    assert_eq!(outer[0], instance);
    assert_eq!(
        value::as_tuple(outer[1]).expect("args").to_vec(),
        vec![int(1), int(2)]
    );
    let noargs = attribute(instance, "meth_noargs");
    assert_eq!(call_value(noargs, &[]), instance);
    let one = attribute(instance, "meth_o");
    let outer = value::as_tuple(call_value(one, &[int(9)])).expect("(self, obj)");
    assert_eq!(outer.to_vec(), vec![instance, int(9)]);

    // Class methods bind the owner class from the class and its instances.
    let owner = get("_testcapi", "MethClass");
    assert!(value::as_class(owner).is_some());
    let owner_instance = call_value(owner, &[]);
    for receiver in [owner, owner_instance] {
        let varargs = attribute(receiver, "meth_varargs");
        let outer = value::as_tuple(call_value(varargs, &[int(1)])).expect("(self, args)");
        assert_eq!(outer[0], owner);
    }
    // The descriptor binding also holds for a keyword call on an instance,
    // which is the path that used to hand the receiver the instance.
    let result = method_kw(
        owner_instance,
        "meth_varargs_keywords",
        &[int(1)],
        &[("x", int(2))],
    );
    let outer = value::as_tuple(result).expect("(self, args, kwargs)");
    assert_eq!(outer[0], owner);
    assert_eq!(value::as_tuple(outer[1]).expect("args").to_vec(), vec![int(1)]);
    let keywords = value::as_dict(outer[2]).expect("kwargs");
    assert_eq!(value::as_str(keywords[0].0), Some("x"));
    assert_eq!(keywords[0].1, int(2));

    // Static methods bind no receiver at all.
    let statics = get("_testcapi", "MethStatic");
    assert!(value::as_class(statics).is_some());
    let static_instance = call_value(statics, &[]);
    for receiver in [statics, static_instance] {
        let varargs = attribute(receiver, "meth_varargs");
        let outer = value::as_tuple(call_value(varargs, &[int(1)])).expect("(None, args)");
        assert_eq!(outer[0], NONE);
        assert_eq!(
            value::as_tuple(outer[1]).expect("args").to_vec(),
            vec![int(1)]
        );
    }
    let result = method_kw(
        static_instance,
        "meth_fastcall_keywords",
        &[int(1)],
        &[("x", int(2))],
    );
    let outer = value::as_tuple(result).expect("(None, args, kwargs)");
    assert_eq!(outer[0], NONE);
    assert_eq!(value::as_tuple(outer[1]).expect("args").to_vec(), vec![int(1)]);
    assert!(!exc::pending());
}

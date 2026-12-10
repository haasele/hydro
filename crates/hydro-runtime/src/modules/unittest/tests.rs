use super::*;
fn serial() -> std::sync::MutexGuard<'static, ()> {
    crate::heap::heap_reset_test_guard()
}

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("tagged int")
}

fn registry_len() -> usize {
    registry().len()
}

#[test]
fn test_case_has_the_expected_native_methods() {
    let _guard = serial();
    let case = test_case();
    assert_eq!(value::as_class(case).expect("class value").name, "TestCase");
    for name in [
        CASE_MARKER,
        "__init__",
        "run",
        "setUp",
        "tearDown",
        "addCleanup",
        "assertEqual",
        "assertRaises",
        "fail",
    ] {
        assert!(value::class_method(case, name).is_some(), "{name}");
    }
}

#[test]
fn skip_if_false_is_the_identity_decorator() {
    let _guard = serial();
    exc::init();
    let identity = skip_if(&[FALSE, value::str_alloc("why".to_string())], false);
    // The identity callable returns the decorated item unchanged.
    let function = value::identity_function_new("test_identity");
    assert_eq!(builtins::call(identity, 1, [function].as_ptr()), function);
    assert!(!exc::pending());
}

#[test]
fn assertion_helpers_pass_and_fail() {
    let _guard = serial();
    exc::init();
    assert_eq!(test_case_method("assertTrue", &[NONE, TRUE]), NONE);
    assert!(!exc::pending());

    exc::init();
    assert_eq!(test_case_method("assertFalse", &[NONE, FALSE]), NONE);
    assert!(!exc::pending());

    exc::init();
    assert_eq!(
        test_case_method("assertEqual", &[NONE, int(5), int(5)]),
        NONE
    );
    assert!(!exc::pending());

    exc::init();
    assert_eq!(test_case_method("assertIs", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());

    let list = value::list_new(vec![int(1), int(2), int(3)]);
    exc::init();
    assert_eq!(test_case_method("assertIn", &[NONE, int(2), list]), NONE);
    assert!(!exc::pending());

    exc::init();
    assert_eq!(test_case_method("assertTrue", &[NONE, FALSE]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ASSERTION_ERROR));
    assert!(exc::pending_value() != NONE);
    exc::clear();

    exc::init();
    assert_eq!(
        test_case_method("fail", &[NONE, value::str_alloc("boom".to_string())]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(ASSERTION_ERROR));
    exc::clear();
}

#[test]
fn registry_and_runner() {
    let _guard = serial();
    reset();
    exc::init();
    assert_eq!(registry_len(), 0);

    let case = test_case();
    let passing = value::class_new(
        "PassingCase".to_string(),
        case,
        vec![(
            "test_ok".to_string(),
            value::native_function_new("unittest", "_case_marker", 1),
        )],
    );
    assert!(value::as_class(passing).is_some());
    assert_eq!(registry_len(), 1);

    assert_eq!(call("main", &[]), NONE);
    assert!(
        !exc::pending(),
        "runner left exception: {}",
        value::to_string(exc::pending_value())
    );

    let failing = value::class_new(
        "FailingCase".to_string(),
        test_case(),
        vec![(
            "test_bad".to_string(),
            value::native_function_new("unittest", "_fail", 2),
        )],
    );
    assert!(value::as_class(failing).is_some());
    assert_eq!(registry_len(), 2);

    assert_eq!(call("main", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ASSERTION_ERROR));
    assert!(value::to_string(exc::pending_value()).contains("1 test(s) failed"));

    exc::init();
    reset();
    assert_eq!(registry_len(), 0);
}

#[test]
fn result_accounting_for_expected_failure_and_skip() {
    let _guard = serial();
    reset();
    exc::init();
    let case = test_case();
    let expected_class = value::class_new(
        "ExpectedCase".to_string(),
        case,
        vec![(
            "test_expected".to_string(),
            value::native_function_new("unittest", "TestCase.fail", 2),
        )],
    );
    value::class_set_attr(
        expected_class,
        "__unittest_expecting_failure__".to_string(),
        TRUE,
    );
    let skipped_class = value::class_new(
        "SkippedCase".to_string(),
        test_case(),
        vec![(
            "test_skipped".to_string(),
            value::native_function_new("unittest", "_case_marker", 1),
        )],
    );
    value::class_set_attr(skipped_class, "__unittest_skip__".to_string(), TRUE);
    value::class_set_attr(
        skipped_class,
        "__unittest_skip_why__".to_string(),
        value::str_alloc("not today".to_string()),
    );

    let result = new_test_result();
    let name = value::str_alloc("test_expected".to_string());
    let instance = builtins::call(expected_class, 1, std::slice::from_ref(&name).as_ptr());
    test_case_run(&[instance, result]);
    let name = value::str_alloc("test_skipped".to_string());
    let instance = builtins::call(skipped_class, 1, std::slice::from_ref(&name).as_ptr());
    test_case_run(&[instance, result]);

    assert_eq!(result_list_len(result, "expectedFailures"), 1);
    assert_eq!(result_list_len(result, "skipped"), 1);
    assert_eq!(result_list_len(result, "failures"), 0);
    assert_eq!(result_list_len(result, "errors"), 0);
    assert_eq!(result_integer(result, "testsRun"), Some(2));
    assert!(!exc::pending());
    reset();
}

#[test]
fn main_module_argument_selects_the_entry_unit() {
    let _guard = serial();
    exc::init();
    // No argument and an explicit `None` both mean the entry unit.
    assert_eq!(main_module(&[], &[]).as_deref(), Some(MAIN_MODULE));
    assert_eq!(main_module(&[NONE], &[]).as_deref(), Some(MAIN_MODULE));
    let named = value::str_alloc("pkg.tests".to_string());
    assert_eq!(main_module(&[named], &[]).as_deref(), Some("pkg.tests"));
    assert_eq!(
        main_module(&[], &[("module".to_string(), named)]).as_deref(),
        Some("pkg.tests")
    );
    let module = value::module_value("pkg.mod".to_string());
    assert_eq!(main_module(&[module], &[]).as_deref(), Some("pkg.mod"));
    assert!(!exc::pending());

    // A non-module, non-string argument is a `TypeError`, like CPython's
    // `module.__dict__` access.
    assert_eq!(main_module(&[TRUE], &[]), None);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn main_scan_merges_module_namespace_and_registry() {
    let _guard = serial();
    reset();
    exc::init();
    let case = test_case();
    // Entry-unit class: the sparse `__main__` store does not carry it, so
    // only the class registry can supply it.
    let defined = value::class_new_full(
        "DefinedCase".to_string(),
        case,
        Vec::new(),
        vec![(
            "__module__".to_string(),
            value::str_alloc(MAIN_MODULE.to_string()),
        )],
    );
    // A class imported by name into the module namespace: CPython's
    // `dir(module)` scan runs it even though its class body records
    // another module.
    let imported = value::class_new_full(
        "ImportedCase".to_string(),
        case,
        Vec::new(),
        vec![(
            "__module__".to_string(),
            value::str_alloc("test.mapping_tests".to_string()),
        )],
    );
    // A native registration with no `__module__` stays in the entry unit's
    // run, so no class silently disappears.
    let native = value::class_new("NativeCase".to_string(), case, Vec::new());
    // Defined in the helper module but never bound in `__main__`.
    let elsewhere = value::class_new_full(
        "ElsewhereCase".to_string(),
        case,
        Vec::new(),
        vec![(
            "__module__".to_string(),
            value::str_alloc("test.mapping_tests".to_string()),
        )],
    );

    globals::set(MAIN_MODULE, "ImportedCase", imported);
    let selected = module_test_classes(MAIN_MODULE);
    assert!(selected.contains(&defined));
    assert!(selected.contains(&imported));
    assert!(selected.contains(&native));
    assert!(!selected.contains(&elsewhere));
    // The namespace scan runs first; the registry supplies the rest.
    let imported_at = selected.iter().position(|class| *class == imported);
    let defined_at = selected.iter().position(|class| *class == defined);
    assert!(
        matches!((imported_at, defined_at), (Some(imported_at), Some(defined_at)) if imported_at < defined_at)
    );

    // An explicit module selection uses the same scan: the helper's own
    // classes are visible, the entry unit's are not.
    let helpers = module_test_classes("test.mapping_tests");
    assert!(helpers.contains(&imported));
    assert!(helpers.contains(&elsewhere));
    assert!(!helpers.contains(&defined));
    assert!(!helpers.contains(&native));

    globals::delete_value(MAIN_MODULE, "ImportedCase");
    assert!(!exc::pending());
    reset();
}

#[test]
fn load_tests_hook_ignores_missing_and_none_entries() {
    let _guard = serial();
    exc::init();
    let module = "unittest.load_tests_probe";
    assert_eq!(load_tests_hook(module), None);
    // CPython documents `load_tests = None` as "no hook".
    globals::set(module, "load_tests", NONE);
    assert_eq!(load_tests_hook(module), None);
    let hook = value::native_function_new("unittest", "_case_marker", 3);
    globals::set(module, "load_tests", hook);
    assert_eq!(load_tests_hook(module), Some(hook));
    globals::delete_value(module, "load_tests");
    assert!(!exc::pending());
}

#[test]
fn load_tests_returning_none_cannot_pass_silently() {
    let _guard = serial();
    exc::init();
    let module = "unittest.load_tests_none";
    // `_case_marker` accepts the hook's three arguments and returns None,
    // which CPython's runner then fails to call.
    let hook = value::native_function_new("unittest", "_case_marker", 3);
    globals::set(module, "load_tests", hook);
    assert_eq!(run_main(module), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
    globals::delete_value(module, "load_tests");
}

#[test]
fn load_tests_result_replaces_the_standard_tests() {
    let _guard = serial();
    reset();
    exc::init();
    let module = "unittest.load_tests_replace";
    // Standard discovery would run this failing test.
    let standard = value::class_new(
        "StandardProbe".to_string(),
        test_case(),
        vec![(
            "test_bad".to_string(),
            value::native_function_new("unittest", "_fail", 2),
        )],
    );
    value::class_set_attr(
        standard,
        "__module__".to_string(),
        value::str_alloc(module.to_string()),
    );
    // `_identity` returns the loader argument, a value that is not a test:
    // running it raises `TypeError` instead of reporting the standard
    // class' assertion failure, which proves the hook's result ran.
    let hook = value::native_function_new("unittest", "_identity", 3);
    globals::set(module, "load_tests", hook);
    assert_eq!(run_main(module), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
    globals::delete_value(module, "load_tests");
    reset();
}

#[test]
fn standard_run_reports_failures_without_a_hook() {
    let _guard = serial();
    reset();
    exc::init();
    let module = "unittest.standard_probe";
    let standard = value::class_new(
        "StandardOnly".to_string(),
        test_case(),
        vec![(
            "test_bad".to_string(),
            value::native_function_new("unittest", "_fail", 2),
        )],
    );
    value::class_set_attr(
        standard,
        "__module__".to_string(),
        value::str_alloc(module.to_string()),
    );
    assert_eq!(run_main(module), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ASSERTION_ERROR));
    assert!(value::to_string(exc::pending_value()).contains("1 test(s) failed"));
    exc::clear();
    reset();
}

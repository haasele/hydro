#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;
// The directory's own module dispatcher shadows the test-support helper.
use super::call;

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
fn additional_assertions_bind_the_instance_and_accept_msg() {
    let _guard = serial();
    exc::init();
    let case = call_value(test_case(), &[]);
    let builtin = |name: &str| crate::modules::module_get_by_name("builtins", name);
    // `self` must be supplied by the bound method call, not by the caller.
    assert_eq!(
        method(
            case,
            "assertIsSubclass",
            &[builtin("Exception"), builtin("object")]
        ),
        NONE
    );
    assert!(
        !exc::pending(),
        "assertIsSubclass left an exception: {}",
        value::to_string(exc::pending_value())
    );

    // A failing assertion reports `AssertionError`, and `msg` reaches the
    // message (proving the extra positional slot of the 3-to-4 spec).
    assert_eq!(
        method(
            case,
            "assertIsSubclass",
            &[builtin("int"), builtin("str"), string("boom")]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(ASSERTION_ERROR));
    let message = value::to_string(exc::pending_value());
    assert!(message.contains("boom"), "{message}");
    exc::clear();

    // The remaining dynamically dispatched assertions share the same binding.
    assert_eq!(
        method(case, "assertEndsWith", &[string("abc"), string("bc")]),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(
        method(
            case,
            "assertStartsWith",
            &[string("abc"), string("zz"), string("nope")]
        ),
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

#[test]
fn unittest_test_suite_container_and_run() {
    exc::init();
    let suite_class = get("unittest", "TestSuite");
    assert!(value::as_class(suite_class).is_some());
    // Repeated reads share one class value, so `is` and subclasses agree.
    assert_eq!(get("unittest", "TestSuite"), suite_class);

    // `TestSuite()` starts empty, with `_tests` as a real list.
    let suite = call_value(suite_class, &[]);
    assert!(!exc::pending());
    assert!(value::as_instance(suite).is_some());
    assert!(value::as_list(value::instance_attr(suite, "_tests").expect("_tests")).is_some());
    assert_eq!(as_int(crate::builtins::len(suite)), 0);
    assert_eq!(as_int(method(suite, "countTestCases", &[])), 0);

    // `addTest` and `addTests` keep insertion order.
    let first = call_value(get("unittest", "TestCase"), &[]);
    let second = call_value(get("unittest", "TestCase"), &[]);
    assert_eq!(method(suite, "addTest", &[first]), NONE);
    let more = value::list_new(vec![second]);
    let roots = heap::root_values(&[more]);
    assert_eq!(method(suite, "addTests", &[more]), NONE);
    heap::release_roots(roots);
    assert_eq!(as_int(crate::builtins::len(suite)), 2);
    assert_eq!(as_int(method(suite, "countTestCases", &[])), 2);

    // Iteration yields the stored tests in order.
    let iterator = crate::iter::iter_new(suite);
    let mut produced = Vec::new();
    loop {
        let mut item = NONE;
        if crate::iter::iter_next(iterator, &mut item) == 0 {
            break;
        }
        produced.push(item);
    }
    assert_eq!(produced, vec![first, second]);

    // `TestSuite(tests)` copies the constructor argument.
    let source = value::list_new(vec![second]);
    let roots = heap::root_values(&[source]);
    let copied = call_value(suite_class, &[source]);
    heap::release_roots(roots);
    assert_eq!(as_int(crate::builtins::len(copied)), 1);
    assert_eq!(as_int(method(copied, "countTestCases", &[])), 1);

    // A subclass inherits the container (doctest's `_DocTestSuite`).
    let derived = value::class_new("DerivedSuite".to_string(), suite_class, Vec::new());
    let derived_roots = heap::root_values(&[derived]);
    let instance = call_value(derived, &[]);
    // The instance lives only in this Rust local; without an explicit
    // root a collection triggered by the `addTest` call can reclaim it
    // (the `derived` class is rooted, but the instance is not).
    let instance_roots = heap::root_values(std::slice::from_ref(&instance));
    heap::release_roots(derived_roots);
    assert_eq!(as_int(crate::builtins::len(instance)), 0);
    assert_eq!(method(instance, "addTest", &[first]), NONE);
    assert_eq!(as_int(crate::builtins::len(instance)), 1);
    heap::release_roots(instance_roots);

    // Counts aggregate recursively through nested suites.
    let nested_list = value::list_new(vec![first, second]);
    let roots = heap::root_values(&[nested_list]);
    let nested = call_value(suite_class, &[nested_list]);
    heap::release_roots(roots);
    let outer_list = value::list_new(vec![nested]);
    let roots = heap::root_values(&[outer_list]);
    let outer = call_value(suite_class, &[outer_list]);
    heap::release_roots(roots);
    assert_eq!(as_int(method(outer, "countTestCases", &[])), 2);

    // `run(result)` forwards the caller's result object to nested suites
    // and returns it unchanged.
    let empty = call_value(suite_class, &[]);
    let runner_list = value::list_new(vec![empty]);
    let roots = heap::root_values(&[runner_list]);
    let runner = call_value(suite_class, &[runner_list]);
    heap::release_roots(roots);
    let result = string("result");
    let run_roots = heap::root_values(&[runner, result]);
    assert_eq!(method(runner, "run", &[result]), result);
    heap::release_roots(run_roots);
    assert!(!exc::pending());

    // A native `TestCase` now implements `run(result)`, so running one
    // with a non-result object reports the same error CPython does:
    // `TestCase.run` asks the result object for `startTest`, which a
    // string does not have.
    let cases_list = value::list_new(vec![first]);
    let roots = heap::root_values(&[cases_list]);
    let cases = call_value(suite_class, &[cases_list]);
    heap::release_roots(roots);
    let run_roots = heap::root_values(&[cases, result]);
    assert_eq!(method(cases, "run", &[result]), NONE);
    heap::release_roots(run_roots);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
}

#[test]
fn module_level_skip_becomes_a_skipped_test() {
    let _guard = serial();
    reset();
    exc::init();
    let suite = make_skipped_module_test(
        "test.test_clinic",
        "clinic directory could not be found",
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    let tests = value::instance_attr(suite, "_tests")
        .and_then(value::as_list)
        .expect("suite tests");
    assert_eq!(tests.len(), 1);
    let instance = tests[0];
    let class = value::as_instance(instance).expect("test instance").class;
    assert_eq!(class_name(class), "ModuleSkipped");
    let method = value::class_lookup(class, "test.test_clinic").expect("skipped method");
    let function = match method {
        value::ClassEntry::Method(_, function) => function,
        value::ClassEntry::Attr(function) => function,
    };
    assert!(attr_truthy(function, "__unittest_skip__"));
    assert_eq!(
        function_attr_text(function, "__unittest_skip_why__").as_deref(),
        Some("clinic directory could not be found")
    );
    reset();
}

#[test]
fn import_failures_are_not_reported_as_skips() {
    let _guard = serial();
    reset();
    exc::init();
    let loader = value::instance_new(test_loader_class());
    let error = exc::exception_value(crate::exc::IMPORT_ERROR, "boom", vec!["boom".to_string()]);
    let suite = import_failure_suite(loader, "broken_module", error);
    assert!(!exc::pending());
    let tests = value::instance_attr(suite, "_tests")
        .and_then(value::as_list)
        .expect("suite tests");
    let class = value::as_instance(tests[0])
        .map(|state| state.class)
        .expect("failed-test instance");
    assert_eq!(class_name(class), "_FailedTest");
    reset();
}

/// Decodes the `(actual_count, expected_count, element)` triples returned by
/// the `unittest.util` difference counters; the element is rendered for
/// comparison so both integers and strings can be checked.
fn difference_triples(result: i64) -> Vec<(i64, i64, String)> {
    value::as_list(result)
        .expect("difference list")
        .iter()
        .map(|triple| {
            let items = value::as_tuple(*triple).expect("difference tuple");
            (as_int(items[0]), as_int(items[1]), value::repr(items[2]))
        })
        .collect()
}

#[test]
fn util_count_diff_all_purpose_reports_mismatches() {
    let _guard = serial();
    exc::init();

    let actual = value::list_new(vec![int(1), int(1), int(2)]);
    let expected = value::list_new(vec![int(1), int(2), int(2)]);
    let roots = heap::root_values(&[actual, expected]);
    let result = util_call("_count_diff_all_purpose", &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(
        difference_triples(result),
        vec![(2, 1, "1".to_string()), (1, 2, "2".to_string())],
        "CPython reports (count_actual, count_expected, element)"
    );
    heap::release_roots(result_roots);

    // Duplicate expected-only elements form one triple, not one per element.
    let actual = value::list_new(vec![int(1)]);
    let expected = value::list_new(vec![int(1), int(4), int(4)]);
    let roots = heap::root_values(&[actual, expected]);
    let result = util_call("_count_diff_all_purpose", &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(difference_triples(result), vec![(0, 2, "4".to_string())]);
    heap::release_roots(result_roots);

    // Unorderable but equal elements (`dict`s) are counted by equality.
    let first = value::dict_new(Vec::new());
    let second = value::dict_new(Vec::new());
    let actual = value::list_new(vec![first, second]);
    let expected = value::list_new(vec![first]);
    let roots = heap::root_values(&[actual, expected]);
    let result = util_call("_count_diff_all_purpose", &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(difference_triples(result), vec![(2, 1, "{}".to_string())]);
    heap::release_roots(result_roots);
}

#[test]
fn util_count_diff_hashable_counts_with_equality() {
    let _guard = serial();
    exc::init();

    // Same result shape as the all-purpose variant for hashable elements.
    let actual = value::list_new(vec![int(1), int(1), int(2)]);
    let expected = value::list_new(vec![int(1), int(2), int(2)]);
    let roots = heap::root_values(&[actual, expected]);
    let result = util_call("_count_diff_hashable", &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(
        difference_triples(result),
        vec![(2, 1, "1".to_string()), (1, 2, "2".to_string())]
    );
    heap::release_roots(result_roots);

    // Strings have no ordering relation to ints but are hashable; counting
    // must not require them to be orderable.
    let actual = value::list_new(vec![string("a"), string("b"), string("a")]);
    let expected = value::list_new(vec![string("a"), string("c")]);
    let roots = heap::root_values(&[actual, expected]);
    let result = util_call("_count_diff_hashable", &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(
        difference_triples(result),
        vec![
            (2, 1, "'a'".to_string()),
            (1, 0, "'b'".to_string()),
            (0, 1, "'c'".to_string()),
        ]
    );
    heap::release_roots(result_roots);

    // The hashable variant still rejects unhashable elements.
    let inner = value::list_new(vec![int(1)]);
    let sequence = value::list_new(vec![inner]);
    let roots = heap::root_values(&[inner, sequence]);
    let result = util_call("_count_diff_hashable", &[sequence, sequence]);
    heap::release_roots(roots);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn util_module_attributes_bind_callable_native_functions() {
    let _guard = serial();
    exc::init();

    for name in [
        "strclass",
        "safe_repr",
        "sorted_list_difference",
        "unorderable_list_difference",
        "_count_diff_all_purpose",
        "_count_diff_hashable",
        "three_way_cmp",
        "_common_shorten_repr",
    ] {
        let function = get("unittest.util", name);
        assert!(!exc::pending(), "unittest.util.{name} must be readable");
        let function = value::as_function(function)
            .unwrap_or_else(|| panic!("unittest.util.{name} must be a function value"));
        match &function.body {
            value::FunctionBody::Native { module, name: bound } => {
                assert_eq!(*module, "unittest.util");
                assert_eq!(*bound, name);
            }
            _ => panic!("unittest.util.{name} must dispatch natively"),
        }
    }

    // A value bound by `from unittest.util import ...` calls the helper.
    let function = get("unittest.util", "_count_diff_hashable");
    let actual = value::list_new(vec![int(1), int(1), int(2)]);
    let expected = value::list_new(vec![int(1), int(2), int(2)]);
    let roots = heap::root_values(&[function, actual, expected]);
    let result = call_value(function, &[actual, expected]);
    let result_roots = heap::root_values(std::slice::from_ref(&result));
    assert!(!exc::pending());
    assert_eq!(
        difference_triples(result),
        vec![(2, 1, "1".to_string()), (1, 2, "2".to_string())]
    );
    heap::release_roots(result_roots);
    heap::release_roots(roots);
}

#[test]
fn failure_report_preserves_a_multiline_assertion_message() {
    let _guard = serial();
    reset();
    exc::init();

    let result = new_test_result();
    let class = value::class_new(
        "MultilineCase".to_string(),
        test_case(),
        vec![(
            "test_multi".to_string(),
            value::native_function_new("unittest", "_case_marker", 1),
        )],
    );
    let name = value::str_alloc("test_multi".to_string());
    let instance = builtins::call(class, 1, std::slice::from_ref(&name).as_ptr());

    // A doctest failure message: several lines, including the Expected/Got
    // diff that the old last-line summary dropped.
    let message = concat!(
        "Failed doctest test for tut1\n",
        "  File \"test_descrtut.py\", line 0, in tut1\n",
        "\n",
        "----------------------------------------------------------------------\n",
        "Failed example:\n",
        "    print(defaultdict)\n",
        "Expected:\n",
        "    <class '__main__.defaultdict'>\n",
        "Got:\n",
        "    <class 'defaultdict'>",
    );
    assert_eq!(raise_assertion(message.to_string()), NONE);
    let error = error_tuple(exc::pending_value());
    let roots = heap::root_values(&[result, class, instance, error]);
    exc::clear();
    let args = [result, instance, error];
    assert_eq!(result_add_pair(&args, "failures"), NONE);

    let report = failure_report(result);
    // CPython's TextTestResult block: separator, `FAIL: description`,
    // separator, then the complete recorded text.
    assert!(report.starts_with("=".repeat(70).as_str()), "{report}");
    let header = format!(
        "FAIL: test_multi (MultilineCase.test_multi)\n{}\nTraceback (most recent call last):\n",
        "-".repeat(70)
    );
    assert!(report.contains(header.as_str()), "{report}");
    assert!(
        report.contains("AssertionError: Failed doctest test for tut1\n"),
        "{report}"
    );
    assert!(
        report.contains("Expected:\n    <class '__main__.defaultdict'>\n"),
        "{report}"
    );
    assert!(
        report.contains("Got:\n    <class 'defaultdict'>\n"),
        "{report}"
    );
    assert!(
        report.trim_end().ends_with("Got:\n    <class 'defaultdict'>"),
        "{report}"
    );

    heap::release_roots(roots);
    reset();
}

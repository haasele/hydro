#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(raw: &str) -> i64 {
    value::str_alloc(raw.to_string())
}

fn number(raw: i64) -> i64 {
    value::encode_int(raw).expect("tagged int")
}

fn default_stmt() -> i64 {
    value::native_function_new("timeit", "default_timer", 0)
}

#[test]
fn default_timer_is_monotonic_and_float() {
    exc::init();
    let first = call("default_timer", &[]);
    let second = call("default_timer", &[]);
    assert!(!exc::pending());
    let first = value::as_float(first).expect("float");
    let second = value::as_float(second).expect("float");
    assert!(first.is_finite());
    assert!(second >= first);
}

#[test]
fn timer_class_exposes_expected_methods() {
    let class = timer_class();
    assert!(value::class_method(class, "timeit").is_some());
    assert!(value::class_method(class, "repeat").is_some());
    assert!(value::class_method(class, "autorange").is_some());
}

#[test]
fn timer_constructor_stores_attributes() {
    exc::init();
    let stmt = default_stmt();
    let instance = match timer_from(Some(stmt), None, None) {
        Ok(instance) => instance,
        Err(error) => panic!("timer construction failed: {error}"),
    };
    assert_eq!(value::instance_attr(instance, "stmt"), Some(stmt));
    let timer = value::instance_attr(instance, "timer").expect("timer attr");
    assert!(is_default_timer(timer));
    assert!(!exc::pending());
}

#[test]
fn timeit_and_repeat_measure_calls() {
    exc::init();
    let stmt = default_stmt();
    let instance = match timer_from(Some(stmt), None, None) {
        Ok(instance) => instance,
        Err(error) => panic!("timer construction failed: {error}"),
    };
    let elapsed = call("_timer_timeit", &[instance, number(3)]);
    assert!(!exc::pending());
    assert!(value::as_float(elapsed).expect("float") >= 0.0);

    let results = call("_timer_repeat", &[instance, number(2), number(2)]);
    assert!(!exc::pending());
    let results = value::as_list(results).expect("list");
    assert_eq!(results.len(), 2);
    for result in results {
        assert!(value::as_float(*result).expect("float") >= 0.0);
    }
}

#[test]
fn autorange_returns_number_and_elapsed() {
    exc::init();
    let stmt = default_stmt();
    let instance = match timer_from(Some(stmt), None, None) {
        Ok(instance) => instance,
        Err(error) => panic!("timer construction failed: {error}"),
    };
    let result = call("_timer_autorange", &[instance]);
    assert!(!exc::pending());
    let values = value::as_tuple(result).expect("tuple");
    assert_eq!(values.len(), 2);
    let loops = value::as_integer(values[0]).expect("int");
    assert!(loops >= 1);
    let elapsed = value::as_float(values[1]).expect("float");
    assert!(elapsed >= AUTORANGE_TARGET);
}

#[test]
fn module_level_helpers() {
    exc::init();
    let stmt = default_stmt();
    let elapsed = call("timeit", &[stmt, NONE, NONE, number(2)]);
    assert!(!exc::pending());
    assert!(value::as_float(elapsed).expect("float") >= 0.0);

    let results = call("repeat", &[stmt, NONE, NONE, number(2), number(1)]);
    assert!(!exc::pending());
    assert_eq!(value::as_list(results).expect("list").len(), 2);
}

#[test]
fn reindent_matches_cpython() {
    exc::init();
    let check = |source: &str, indent: i64, expected: &str| {
        let result = call("reindent", &[text(source), number(indent)]);
        assert!(!exc::pending(), "reindent raised");
        assert_eq!(value::as_str(result), Some(expected));
    };
    // CPython's own test_timeit cases.
    check("", 0, "");
    check("", 4, "");
    check("pass", 0, "pass");
    check("pass", 4, "pass");
    check("\n\n", 0, "\n\n");
    check("\n\n", 4, "\n    \n    ");
    check("print()\npass\nbreak", 0, "print()\npass\nbreak");
    check("print()\npass\nbreak", 4, "print()\n    pass\n    break");
    // A negative count behaves like `" " * -n`.
    check("a\nb", -3, "a\nb");

    // `indent` must be an integer and `src` a str.
    let result = call("reindent", &[text("a"), text("4")]);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    let result = call("reindent", &[number(1), number(0)]);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn string_statements_are_rejected() {
    exc::init();
    assert_eq!(call("timeit", &[text("pass")]), NONE);
    assert!(exc::pending());
    exc::clear();

    assert_eq!(call("Timer", &[text("pass")]), NONE);
    assert!(exc::pending());
    exc::clear();

    assert_eq!(call("timeit", &[default_stmt(), text("x = 1")]), NONE);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn negative_loop_counts_are_rejected() {
    exc::init();
    assert_eq!(
        call("timeit", &[default_stmt(), NONE, NONE, number(-1)]),
        NONE
    );
    assert!(exc::pending());
    exc::clear();
}

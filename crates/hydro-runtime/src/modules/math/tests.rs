#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn math_constants_and_functions() {
    exc::init();
    assert!((as_float(get("math", "pi")) - std::f64::consts::PI).abs() < 1e-12);
    assert_eq!(as_float(get("math", "e")), std::f64::consts::E);
    assert!(as_float(get("math", "tau")) > 6.0);
    assert!(as_float(get("math", "inf")).is_infinite());
    assert!(as_float(get("math", "nan")).is_nan());

    assert_eq!(as_float(call("math", "sqrt", &[int(9)])), 3.0);
    assert_eq!(as_float(call("math", "sqrt", &[int(16)])), 4.0);
    assert_eq!(as_float(call("math", "pow", &[int(2), int(10)])), 1024.0);
    assert!((as_float(call("math", "log", &[get("math", "e")])) - 1.0).abs() < 1e-12);
    assert_eq!(as_int(call("math", "floor", &[value::float_new(2.7)])), 2);
    assert_eq!(as_int(call("math", "ceil", &[value::float_new(2.1)])), 3);
    assert_eq!(as_int(call("math", "trunc", &[value::float_new(-2.7)])), -2);
    // Integer inputs pass through unchanged, exactly.
    assert_eq!(as_int(call("math", "floor", &[int(7)])), 7);
    assert_eq!(as_int(call("math", "ceil", &[TRUE])), 1);
    assert_eq!(as_int(call("math", "trunc", &[int(-7)])), -7);
    let huge = big("1267650600228229401496703205376");
    assert_eq!(call("math", "floor", &[huge]), huge);
    assert_eq!(call("math", "ceil", &[huge]), huge);
    assert_eq!(call("math", "trunc", &[huge]), huge);
    assert_eq!(
        as_float(call("math", "fabs", &[value::float_new(-3.5)])),
        3.5
    );
    assert_eq!(as_float(call("math", "sin", &[int(0)])), 0.0);
    assert_eq!(as_float(call("math", "cos", &[int(0)])), 1.0);
    assert_eq!(as_float(call("math", "exp", &[int(0)])), 1.0);
    // `log2` follows CPython: exact for powers of two, NaN and infinity
    // propagate, and float inputs keep full precision.
    assert_eq!(as_float(call("math", "log2", &[int(8)])), 3.0);
    assert_eq!(as_float(call("math", "log2", &[int(1)])), 0.0);
    assert_eq!(as_float(call("math", "log2", &[int(1024)])), 10.0);
    assert_eq!(
        as_float(call("math", "log2", &[value::float_new(0.5)])),
        -1.0
    );
    assert_eq!(
        as_float(call("math", "log2", &[value::float_new(10.0)])),
        10f64.log2()
    );
    assert!(as_float(call("math", "log2", &[get("math", "inf")])).is_infinite());
    assert!(as_float(call("math", "log2", &[value::float_new(f64::NAN)])).is_nan());
}

#[test]
fn math_hypot_atan2_radians_and_degrees_match_cpython() {
    exc::init();
    // `hypot` is variadic: no arguments is `0.0`, and the norm is taken
    // over every coordinate.
    assert_eq!(as_float(call("math", "hypot", &[])), 0.0);
    assert_eq!(as_float(call("math", "hypot", &[int(3), int(4)])), 5.0);
    assert_eq!(as_float(call("math", "hypot", &[int(5)])), 5.0);
    assert_eq!(
        as_float(call("math", "hypot", &[int(3), int(4), int(12)])),
        13.0
    );
    // Negative coordinates are squared, so the sign does not matter.
    assert_eq!(as_float(call("math", "hypot", &[int(-3), int(-4)])), 5.0);
    // Scaling: the norm of two `1e308`-scale values must stay finite.
    let huge = value::float_new(1e308);
    let scaled = as_float(call("math", "hypot", &[huge, huge]));
    assert!(scaled.is_finite());
    assert!((scaled / 1e308 - 2f64.sqrt()).abs() < 1e-12);
    // An infinity wins over a NaN in either order, matching C `hypot`.
    let inf = value::float_new(f64::INFINITY);
    let nan = value::float_new(f64::NAN);
    assert!(as_float(call("math", "hypot", &[inf, nan])).is_infinite());
    assert!(as_float(call("math", "hypot", &[nan, inf])).is_infinite());
    assert!(as_float(call("math", "hypot", &[nan, int(1)])).is_nan());

    // `atan2(y, x)` returns the quadrant-correct angle in radians.
    assert_eq!(as_float(call("math", "atan2", &[int(0), int(0)])), 0.0);
    assert!(
        (as_float(call("math", "atan2", &[int(1), int(1)])) - std::f64::consts::FRAC_PI_4)
            .abs()
            < 1e-12
    );
    assert!(
        (as_float(call("math", "atan2", &[int(0), int(-1)])) - std::f64::consts::PI).abs()
            < 1e-12
    );
    assert!(
        (as_float(call("math", "atan2", &[int(0), value::float_new(-0.0)]))
            - std::f64::consts::PI)
            .abs()
            < 1e-12
    );
    assert!(as_float(call("math", "atan2", &[nan, int(1)])).is_nan());

    // Angle conversion round-trips and preserves infinities/NaNs.
    assert!(
        (as_float(call("math", "radians", &[int(180)])) - std::f64::consts::PI).abs() < 1e-12
    );
    assert!((as_float(call("math", "degrees", &[get("math", "pi")])) - 180.0).abs() < 1e-12);
    assert!(as_float(call("math", "degrees", &[value::float_new(-0.0)])).is_sign_negative());
    assert!(as_float(call("math", "radians", &[inf])).is_infinite());
    assert!(as_float(call("math", "degrees", &[nan])).is_nan());
}

#[test]
fn math_hypot_atan2_radians_and_degrees_errors() {
    exc::init();
    assert_eq!(call("math", "hypot", &[string("x"), int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "radians", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "atan2", &[int(1), string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "atan2", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.atan2() takes 2 arguments (1 given)");
    exc::init();
    assert_eq!(call("math", "radians", &[int(1), int(2)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.radians() takes 1 arguments (2 given)");
    exc::init();
    assert_eq!(call("math", "degrees", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.degrees() takes 1 arguments (0 given)");
    // No math function takes keywords; the dispatcher rejects them.
    exc::init();
    assert_eq!(call_kw("math", "hypot", &[], &[("x", int(3))]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.hypot() does not accept keyword arguments");
}

#[test]
fn math_domain_and_type_errors() {
    exc::init();
    assert_eq!(call("math", "sqrt", &[int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "expected a nonnegative input, got -1.0");
    exc::init();
    assert_eq!(call("math", "log", &[int(0)]), NONE);
    assert_eq!(message(), "expected a positive input");
    exc::init();
    assert_eq!(call("math", "log2", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "expected a positive input");
    exc::init();
    assert_eq!(call("math", "log2", &[int(-8)]), NONE);
    assert_eq!(message(), "expected a positive input");
    exc::init();
    assert_eq!(call("math", "log2", &[value::float_new(-0.0)]), NONE);
    assert_eq!(message(), "expected a positive input");
    exc::init();
    assert_eq!(call("math", "log2", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "asin", &[value::float_new(2.0)]), NONE);
    assert_eq!(
        message(),
        "expected a number in range from -1 up to 1, got 2.0"
    );
    exc::init();
    assert_eq!(
        call("math", "sin", &[value::float_new(f64::INFINITY)]),
        NONE
    );
    assert_eq!(message(), "math domain error");
    exc::init();
    assert_eq!(call("math", "sqrt", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "pow", &[int(-1), value::float_new(0.5)]), NONE);
    assert_eq!(message(), "math domain error");
    exc::init();
    assert_eq!(call("math", "exp", &[value::float_new(1000.0)]), NONE);
    assert_eq!(exc::pending_tag(), crate::exc::OVERFLOW_ERROR as i64);
    assert_eq!(message(), "math range error");
}

#[test]
fn math_arity_errors() {
    exc::init();
    assert_eq!(call("math", "sqrt", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.sqrt() takes 1 arguments (0 given)");
    exc::init();
    assert_eq!(call("math", "pow", &[int(1)]), NONE);
    assert_eq!(message(), "math.pow() takes 2 arguments (1 given)");
}

#[test]
fn math_classification_predicates_report_finite_nan_and_infinity() {
    exc::init();
    let inf = get("math", "inf");
    let ninf = value::float_new(f64::NEG_INFINITY);
    let nan = get("math", "nan");
    assert_eq!(call("math", "isfinite", &[int(0)]), TRUE);
    assert_eq!(call("math", "isfinite", &[TRUE]), TRUE);
    assert_eq!(
        call("math", "isfinite", &[value::float_new(f64::MAX)]),
        TRUE
    );
    assert_eq!(call("math", "isfinite", &[inf]), FALSE);
    assert_eq!(call("math", "isfinite", &[ninf]), FALSE);
    assert_eq!(call("math", "isfinite", &[nan]), FALSE);
    // A finite `BigInt` outside the tagged range converts to a float.
    let two_100 = big("1267650600228229401496703205376");
    assert_eq!(call("math", "isfinite", &[two_100]), TRUE);

    assert_eq!(call("math", "isnan", &[nan]), TRUE);
    assert_eq!(call("math", "isnan", &[value::float_new(f64::NAN)]), TRUE);
    assert_eq!(call("math", "isnan", &[int(1)]), FALSE);
    assert_eq!(call("math", "isnan", &[inf]), FALSE);

    assert_eq!(call("math", "isinf", &[inf]), TRUE);
    assert_eq!(call("math", "isinf", &[ninf]), TRUE);
    assert_eq!(call("math", "isinf", &[nan]), FALSE);
    assert_eq!(call("math", "isinf", &[int(0)]), FALSE);
    assert_eq!(call("math", "isinf", &[value::float_new(1e308)]), FALSE);

    // `isinf` takes exactly one positional-only argument like CPython, so
    // a second positional argument is a TypeError.
    exc::init();
    assert_eq!(call("math", "isinf", &[inf, int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.isinf() takes 1 arguments (2 given)");
    // Passing `x` by name is rejected: the parameter is positional-only.
    exc::init();
    assert_eq!(call_kw("math", "isinf", &[], &[("x", inf)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
}

#[test]
fn math_classification_type_and_range_errors_match_cpython() {
    exc::init();
    assert_eq!(call("math", "isfinite", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "isnan", &[string("x")]), NONE);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(call("math", "isinf", &[string("x")]), NONE);
    assert_eq!(message(), "must be real number, not str");
    // A `BigInt` beyond the `float` range raises instead of becoming inf.
    exc::init();
    let enormous = big(&"1".repeat(400));
    assert_eq!(call("math", "isfinite", &[enormous]), NONE);
    assert_eq!(exc::pending_tag(), crate::exc::OVERFLOW_ERROR as i64);
    assert_eq!(message(), "int too large to convert to float");
}

#[test]
fn math_isclose_follows_the_cpython_tolerances() {
    exc::init();
    assert_eq!(call("math", "isclose", &[int(1), int(1)]), TRUE);
    assert_eq!(
        call(
            "math",
            "isclose",
            &[value::float_new(0.0), value::float_new(-0.0)]
        ),
        TRUE
    );
    // Within the default 1e-9 relative tolerance, but not beyond it.
    assert_eq!(
        call(
            "math",
            "isclose",
            &[value::float_new(1.0), value::float_new(1.0000000005)]
        ),
        TRUE
    );
    assert_eq!(
        call(
            "math",
            "isclose",
            &[value::float_new(1.0), value::float_new(1.00000001)]
        ),
        FALSE
    );
    let eight_digits = [value::float_new(1e8), value::float_new(1e8 + 1.0)];
    assert_eq!(call("math", "isclose", &eight_digits), FALSE);
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &eight_digits,
            &[("rel_tol", value::float_new(1e-8))]
        ),
        TRUE
    );
    let near_zero = [value::float_new(1e-9), value::float_new(0.0)];
    assert_eq!(call("math", "isclose", &near_zero), FALSE);
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &near_zero,
            &[("abs_tol", value::float_new(1e-8))]
        ),
        TRUE
    );
    // PEP 485's asymmetry example holds in both argument orders.
    let tenth = value::float_new(0.1);
    assert_eq!(
        call_kw("math", "isclose", &[int(9), int(10)], &[("rel_tol", tenth)]),
        TRUE
    );
    assert_eq!(
        call_kw("math", "isclose", &[int(10), int(9)], &[("rel_tol", tenth)]),
        TRUE
    );
    // Zero tolerance admits only exact equality.
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &[value::float_new(1.0), value::float_new(1.000000000000001)],
            &[("rel_tol", value::float_new(0.0))]
        ),
        FALSE
    );
    // Infinities are close only to themselves; NaN is close to nothing.
    let inf = get("math", "inf");
    let ninf = value::float_new(f64::NEG_INFINITY);
    let nan = get("math", "nan");
    assert_eq!(call("math", "isclose", &[inf, inf]), TRUE);
    assert_eq!(call("math", "isclose", &[ninf, ninf]), TRUE);
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &[inf, inf],
            &[("abs_tol", value::float_new(0.0))]
        ),
        TRUE
    );
    assert_eq!(call("math", "isclose", &[inf, ninf]), FALSE);
    assert_eq!(call("math", "isclose", &[inf, int(1)]), FALSE);
    assert_eq!(call("math", "isclose", &[nan, nan]), FALSE);
    assert_eq!(call("math", "isclose", &[nan, int(1)]), FALSE);
}

#[test]
fn math_isclose_rejects_negative_tolerances_and_bad_keywords() {
    exc::init();
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &[int(1), int(1)],
            &[("rel_tol", value::float_new(-1e-100))]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "tolerances must be non-negative");
    exc::init();
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &[int(1), int(1)],
            &[("abs_tol", value::float_new(-1e10))]
        ),
        NONE
    );
    assert_eq!(message(), "tolerances must be non-negative");
    // A negative tolerance is only inspected after the conversions.
    exc::init();
    assert_eq!(
        call_kw(
            "math",
            "isclose",
            &[string("x"), int(1)],
            &[("rel_tol", value::float_new(-1.0))]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
    assert_eq!(
        call_kw("math", "isclose", &[int(1), int(2)], &[("foo", int(1))]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "isclose() got an unexpected keyword argument 'foo'"
    );
    exc::init();
    let enormous = big(&"1".repeat(400));
    assert_eq!(call("math", "isclose", &[enormous, int(1)]), NONE);
    assert_eq!(exc::pending_tag(), crate::exc::OVERFLOW_ERROR as i64);
    assert_eq!(message(), "int too large to convert to float");
}

/// The codegen fast path handles non-negative tagged ints inline and
/// delegates every other value to `hydro_math_floor_sqrt_int`; both must
/// match the generic `math.floor(math.sqrt(x))` composition exactly.
#[test]
fn math_floor_sqrt_fast_path_matches_the_generic_composition() {
    exc::init();
    let fast = crate::abi::hydro_math_floor_sqrt_int;
    let generic = |argument: i64| {
        let root = call("math", "sqrt", &[argument]);
        if exc::pending() {
            return root;
        }
        call("math", "floor", &[root])
    };
    // Positive tagged ints, including the largest tagged payload.
    for value in [0, 1, 2, 81, 1 << 40, (1i64 << 60) - 1] {
        assert_eq!(
            fast(int(value)),
            generic(int(value)),
            "floor(sqrt({value}))"
        );
        assert!(!exc::pending());
    }
    assert_eq!(as_int(fast(int(81))), 9);
    // `sqrt(2^60)` is exactly `2^30`; the tagged result stays exact.
    assert_eq!(as_int(fast(int((1i64 << 60) - 1))), 1 << 30);

    // Bools and small `BigInt`s keep their numeric conversion.
    assert_eq!(as_int(fast(TRUE)), 1);
    assert_eq!(as_int(fast(big("81"))), 9);

    // Negative inputs raise the `math.sqrt` domain error.
    assert_eq!(fast(int(-1)), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "math domain error");
    exc::init();
    assert_eq!(fast(value::bigint_new(BigInt::from(-4))), NONE);
    assert_eq!(message(), "math domain error");
    exc::init();

    // Floats and non-numeric values fall back to the generic path.
    assert_eq!(as_int(fast(value::float_new(2.7))), 1);
    assert!(!exc::pending());
    assert_eq!(fast(string("x")), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "must be real number, not str");
    exc::init();
}

#[test]
fn math_gcd_accepts_variadic_integers() {
    exc::init();
    assert_eq!(as_int(call("math", "gcd", &[])), 0);
    assert_eq!(as_int(call("math", "gcd", &[int(12)])), 12);
    assert_eq!(as_int(call("math", "gcd", &[int(12), int(8)])), 4);
    assert_eq!(as_int(call("math", "gcd", &[int(12), int(8), int(6)])), 2);
    assert_eq!(as_int(call("math", "gcd", &[int(-12), int(8)])), 4);
    assert_eq!(as_int(call("math", "gcd", &[TRUE, int(4)])), 1);
    assert!(!exc::pending());

    // Exact gcd over BigInt operands (2^100 and 3 * 2^50 => 2^50).
    let pow100 = big("1267650600228229401496703205376");
    let three_pow50 = big("3377699720527872");
    let pow50 = big("1125899906842624");
    let result = call("math", "gcd", &[pow100, three_pow50]);
    assert_eq!(result, pow50);
    assert_eq!(as_int(result), 1 << 50);
    let negative_pow100 = value::bigint_new(-as_big(pow100));
    assert_eq!(call("math", "gcd", &[negative_pow100, three_pow50]), pow50);
    assert_eq!(call("math", "gcd", &[pow100, int(3)]), int(1));
    assert!(!exc::pending());

    // A function value resolved from the module (`from math import gcd`)
    // dispatches through the same implementation.
    let gcd = get("math", "gcd");
    assert_eq!(as_int(call_value(gcd, &[int(30), int(18)])), 6);
    assert!(!exc::pending());

    // Floats are rejected like CPython's integer-argument conversion.
    assert_eq!(call("math", "gcd", &[value::float_new(1.5), int(2)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "'float' object cannot be interpreted as an integer"
    );
}

#[test]
fn math_prod_multiplies_numeric_iterables() {
    exc::init();
    // Empty input keeps the start value, which defaults to the exact int 1.
    assert_eq!(as_int(call("math", "prod", &[value::list_new(vec![])])), 1);
    assert_eq!(
        as_int(call_kw(
            "math",
            "prod",
            &[value::list_new(vec![])],
            &[("start", int(5))]
        )),
        5
    );

    // Lists, tuples and an already-created iterator all work.
    let range: Vec<i64> = (2..8).map(int).collect();
    assert_eq!(
        as_int(call("math", "prod", &[value::list_new(range.clone())])),
        5040
    );
    assert_eq!(
        as_int(call("math", "prod", &[value::tuple_new(range.clone())])),
        5040
    );
    assert_eq!(
        as_int(call(
            "math",
            "prod",
            &[value::iter_new(value::list_new(range))]
        )),
        5040
    );

    // `start` multiplies too: 10 * 1 * ... * 9 = 3628800.
    let one_to_nine: Vec<i64> = (1..10).map(int).collect();
    assert_eq!(
        as_int(call_kw(
            "math",
            "prod",
            &[value::list_new(one_to_nine)],
            &[("start", int(10))]
        )),
        3628800
    );
    // `iterable` may be passed by name as well.
    assert_eq!(
        as_int(call_kw(
            "math",
            "prod",
            &[],
            &[
                ("iterable", value::list_new(vec![int(2), int(3)])),
                ("start", int(4))
            ]
        )),
        24
    );

    // A float operand promotes the running product, exactly like `*`.
    let floats = value::list_new(vec![
        value::float_new(1.0),
        value::float_new(2.0),
        value::float_new(3.0),
    ]);
    assert_eq!(as_float(call("math", "prod", &[floats])), 6.0);
    let mixed = value::list_new(vec![
        int(1),
        int(2),
        int(3),
        value::float_new(4.0),
        value::float_new(5.0),
    ]);
    assert_eq!(as_float(call("math", "prod", &[mixed])), 120.0);

    // Tagged ints overflow into exact BigInts instead of wrapping.
    let squared = call(
        "math",
        "prod",
        &[value::list_new(vec![int(1 << 40), int(1 << 40)])],
    );
    assert_eq!(as_big(squared), BigInt::from(1u64) << 80);
    let pow100 = big("1267650600228229401496703205376");
    let square = call("math", "prod", &[value::list_new(vec![pow100, pow100])]);
    assert_eq!(as_big(square), BigInt::from(1u64) << 200);

    // Bools are integers, and a zero factor short-circuits to 0.
    assert_eq!(
        as_int(call("math", "prod", &[value::list_new(vec![TRUE, int(2)])])),
        2
    );
    assert_eq!(
        as_int(call(
            "math",
            "prod",
            &[value::list_new(vec![int(0), int(2), int(3)])]
        )),
        0
    );

    // NaN and infinity follow float multiplication rules.
    let nan = f64::NAN;
    let nan_product = call(
        "math",
        "prod",
        &[value::list_new(vec![int(1), value::float_new(nan), int(2)])],
    );
    assert!(as_float(nan_product).is_nan());
    let infinite = call(
        "math",
        "prod",
        &[value::list_new(vec![
            int(2),
            value::float_new(f64::INFINITY),
            int(-3),
        ])],
    );
    assert_eq!(as_float(infinite), f64::NEG_INFINITY);
    let zero_times_infinity = call(
        "math",
        "prod",
        &[value::list_new(vec![
            value::float_new(0.0),
            value::float_new(f64::INFINITY),
        ])],
    );
    assert!(as_float(zero_times_infinity).is_nan());
    assert!(!exc::pending());

    // A function value resolved from the module dispatches identically.
    let prod = get("math", "prod");
    assert_eq!(
        as_int(call_value(prod, &[value::list_new(vec![int(2), int(3)])])),
        6
    );
    assert!(!exc::pending());
}

#[test]
fn math_prod_follows_the_number_protocol_for_starts_and_sequences() {
    exc::init();
    // Odd but valid cases from CPython's own `test_prod`.
    let start = string("ab");
    assert_eq!(
        call("math", "prod", &[value::list_new(vec![int(2), int(3)])]),
        int(6)
    );
    let repeated = call_kw(
        "math",
        "prod",
        &[value::list_new(vec![int(2), int(3)])],
        &[("start", start)],
    );
    assert_eq!(value::to_string(repeated), "abababababab");
    let list_start = value::list_new(vec![int(1), int(2)]);
    let repeated_list = call_kw(
        "math",
        "prod",
        &[value::list_new(vec![int(3)])],
        &[("start", list_start)],
    );
    let repeated_values = value::as_list(repeated_list).expect("list result");
    assert_eq!(repeated_values.len(), 6);
    // An empty iterable returns the start object itself.
    let identity_start = value::list_new(vec![int(7)]);
    assert_eq!(
        call_kw(
            "math",
            "prod",
            &[value::list_new(vec![])],
            &[("start", identity_start)]
        ),
        identity_start
    );
    assert!(!exc::pending());
}

#[test]
fn math_prod_type_errors_match_cpython() {
    exc::init();
    // Non-iterable input.
    assert_eq!(call("math", "prod", &[int(42)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "'int' object is not iterable");
    exc::init();

    // Two sequences cannot be multiplied together.
    assert_eq!(
        call(
            "math",
            "prod",
            &[value::list_new(vec![string("a"), string("b")])]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "unsupported operand type(s) for *: 'str' and 'str'"
    );
    exc::init();
    assert_eq!(
        call(
            "math",
            "prod",
            &[value::list_new(vec![
                value::list_new(vec![int(1)]),
                value::list_new(vec![int(2)]),
            ])]
        ),
        NONE
    );
    assert_eq!(
        message(),
        "unsupported operand type(s) for *: 'list' and 'list'"
    );
    exc::init();

    // Unknown keyword names are rejected, mirroring CPython.
    assert_eq!(
        call_kw(
            "math",
            "prod",
            &[value::list_new(vec![int(1)])],
            &[("foo", int(1))]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "prod() got an unexpected keyword argument 'foo'");
    exc::init();

    // A second positional argument is rejected: `start` is keyword-only.
    assert_eq!(
        call("math", "prod", &[value::list_new(vec![int(1)]), int(2)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "math.prod() takes 1 arguments (2 given)");
    exc::init();
    assert_eq!(call("math", "prod", &[]), NONE);
    assert_eq!(message(), "math.prod() takes 1 arguments (0 given)");
}
#[test]
fn math_modf_splits_finite_infinite_and_nan_operands() {
    exc::init();
    let pair = call("math", "modf", &[value::float_new(3.5)]);
    let items = value::as_tuple(pair).expect("modf tuple");
    assert_eq!(as_float(items[0]), 0.5);
    assert_eq!(as_float(items[1]), 3.0);

    let pair = call("math", "modf", &[value::float_new(-1.25)]);
    let items = value::as_tuple(pair).expect("modf tuple");
    assert_eq!(as_float(items[0]), -0.25);
    assert_eq!(as_float(items[1]), -1.0);

    let pair = call("math", "modf", &[value::float_new(f64::INFINITY)]);
    let items = value::as_tuple(pair).expect("modf tuple");
    assert_eq!(as_float(items[0]), 0.0);
    assert!(as_float(items[1]).is_infinite());

    let pair = call("math", "modf", &[value::float_new(f64::NAN)]);
    let items = value::as_tuple(pair).expect("modf tuple");
    assert!(as_float(items[0]).is_nan());
    assert!(as_float(items[1]).is_nan());
}
#[test]
fn math_ldexp_scales_by_powers_of_two() {
    let ldexp =
        |x: f64, exponent: i64| call("math", "ldexp", &[value::float_new(x), int(exponent)]);
    assert_eq!(as_float(ldexp(1.0, 3)), 8.0);
    assert_eq!(as_float(ldexp(-1.0, 1)), -2.0);
    assert_eq!(as_float(ldexp(1.0, -1000000)), 0.0);
    assert!(as_float(ldexp(-1.0, -1000000)).is_sign_negative());
    assert!(as_float(ldexp(f64::INFINITY, 30)).is_infinite());
    assert!(as_float(ldexp(f64::NAN, 0)).is_nan());

    assert_eq!(ldexp(1.0, 1000000), NONE);
    assert_eq!(exc::pending_tag(), exc::OVERFLOW_ERROR as i64);
    exc::clear();
    assert_eq!(
        call(
            "math",
            "ldexp",
            &[value::float_new(2.0), value::float_new(1.1)]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn math_comb_uses_symmetry_for_large_n() {
    exc::init();
    // `comb(n, n)` and `comb(n, n-k)` must use `comb(n, k) == comb(n, n-k)`
    // instead of iterating `n` times; `2**1000` would never finish otherwise.
    let n = big("10715086071862673209484250490600018105614048117055336074437503883703510511249361224931983788156958581275946729175531468251871452856923140435984577574698574803934567774824230985421074605062371141877954182153046474983581941267398767559165543946077062914571196477686542167660429831652624386837205668069376");
    assert_eq!(as_int(call("math", "comb", &[n, n])), 1);
    assert_eq!(as_int(call("math", "comb", &[int(5), int(2)])), 10);
    assert_eq!(as_int(call("math", "comb", &[int(10), int(0)])), 1);
    assert_eq!(as_int(call("math", "comb", &[int(10), int(10)])), 1);
    assert_eq!(as_int(call("math", "comb", &[int(1), int(2)])), 0);
    assert_eq!(as_int(call("math", "comb", &[int(6), int(4)])), 15);
}

fn big(text: &str) -> i64 {
    value::bigint_new(text.parse::<num_bigint::BigInt>().expect("big literal"))
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn comp(re: f64, im: f64) -> i64 {
    builtins::build_complex(re, im)
}

fn parts(v: i64) -> (f64, f64) {
    builtins::complex_components(v).expect("complex result")
}

fn real(v: i64) -> f64 {
    value::as_float(v).expect("float result")
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

fn call_complex(name: &str, re: f64, im: f64) -> (f64, f64) {
    parts(call(name, &[comp(re, im)]))
}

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
fn known_values() {
    exc::init();
    let (re, im) = call_complex("sqrt", -1.0, 0.0);
    assert!(close(re, 0.0) && close(im, 1.0));
    let (re, im) = call_complex("exp", 0.0, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("log", E, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("log10", 100.0, 0.0);
    assert!(close(re, 2.0) && close(im, 0.0));
    let (re, im) = call_complex("sin", PI / 2.0, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("cos", 0.0, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("tan", PI / 4.0, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("asin", 1.0, 0.0);
    assert!(close(re, PI / 2.0) && close(im, 0.0));
    let (re, im) = call_complex("acos", 0.0, 0.0);
    assert!(close(re, PI / 2.0) && close(im, 0.0));
    let (re, im) = call_complex("atan", 1.0, 0.0);
    assert!(close(re, PI / 4.0) && close(im, 0.0));
    let (re, im) = call_complex("sinh", 0.0, 0.0);
    assert!(close(re, 0.0) && close(im, 0.0));
    let (re, im) = call_complex("cosh", 0.0, 0.0);
    assert!(close(re, 1.0) && close(im, 0.0));
    let (re, im) = call_complex("tanh", 0.0, 0.0);
    assert!(close(re, 0.0) && close(im, 0.0));
    let (re, im) = call_complex("asinh", 0.0, 0.0);
    assert!(close(re, 0.0) && close(im, 0.0));
    let (re, im) = call_complex("acosh", 1.0, 0.0);
    assert!(close(re, 0.0) && close(im, 0.0));
    let (re, im) = call_complex("atanh", 0.0, 0.0);
    assert!(close(re, 0.0) && close(im, 0.0));
}

#[test]
fn branch_cuts() {
    exc::init();
    // log(-1) = i*pi.
    let (re, im) = call_complex("log", -1.0, 0.0);
    assert!(close(re, 0.0) && close(im, PI));
    // sqrt(-4) = 2i.
    let (re, im) = call_complex("sqrt", -4.0, 0.0);
    assert!(close(re, 0.0) && close(im, 2.0));
    // acos(2) = -i*acosh(2).
    let (re, im) = call_complex("acos", 2.0, 0.0);
    assert!(close(re, 0.0) && close(im, -(2.0f64 + 3.0f64.sqrt()).ln()));
    // asin(2) = pi/2 + i*ln(2+sqrt(3)).
    let (re, im) = call_complex("asin", 2.0, 0.0);
    assert!(close(re, PI / 2.0) && close(im, (2.0f64 + 3.0f64.sqrt()).ln()));
    // atanh(2) = 0.5*ln(3) + i*pi/2.
    let (re, im) = call_complex("atanh", 2.0, 0.0);
    assert!(close(re, 3.0f64.ln() / 2.0) && close(im, PI / 2.0));
    // atan(1j) is a domain error, like CPython.
    call("atan", &[comp(0.0, 1.0)]);
    assert_eq!(take_error(VALUE_ERROR), "math domain error");
}

#[test]
fn special_values() {
    exc::init();
    assert_eq!(call("isfinite", &[comp(INF, 0.0)]), value::FALSE);
    assert_eq!(call("isinf", &[comp(INF, 0.0)]), value::TRUE);
    assert_eq!(call("isnan", &[comp(NAN, 0.0)]), value::TRUE);
    assert_eq!(call("isfinite", &[comp(1.0, 2.0)]), value::TRUE);
    // sqrt(inf+infj) = inf+infj.
    let (re, im) = call_complex("sqrt", INF, INF);
    assert!(re.is_infinite() && im.is_infinite());
    // acos(inf+1j) = -infj.
    let (re, im) = call_complex("acos", INF, 1.0);
    assert!(re == 0.0 && im.is_infinite() && im < 0.0);
    // cos(inf+1j) is a domain error.
    call("cos", &[comp(INF, 1.0)]);
    assert_eq!(take_error(VALUE_ERROR), "math domain error");
    // polar(0) = (0, 0) and rect(0, inf) = 0.
    let polar = call("polar", &[comp(0.0, 0.0)]);
    let items = value::as_tuple(polar).expect("tuple");
    assert_eq!(real(items[0]), 0.0);
    assert_eq!(real(items[1]), 0.0);
    let (re, im) = parts(call(
        "rect",
        &[value::float_new(0.0), value::float_new(INF)],
    ));
    assert!(re == 0.0 && im == 0.0);
}

#[test]
fn errors() {
    exc::init();
    call("log", &[comp(0.0, 0.0)]);
    assert_eq!(take_error(VALUE_ERROR), "math domain error");
    call("atanh", &[comp(1.0, 0.0)]);
    assert_eq!(take_error(VALUE_ERROR), "math domain error");
    call("exp", &[comp(1000.0, 0.0)]);
    assert_eq!(take_error(OVERFLOW_ERROR), "math range error");
    call("rect", &[value::float_new(1.0), value::float_new(INF)]);
    assert_eq!(take_error(VALUE_ERROR), "math domain error");
    call("sqrt", &[value::str_alloc("x".to_string())]);
    assert_eq!(take_error(TYPE_ERROR), "must be real number, not str");
    let huge = value::bigint_new(num_bigint::BigInt::from(10).pow(400));
    call("sqrt", &[huge]);
    assert_eq!(
        take_error(OVERFLOW_ERROR),
        "int too large to convert to float"
    );
    call(
        "isclose",
        &[
            value::float_new(1.0),
            value::float_new(1.0),
            value::float_new(-1.0),
        ],
    );
    assert_eq!(take_error(VALUE_ERROR), "tolerances must be non-negative");
}

#[test]
fn log_with_base_and_isclose() {
    exc::init();
    let (re, im) = parts(call(
        "log",
        &[
            value::encode_int(8).expect("int"),
            value::encode_int(2).expect("int"),
        ],
    ));
    assert!(close(re, 3.0) && close(im, 0.0));
    // log(0, 2) is (-inf + nanj), not an error.
    let (re, im) = parts(call(
        "log",
        &[
            value::encode_int(0).expect("int"),
            value::encode_int(2).expect("int"),
        ],
    ));
    assert!(re.is_infinite() && re < 0.0 && im.is_nan());
    assert_eq!(
        call("isclose", &[comp(1.0, 1.0), comp(1.0, 1.0)]),
        value::TRUE
    );
    assert_eq!(
        call("isclose", &[comp(NAN, 0.0), comp(NAN, 0.0)]),
        value::FALSE
    );
    assert_eq!(
        call(
            "isclose",
            &[
                comp(1.0, 0.0),
                comp(1.0, 1e-10),
                value::float_new(0.0),
                value::float_new(1e-9)
            ]
        ),
        value::TRUE
    );
    let keywords = [("abs_tol".to_string(), value::float_new(1e-9))];
    assert_eq!(
        call_kw("isclose", &[comp(1.0, 0.0), comp(1.0, 1e-10)], &keywords),
        value::TRUE
    );
}

#[test]
fn constants() {
    exc::init();
    assert!(close(real(constant("pi").expect("pi")), PI));
    assert!(close(real(constant("e").expect("e")), E));
    assert!(close(real(constant("tau").expect("tau")), TAU));
    assert!(real(constant("inf").expect("inf")).is_infinite());
    assert!(real(constant("nan").expect("nan")).is_nan());
    let (re, im) = parts(constant("infj").expect("infj"));
    assert_eq!(re, 0.0);
    assert!(im.is_infinite());
    let (re, im) = parts(constant("nanj").expect("nanj"));
    assert_eq!(re, 0.0);
    assert!(im.is_nan());
    assert_eq!(constant("nope"), None);
}

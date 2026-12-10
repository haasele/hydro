use super::*;
use crate::value::{encode_int, float_new, str_alloc};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn text(s: &str) -> i64 {
    str_alloc(s.to_string())
}

#[test]
fn fractions_evaluate_to_quotients() {
    exc::init();
    assert_eq!(
        value::as_float(call("Fraction", &[int(1), int(2)])),
        Some(0.5)
    );
    assert_eq!(value::as_float(call("Fraction", &[int(3)])), Some(3.0));
    assert_eq!(
        value::as_float(call("Fraction", &[float_new(0.25)])),
        Some(0.25)
    );
    assert_eq!(
        value::as_float(call("Fraction", &[text("1/4")])),
        Some(0.25)
    );
    assert!(!exc::pending());
}

#[test]
fn zero_denominator_is_a_zero_division_error() {
    exc::init();
    assert_eq!(call("Fraction", &[int(1), int(0)]), NONE);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn invalid_values_are_rejected() {
    exc::init();
    call("Fraction", &[text("not a number")]);
    assert!(exc::pending());
    exc::clear();
    call("Fraction", &[value::list_new(Vec::new())]);
    assert!(exc::pending());
    exc::clear();
}

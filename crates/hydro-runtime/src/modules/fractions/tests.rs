#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{encode_int, float_new, str_alloc};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn text(s: &str) -> i64 {
    str_alloc(s.to_string())
}

/// `float(fraction)` as Python spells it: dispatch `__float__` on the exact
/// instance; `value::as_float` itself only unwraps native float objects.
fn quotient(fraction: i64) -> Option<f64> {
    value::as_float(call(FLOAT, &[fraction]))
}

#[test]
fn fractions_evaluate_to_quotients() {
    exc::init();
    assert_eq!(quotient(call("Fraction", &[int(1), int(2)])), Some(0.5));
    assert_eq!(quotient(call("Fraction", &[int(3)])), Some(3.0));
    assert_eq!(
        quotient(call("Fraction", &[float_new(0.25)])),
        Some(0.25)
    );
    assert_eq!(quotient(call("Fraction", &[text("1/4")])), Some(0.25));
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

fn ratio_of(value: i64) -> Ratio {
    read_ratio(value).expect("Fraction instance")
}

#[test]
fn round_and_divmod_follow_cpython() {
    exc::init();
    let fraction = |n: i64, d: i64| call("Fraction", &[int(n), int(d)]);

    // `round(f)` returns an int, half-to-even.
    assert_eq!(value::as_integer(call(ROUND, &[fraction(-1, 10)])), Some(0));
    assert_eq!(value::as_integer(call(ROUND, &[fraction(-5, 10)])), Some(0));
    assert_eq!(value::as_integer(call(ROUND, &[fraction(-15, 10)])), Some(-2));
    assert_eq!(value::as_integer(call(ROUND, &[fraction(-7, 10)])), Some(-1));

    // With ndigits the result is a Fraction rounded half-to-even.
    let rounded = ratio_of(call(ROUND, &[fraction(-150, 1), int(-2)]));
    assert_eq!(rounded.num, BigInt::from(-200));
    assert_eq!(rounded.den, BigInt::from(1));
    let rounded = ratio_of(call(ROUND, &[fraction(-25, 100), int(1)]));
    assert_eq!(rounded.num, BigInt::from(-1));
    assert_eq!(rounded.den, BigInt::from(5));

    // `divmod(a, b)` is `(a // b, a % b)`.
    let pair = call(DIVMOD, &[fraction(7, 3), fraction(3, 2)]);
    let items = value::as_tuple(pair).expect("divmod tuple");
    assert_eq!(value::as_integer(items[0]), Some(1));
    let remainder = ratio_of(items[1]);
    assert_eq!(remainder.num, BigInt::from(5));
    assert_eq!(remainder.den, BigInt::from(6));
    assert!(!exc::pending());
}

#[test]
fn constructors_are_reachable_classmethods() {
    exc::init();
    let class = fraction_class();
    for name in ["from_float", "_from_coprime_ints"] {
        match value::class_lookup(class, name) {
            Some(value::ClassEntry::Method(hydro_ir::MethodKind::Classmethod, _)) => {}
            _ => panic!("{name} must be a classmethod attribute of Fraction"),
        }
    }
    // The fully-qualified dispatch ids are not attribute names.
    assert!(value::class_lookup(class, "Fraction.from_float").is_none());
}

#[test]
fn from_float_is_exact_and_accepts_integrals() {
    exc::init();
    let class = fraction_class();
    let tenth = call(FROM_FLOAT, &[class, float_new(0.1)]);
    assert!(!exc::pending());
    let ratio = ratio_of(tenth);
    assert_eq!(
        ratio.num,
        BigInt::parse_bytes(b"3602879701896397", 10).unwrap()
    );
    assert_eq!(
        ratio.den,
        BigInt::parse_bytes(b"36028797018963968", 10).unwrap()
    );
    assert_eq!(value::as_float(call(FLOAT, &[tenth])), Some(0.1));

    // CPython's `from_float` normalizes any Integral through `cls(f)`.
    let integral = ratio_of(call(FROM_FLOAT, &[class, int(7)]));
    assert_eq!(integral.num, BigInt::from(7));
    assert_eq!(integral.den, BigInt::from(1));
    let big: BigInt = BigInt::from(1) << 80;
    let from_big = ratio_of(call(FROM_FLOAT, &[class, value::bigint_new(big.clone())]));
    assert_eq!(from_big.num, big);
    assert_eq!(from_big.den, BigInt::from(1));

    call(FROM_FLOAT, &[class, float_new(f64::INFINITY)]);
    assert_eq!(exc::pending_tag(), i64::from(exc::OVERFLOW_ERROR));
    exc::clear();
    call(FROM_FLOAT, &[class, float_new(f64::NAN)]);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    exc::clear();
}

#[test]
fn from_coprime_ints_keeps_terms_unnormalized() {
    exc::init();
    let class = fraction_class();
    let unnormalized = call(FROM_COPRIME, &[class, int(2), int(4)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(call(NUMERATOR, &[unnormalized])),
        Some(2)
    );
    assert_eq!(
        value::as_integer(call(DENOMINATOR, &[unnormalized])),
        Some(4)
    );
    assert_eq!(value::as_float(call(FLOAT, &[unnormalized])), Some(0.5));
    assert_eq!(
        value::as_integer(call(HASH, &[unnormalized])),
        Some(container::py_hash_f64(0.5, 0))
    );
}

#[test]
fn hash_matches_equal_integers_floats_and_modulus_cases() {
    exc::init();
    for n in [-7i64, -1, 0, 1, 2, 314159] {
        let fraction = call("Fraction", &[int(n)]);
        assert_eq!(
            value::as_integer(call(HASH, &[fraction])),
            Some(container::py_hash_int(n)),
            "hash of Fraction({n})"
        );
    }
    assert_eq!(
        value::as_integer(call(HASH, &[call("Fraction", &[int(1), int(2)])])),
        Some(container::py_hash_f64(0.5, 0))
    );
    // Arbitrary-precision integer values reduce modulo the hash modulus.
    let big: BigInt = BigInt::from(1) << 100;
    let fraction = call("Fraction", &[value::bigint_new(big.clone())]);
    assert_eq!(
        value::as_integer(call(HASH, &[fraction])),
        Some(container::py_hash_bigint(&big))
    );
    let negative = -big;
    let fraction = call("Fraction", &[value::bigint_new(negative.clone())]);
    assert_eq!(
        value::as_integer(call(HASH, &[fraction])),
        Some(container::py_hash_bigint(&negative))
    );

    let modulus = BigInt::from(container::PYHASH_MODULUS);
    let cases = [
        (int(1), encode(modulus.clone()), container::PYHASH_INF),
        (int(-1), encode(BigInt::from(3) * &modulus), -container::PYHASH_INF),
        (encode(BigInt::from(7) * &modulus), int(1), 0),
        (encode(-modulus), int(1), 0),
    ];
    for (numerator, denominator, expected) in cases {
        let fraction = call("Fraction", &[numerator, denominator]);
        assert_eq!(
            value::as_integer(call(HASH, &[fraction])),
            Some(expected)
        );
    }
}

#[test]
fn from_float_hashes_like_the_source_float() {
    exc::init();
    let class = fraction_class();
    for f in [0.1, 0.5, -2.25, 1e300, f64::MIN_POSITIVE, 5e-324, -0.0] {
        let fraction = call(FROM_FLOAT, &[class, float_new(f)]);
        assert_eq!(
            value::as_integer(call(HASH, &[fraction])),
            Some(container::py_hash_f64(f, 0)),
            "hash of Fraction.from_float({f:?})"
        );
    }
}

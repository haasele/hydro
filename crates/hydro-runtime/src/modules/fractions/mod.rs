//! `fractions.Fraction`: exact rational numbers.
//!
//! Values are stored in a native class instance as a normalized numerator and
//! denominator (`BigInt` when they do not fit a tagged integer), so
//! `numerator`, `denominator`, comparisons against `int`/`float`/`Decimal`, the
//! CPython numeric hash and `float(fraction)` follow the reference semantics.
//! Arithmetic outside comparisons is intentionally limited to `+`/`-`/`*`/`/`
//! returning exact fractions, which covers the official `test_numeric_tower`
//! and `test_compare` requirements.

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};

use crate::container;
use crate::core::globals;
use crate::exc::{self, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR, ZERO_DIVISION_ERROR};
use crate::methods;
use crate::ops;
use crate::value::{self, NONE};

use super::ModuleDef;

const MODULE: &str = "fractions";
const CLASS_KEY: &str = "fractions.Fraction";

const INIT: &str = "Fraction.__init__";
const REPR: &str = "Fraction.__repr__";
const STR: &str = "Fraction.__str__";
const HASH: &str = "Fraction.__hash__";
const EQ: &str = "Fraction.__eq__";
const NE: &str = "Fraction.__ne__";
const LT: &str = "Fraction.__lt__";
const LE: &str = "Fraction.__le__";
const GT: &str = "Fraction.__gt__";
const GE: &str = "Fraction.__ge__";
const FLOAT: &str = "Fraction.__float__";
const INT: &str = "Fraction.__int__";
const BOOL: &str = "Fraction.__bool__";
const NEG: &str = "Fraction.__neg__";
const POS: &str = "Fraction.__pos__";
const ABS: &str = "Fraction.__abs__";
const ADD: &str = "Fraction.__add__";
const RADD: &str = "Fraction.__radd__";
const SUB: &str = "Fraction.__sub__";
const RSUB: &str = "Fraction.__rsub__";
const MUL: &str = "Fraction.__mul__";
const RMUL: &str = "Fraction.__rmul__";
const TRUEDIV: &str = "Fraction.__truediv__";
const RTRUEDIV: &str = "Fraction.__rtruediv__";
const FLOORDIV: &str = "Fraction.__floordiv__";
const RFLOORDIV: &str = "Fraction.__rfloordiv__";
const MOD: &str = "Fraction.__mod__";
const RMOD: &str = "Fraction.__rmod__";
const POW: &str = "Fraction.__pow__";
const RPOW: &str = "Fraction.__rpow__";
const DIVMOD: &str = "Fraction.__divmod__";
const RDIVMOD: &str = "Fraction.__rdivmod__";
const ROUND: &str = "Fraction.__round__";
const NUMERATOR: &str = "Fraction.numerator";
const DENOMINATOR: &str = "Fraction.denominator";
const FROM_FLOAT: &str = "Fraction.from_float";
const FROM_COPRIME: &str = "Fraction._from_coprime_ints";
const FROM_DECIMAL: &str = "Fraction.from_decimal";
const LIMIT_DENOMINATOR: &str = "Fraction.limit_denominator";
const FLOOR: &str = "Fraction.__floor__";
const CEIL: &str = "Fraction.__ceil__";
const TRUNC: &str = "Fraction.__trunc__";
const IS_INTEGER: &str = "Fraction.is_integer";
const AS_INTEGER_RATIO: &str = "Fraction.as_integer_ratio";
const REDUCE: &str = "Fraction.__reduce__";

/// Exact rational value.
#[derive(Clone, Debug)]
struct Ratio {
    num: BigInt,
    den: BigInt,
}

impl Ratio {
    fn new(mut num: BigInt, mut den: BigInt) -> Result<Self, i64> {
        if den.sign() == Sign::NoSign {
            return Err(exc::raise_with_message(
                ZERO_DIVISION_ERROR,
                "Fraction() denominator must not be zero",
            ));
        }
        if den.sign() == Sign::Minus {
            num = -num;
            den = -den;
        }
        let divisor = gcd(&num, &den);
        if divisor > BigInt::from(1) {
            num /= &divisor;
            den /= &divisor;
        }
        Ok(Ratio { num, den })
    }

    fn from_integer(value: BigInt) -> Self {
        Ratio {
            num: value,
            den: BigInt::from(1),
        }
    }

    fn is_zero(&self) -> bool {
        self.num.sign() == Sign::NoSign
    }
}

fn gcd(a: &BigInt, b: &BigInt) -> BigInt {
    let mut a = BigInt::from_biguint(Sign::Plus, a.magnitude().clone());
    let mut b = BigInt::from_biguint(Sign::Plus, b.magnitude().clone());
    while b.sign() != Sign::NoSign {
        let remainder = a % &b;
        a = b;
        b = remainder;
    }
    a
}

fn encode(n: BigInt) -> i64 {
    match i64::try_from(n.clone()) {
        Ok(n) => ops::int_result(n),
        Err(_) => value::bigint_new(n),
    }
}

fn to_bigint(v: i64) -> Option<BigInt> {
    if let Some(n) = value::as_integer(v) {
        return Some(BigInt::from(n));
    }
    if let Some(n) = value::as_bigint(v) {
        return Some(n.clone());
    }
    // Abstract ints (`int` subclasses such as `DummyIntegral`) carry the
    // builtin value as their scalar payload.
    if let Some(payload) = value::scalar_payload(v) {
        if payload != v {
            return to_bigint(payload);
        }
    }
    None
}

fn read_ratio(v: i64) -> Option<Ratio> {
    let class = value::instance_class_value(v)?;
    if globals::registry_get(CLASS_KEY) != Some(class) {
        return None;
    }
    let num = to_bigint(value::instance_attr(v, "_f_num")?)?;
    let den = to_bigint(value::instance_attr(v, "_f_den")?)?;
    Some(Ratio { num, den })
}

fn fraction_class() -> i64 {
    if let Some(class) = globals::registry_get(CLASS_KEY) {
        return class;
    }
    let methods = vec![
        ("__init__".to_string(), native(INIT, 3), hydro_ir::MethodKind::Normal),
        ("__repr__".to_string(), native(REPR, 1), hydro_ir::MethodKind::Normal),
        ("__str__".to_string(), native(STR, 1), hydro_ir::MethodKind::Normal),
        ("__hash__".to_string(), native(HASH, 1), hydro_ir::MethodKind::Normal),
        ("__eq__".to_string(), native(EQ, 2), hydro_ir::MethodKind::Normal),
        ("__ne__".to_string(), native(NE, 2), hydro_ir::MethodKind::Normal),
        ("__lt__".to_string(), native(LT, 2), hydro_ir::MethodKind::Normal),
        ("__le__".to_string(), native(LE, 2), hydro_ir::MethodKind::Normal),
        ("__gt__".to_string(), native(GT, 2), hydro_ir::MethodKind::Normal),
        ("__ge__".to_string(), native(GE, 2), hydro_ir::MethodKind::Normal),
        ("__float__".to_string(), native(FLOAT, 1), hydro_ir::MethodKind::Normal),
        ("__int__".to_string(), native(INT, 1), hydro_ir::MethodKind::Normal),
        ("__bool__".to_string(), native(BOOL, 1), hydro_ir::MethodKind::Normal),
        ("__neg__".to_string(), native(NEG, 1), hydro_ir::MethodKind::Normal),
        ("__pos__".to_string(), native(POS, 1), hydro_ir::MethodKind::Normal),
        ("__abs__".to_string(), native(ABS, 1), hydro_ir::MethodKind::Normal),
        ("__add__".to_string(), native(ADD, 2), hydro_ir::MethodKind::Normal),
        ("__radd__".to_string(), native(RADD, 2), hydro_ir::MethodKind::Normal),
        ("__sub__".to_string(), native(SUB, 2), hydro_ir::MethodKind::Normal),
        ("__rsub__".to_string(), native(RSUB, 2), hydro_ir::MethodKind::Normal),
        ("__mul__".to_string(), native(MUL, 2), hydro_ir::MethodKind::Normal),
        ("__rmul__".to_string(), native(RMUL, 2), hydro_ir::MethodKind::Normal),
        ("__truediv__".to_string(), native(TRUEDIV, 2), hydro_ir::MethodKind::Normal),
        ("__rtruediv__".to_string(), native(RTRUEDIV, 2), hydro_ir::MethodKind::Normal),
        ("__floordiv__".to_string(), native(FLOORDIV, 2), hydro_ir::MethodKind::Normal),
        ("__rfloordiv__".to_string(), native(RFLOORDIV, 2), hydro_ir::MethodKind::Normal),
        ("__mod__".to_string(), native(MOD, 2), hydro_ir::MethodKind::Normal),
        ("__rmod__".to_string(), native(RMOD, 2), hydro_ir::MethodKind::Normal),
        ("__pow__".to_string(), native(POW, 2), hydro_ir::MethodKind::Normal),
        ("__rpow__".to_string(), native(RPOW, 2), hydro_ir::MethodKind::Normal),
        ("__divmod__".to_string(), native(DIVMOD, 2), hydro_ir::MethodKind::Normal),
        ("__rdivmod__".to_string(), native(RDIVMOD, 2), hydro_ir::MethodKind::Normal),
        ("__round__".to_string(), native(ROUND, 2), hydro_ir::MethodKind::Normal),
        (
            "__floor__".to_string(),
            native(FLOOR, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__ceil__".to_string(),
            native(CEIL, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__trunc__".to_string(),
            native(TRUNC, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "is_integer".to_string(),
            native(IS_INTEGER, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "as_integer_ratio".to_string(),
            native(AS_INTEGER_RATIO, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__reduce__".to_string(),
            native(REDUCE, 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "limit_denominator".to_string(),
            native(LIMIT_DENOMINATOR, 2),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "from_decimal".to_string(),
            native(FROM_DECIMAL, 2),
            hydro_ir::MethodKind::Classmethod,
        ),
        (
            "from_float".to_string(),
            native(FROM_FLOAT, 2),
            hydro_ir::MethodKind::Classmethod,
        ),
        (
            "_from_coprime_ints".to_string(),
            native(FROM_COPRIME, 3),
            hydro_ir::MethodKind::Classmethod,
        ),
    ];
    let attrs = vec![
        (
            "numerator".to_string(),
            value::property_new(native(NUMERATOR, 1), NONE, NONE),
        ),
        (
            "denominator".to_string(),
            value::property_new(native(DENOMINATOR, 1), NONE, NONE),
        ),
    ];
    let class = value::class_new_full("Fraction".to_string(), NONE, methods, attrs);
    globals::registry_set(CLASS_KEY, class);
    class
}

fn native(name: &'static str, arity: usize) -> i64 {
    value::native_function_new(MODULE, name, arity)
}

fn build(ratio: Ratio) -> i64 {
    fraction_from_ratio(fraction_class(), ratio)
}

fn type_error(message: String) -> i64 {
    exc::raise_with_message(TYPE_ERROR, &message)
}

// -------------------------------------------------------------------------
// Construction
// -------------------------------------------------------------------------

fn parse_integer(text: &str) -> Option<BigInt> {
    BigInt::parse_bytes(text.trim().as_bytes(), 10)
}

/// Parses CPython's decimal/scientific string spelling exactly.
fn parse_decimal(text: &str) -> Option<Ratio> {
    let text = text.trim();
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(index) => (&rest[..index], rest[index + 1..].parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (mantissa, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(whole.len() + fraction.len());
    digits.push_str(whole);
    digits.push_str(fraction);
    let mut num = BigInt::parse_bytes(digits.as_bytes(), 10)?;
    if sign {
        num = -num;
    }
    let exponent = exponent - fraction.len() as i64;
    Ratio::new(num, BigInt::from(1)).ok().map(|mut ratio| {
        if exponent >= 0 {
            ratio.num *= BigInt::from(10).pow(exponent as u32);
            ratio.den = BigInt::from(1);
        } else {
            ratio.den = BigInt::from(10).pow((-exponent) as u32);
        }
        let divisor = gcd(&ratio.num, &ratio.den);
        if divisor > BigInt::from(1) {
            ratio.num /= &divisor;
            ratio.den /= &divisor;
        }
        ratio
    })
}

fn ratio_from_value(v: i64) -> Result<Ratio, i64> {
    if let Some(n) = to_bigint(v) {
        return Ok(Ratio::from_integer(n));
    }
    if let Some(f) = value::as_float(v) {
        // `float.as_integer_ratio()`, which CPython's constructors call,
        // rejects the non-finite values with these exceptions.
        return match f64_ratio(f) {
            FloatValue::Finite(ratio) => Ok(ratio),
            _ => Err(non_finite_error(f)),
        };
    }
    if let Some(text) = value::as_str(v) {
        let text = text.trim();
        if let Some((numerator, denominator)) = text.split_once('/') {
            let Some(num) = parse_integer(numerator) else {
                return Err(value_error(text));
            };
            let Some(den) = parse_integer(denominator) else {
                return Err(value_error(text));
            };
            return Ratio::new(num, den);
        }
        return parse_decimal(text).ok_or_else(|| value_error(text));
    }
    if let Some(ratio) = read_ratio(v) {
        return Ok(ratio);
    }
    Err(type_error(format!(
        "Fraction() argument must be a number or a string, not '{}'",
        value::type_name_of(v)
    )))
}

fn value_error(text: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, &format!("Invalid literal for Fraction: '{text}'"))
}

enum FloatValue {
    NaN,
    Infinite(bool),
    Finite(Ratio),
}

/// `float.as_integer_ratio()`'s rejection of a non-finite float, which the
/// CPython constructors surface unchanged.
fn non_finite_error(f: f64) -> i64 {
    if f.is_nan() {
        exc::raise_with_message(VALUE_ERROR, "cannot convert NaN to integer ratio")
    } else {
        exc::raise_with_message(OVERFLOW_ERROR, "cannot convert Infinity to integer ratio")
    }
}

/// Builds an instance of `class` holding a normalized ratio.
fn fraction_from_ratio(class: i64, ratio: Ratio) -> i64 {
    let instance = value::instance_new(class);
    let num = encode(ratio.num);
    let den = encode(ratio.den);
    let roots = crate::heap::root_values(&[instance, num, den]);
    value::instance_setattr(instance, "_f_num".to_string(), num);
    value::instance_setattr(instance, "_f_den".to_string(), den);
    crate::heap::release_roots(roots);
    instance
}

/// Exact rational value of a finite `f64`.
fn f64_ratio(f: f64) -> FloatValue {
    if f.is_nan() {
        return FloatValue::NaN;
    }
    if f.is_infinite() {
        return FloatValue::Infinite(f < 0.0);
    }
    if f == 0.0 {
        return FloatValue::Finite(Ratio::from_integer(BigInt::from(0)));
    }
    let negative = f.is_sign_negative();
    let bits = f.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, shift) = if exponent == 0 {
        // Subnormal: the value is `fraction * 2**-1074`.
        (fraction, -1074)
    } else {
        ((1u64 << 52) | fraction, exponent - 1075)
    };
    let mut num = BigInt::from(mantissa);
    let mut den = BigInt::from(1);
    if shift >= 0 {
        num <<= shift as u32;
    } else {
        den <<= (-shift) as u32;
    }
    if negative {
        num = -num;
    }
    FloatValue::Finite(Ratio::new(num, den).unwrap_or(Ratio {
        num: BigInt::from(0),
        den: BigInt::from(1),
    }))
}

fn fraction_init(args: &[i64]) -> i64 {
    let this = args[0];
    let (num, den) = match args.len() {
        1 => (BigInt::from(0), BigInt::from(1)),
        2 => {
            let ratio = match ratio_from_value(args[1]) {
                Ok(ratio) => ratio,
                Err(error) => return error,
            };
            (ratio.num, ratio.den)
        }
        3 => {
            let numerator = match ratio_from_value(args[1]) {
                Ok(ratio) => ratio,
                Err(error) => return error,
            };
            let denominator = match ratio_from_value(args[2]) {
                Ok(ratio) => ratio,
                Err(error) => return error,
            };
            let ratio = match Ratio::new(
                numerator.num * denominator.den,
                numerator.den * denominator.num,
            ) {
                Ok(ratio) => ratio,
                Err(error) => return error,
            };
            (ratio.num, ratio.den)
        }
        _ => {
            return type_error("Fraction() takes at most 2 arguments".to_string());
        }
    };
    let ratio = match Ratio::new(num, den) {
        Ok(ratio) => ratio,
        Err(error) => return error,
    };
    let num = encode(ratio.num);
    let den = encode(ratio.den);
    let roots = crate::heap::root_values(&[num, den]);
    value::instance_setattr(this, "_f_num".to_string(), num);
    value::instance_setattr(this, "_f_den".to_string(), den);
    crate::heap::release_roots(roots);
    NONE
}

fn from_float(args: &[i64]) -> i64 {
    let class = args[0];
    let raw = args[1];
    // CPython's `from_float` accepts any `numbers.Integral` and normalizes it
    // through `cls(f)`; only the remaining non-floats are rejected.
    if let Some(integer) = to_bigint(raw) {
        return fraction_from_ratio(class, Ratio::from_integer(integer));
    }
    let Some(f) = value::as_float(raw) else {
        return type_error(format!(
            "from_float() argument must be a float, not {}",
            value::type_name_of(raw)
        ));
    };
    match f64_ratio(f) {
        FloatValue::Finite(ratio) => fraction_from_ratio(class, ratio),
        FloatValue::NaN | FloatValue::Infinite(_) => non_finite_error(f),
    }
}

/// `_from_coprime_ints(numerator, denominator)`: stores the terms as given
/// (CPython trusts its callers to pass a lowest-terms ratio, and the test
/// suite relies on the original objects being kept unnormalized).
fn from_coprime(args: &[i64]) -> i64 {
    let class = args[0];
    let instance = value::instance_new(class);
    let roots = crate::heap::root_values(&[instance, args[1], args[2]]);
    value::instance_setattr(instance, "_f_num".to_string(), args[1]);
    value::instance_setattr(instance, "_f_den".to_string(), args[2]);
    crate::heap::release_roots(roots);
    instance
}

// -------------------------------------------------------------------------
// Comparisons
// -------------------------------------------------------------------------

enum Other {
    Rational(Ratio),
    Nan,
    Infinite(bool),
    Complex(f64, f64),
    /// A finite `Decimal` whose exponent is too large to materialize as a
    /// power of ten; only its order of magnitude is needed.
    Extreme { negative: bool, order: i128 },
    Unsupported,
}

impl Other {
    fn ratio(self) -> Option<Ratio> {
        match self {
            Other::Rational(ratio) => Some(ratio),
            _ => None,
        }
    }
}

fn is_decimal_instance(v: i64) -> bool {
    let Some(class) = value::instance_class_value(v) else {
        return false;
    };
    globals::registry_get("decimal.Decimal") == Some(class)
}

fn read_decimal(v: i64) -> Option<Other> {
    if !is_decimal_instance(v) {
        return None;
    }
    let sign = value::instance_attr(v, "_dec_sign").is_some_and(value::truthy);
    let special = value::instance_attr(v, "_dec_special")
        .and_then(value::as_integer)
        .unwrap_or(0);
    match special {
        1 | 2 => return Some(Other::Nan),
        3 => return Some(Other::Infinite(sign)),
        _ => {}
    }
    let digits = value::instance_attr(v, "_dec_digits").and_then(value::as_str)?;
    let exponent = value::instance_attr(v, "_dec_exp").and_then(value::as_integer)?;
    let mut num = BigInt::parse_bytes(digits.as_bytes(), 10).unwrap_or_else(|| BigInt::from(0));
    if sign {
        num = -num;
    }
    let order = i128::from(exponent) + digits.len() as i128 - 1;
    if exponent.unsigned_abs() > 20_000 {
        return Some(Other::Extreme {
            negative: sign,
            order,
        });
    }
    let mut ratio = if exponent >= 0 {
        Ratio::from_integer(num * BigInt::from(10).pow(exponent as u32))
    } else {
        Ratio {
            num,
            den: BigInt::from(10).pow((-exponent) as u32),
        }
    };
    let divisor = gcd(&ratio.num, &ratio.den);
    if divisor > BigInt::from(1) {
        ratio.num /= &divisor;
        ratio.den /= &divisor;
    }
    Some(Other::Rational(ratio))
}

fn other_operand(v: i64) -> Other {
    if let Some(n) = to_bigint(v) {
        return Other::Rational(Ratio::from_integer(n));
    }
    if let Some(f) = value::as_float(v) {
        return match f64_ratio(f) {
            FloatValue::NaN => Other::Nan,
            FloatValue::Infinite(negative) => Other::Infinite(negative),
            FloatValue::Finite(ratio) => Other::Rational(ratio),
        };
    }
    if let Some(ratio) = read_ratio(v) {
        return Other::Rational(ratio);
    }
    if crate::core::builtins::is_complex_instance(v) {
        let (real, imag) = crate::core::builtins::complex_components(v).unwrap_or((0.0, 0.0));
        return Other::Complex(real, imag);
    }
    if let Some(decimal) = read_decimal(v) {
        return decimal;
    }
    Other::Unsupported
}

fn compare_ratios(a: &Ratio, b: &Ratio) -> std::cmp::Ordering {
    (&a.num * &b.den).cmp(&(&b.num * &a.den))
}

/// Compares a fraction with another operand. `None` means unordered (NaN);
/// `Err(())` means the operand type has no ordering.
fn compare_other(a: &Ratio, other: Other) -> Result<Option<std::cmp::Ordering>, ()> {
    match other {
        Other::Rational(b) => Ok(Some(compare_ratios(a, &b))),
        Other::Nan => Ok(None),
        Other::Infinite(negative) => Ok(Some(if negative {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Less
        })),
        Other::Complex(_, _) => Err(()),
        Other::Extreme { negative, order } => {
            let num_digits = a.num.magnitude().to_str_radix(10).len() as i128;
            let den_digits = a.den.magnitude().to_str_radix(10).len() as i128;
            let fraction_order = num_digits - den_digits;
            let fraction_negative = a.num.sign() == Sign::Minus;
            if negative != fraction_negative {
                // Opposite signs decide immediately.
                return Ok(Some(if negative {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }));
            }
            // Same sign: compare magnitudes (the decimal's order of magnitude
            // against the fraction's digit-count estimate). Both negative
            // reverses the magnitude result.
            let decimal_magnitude_greater = if order > fraction_order + 1 {
                true
            } else if order < fraction_order - 1 {
                false
            } else {
                let fraction_float = bigint_float(&a.num) / bigint_float(&a.den);
                let decimal_float = 10f64.powi(order.clamp(-400, 400) as i32);
                decimal_float > fraction_float.abs()
            };
            let mut ordering = if decimal_magnitude_greater {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
            if fraction_negative {
                ordering = ordering.reverse();
            }
            Ok(Some(ordering))
        }
        Other::Unsupported => Err(()),
    }
}

fn bigint_float(n: &BigInt) -> f64 {
    value::bigint_to_f64(n).unwrap_or_else(|| {
        if n.sign() == Sign::Minus {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

fn equal(a: &Ratio, other: Other) -> i64 {
    match other {
        Other::Rational(b) => value::bool_value(compare_ratios(a, &b) == std::cmp::Ordering::Equal),
        Other::Nan | Other::Infinite(_) | Other::Extreme { .. } => value::FALSE,
        Other::Complex(real, imag) => {
            if imag != 0.0 {
                return value::FALSE;
            }
            match f64_ratio(real) {
                FloatValue::Finite(b) => {
                    value::bool_value(compare_ratios(a, &b) == std::cmp::Ordering::Equal)
                }
                _ => value::FALSE,
            }
        }
        Other::Unsupported => value::NOT_IMPLEMENTED,
    }
}

fn rich_compare(args: &[i64], expected: fn(std::cmp::Ordering) -> bool) -> i64 {
    let Some(left) = read_ratio(args[0]) else {
        return value::NOT_IMPLEMENTED;
    };
    match compare_other(&left, other_operand(args[1])) {
        Ok(Some(ordering)) => value::bool_value(expected(ordering)),
        Ok(None) => value::FALSE,
        Err(()) => value::NOT_IMPLEMENTED,
    }
}

fn eq_args(args: &[i64]) -> i64 {
    let Some(left) = read_ratio(args[0]) else {
        return value::NOT_IMPLEMENTED;
    };
    equal(&left, other_operand(args[1]))
}

fn ne_args(args: &[i64]) -> i64 {
    let result = eq_args(args);
    if result == value::NOT_IMPLEMENTED || exc::pending() {
        return result;
    }
    value::bool_value(!value::truthy(result))
}

// -------------------------------------------------------------------------
// Conversion, rendering and hashing
// -------------------------------------------------------------------------

fn float_value(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("Fraction.__float__ received a non-fraction".to_string());
    };
    value::float_new(bigint_float(&ratio.num) / bigint_float(&ratio.den))
}

fn int_value(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("Fraction.__int__ received a non-fraction".to_string());
    };
    encode(ratio.num / ratio.den)
}

fn bool_value(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => value::bool_value(!ratio.is_zero()),
        None => value::TRUE,
    }
}

fn negate(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("Fraction requires a fraction".to_string());
    };
    build(Ratio {
        num: -ratio.num,
        den: ratio.den,
    })
}

fn positive(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => build(ratio),
        None => type_error("Fraction requires a fraction".to_string()),
    }
}

fn absolute(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("Fraction requires a fraction".to_string());
    };
    build(Ratio {
        num: ratio.num.magnitude().clone().into(),
        den: ratio.den,
    })
}

fn render_ratio(ratio: &Ratio, nested: bool) -> String {
    if ratio.den == BigInt::from(1) {
        return ratio.num.to_string();
    }
    let body = format!("{}/{}", ratio.num, ratio.den);
    if nested {
        format!("Fraction({body})")
    } else {
        body
    }
}

fn repr_args(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => value::str_alloc(render_ratio(&ratio, true)),
        None => value::str_alloc("Fraction(0)".to_string()),
    }
}

fn str_args(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => value::str_alloc(render_ratio(&ratio, false)),
        None => value::str_alloc("0".to_string()),
    }
}

fn hash_args(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => ops::int_result(container::py_hash_ratio(&ratio.num, &ratio.den)),
        None => ops::int_result(container::py_hash_int(0)),
    }
}

fn numerator(args: &[i64]) -> i64 {
    value::instance_attr(args[0], "_f_num").unwrap_or_else(|| ops::int_result(0))
}

fn denominator(args: &[i64]) -> i64 {
    value::instance_attr(args[0], "_f_den").unwrap_or_else(|| ops::int_result(1))
}

/// Floor division of two `BigInt`s (the denominator is always positive).
fn floor_div_big(a: &BigInt, b: &BigInt) -> BigInt {
    let quotient = a / b;
    let remainder = a % b;
    if remainder.sign() == Sign::Minus {
        quotient - 1
    } else {
        quotient
    }
}

fn fraction_floor(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("__floor__() requires a Fraction".to_string());
    };
    encode(floor_div_big(&ratio.num, &ratio.den))
}

fn fraction_ceil(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("__ceil__() requires a Fraction".to_string());
    };
    encode(-floor_div_big(&-&ratio.num, &ratio.den))
}

fn fraction_trunc(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("__trunc__() requires a Fraction".to_string());
    };
    encode(&ratio.num / &ratio.den)
}

fn fraction_is_integer(args: &[i64]) -> i64 {
    match read_ratio(args[0]) {
        Some(ratio) => value::bool_value(ratio.den == BigInt::from(1)),
        None => value::FALSE,
    }
}

fn fraction_as_integer_ratio(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("as_integer_ratio() requires a Fraction".to_string());
    };
    let num = encode(ratio.num);
    let den = encode(ratio.den);
    let roots = crate::heap::root_values(&[num, den]);
    let result = value::tuple_new(vec![num, den]);
    crate::heap::release_roots(roots);
    result
}

fn fraction_reduce(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("__reduce__() requires a Fraction".to_string());
    };
    let class = value::instance_class_value(args[0]).unwrap_or_else(fraction_class);
    let num = encode(ratio.num);
    let den = encode(ratio.den);
    let roots = crate::heap::root_values(&[num, den, class]);
    let pair = value::tuple_new(vec![num, den]);
    let roots = {
        crate::heap::release_roots(roots);
        crate::heap::root_values(&[pair, class])
    };
    let result = value::tuple_new(vec![class, pair]);
    crate::heap::release_roots(roots);
    result
}

fn from_decimal(args: &[i64]) -> i64 {
    let class = args.first().copied().unwrap_or_else(fraction_class);
    let decimal = args.get(1).copied().unwrap_or(NONE);
    let pair = methods::call(
        decimal,
        b"as_integer_ratio".as_ptr(),
        16,
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        let _ = exc::clear();
        return type_error(format!(
            "Fraction.from_decimal() only takes Decimals, not {} ({})",
            value::repr(decimal),
            value::type_name(decimal)
        ));
    }
    let Some(items) = value::as_tuple(pair).filter(|items| items.len() == 2) else {
        return type_error(format!(
            "Fraction.from_decimal() only takes Decimals, not {} ({})",
            value::repr(decimal),
            value::type_name(decimal)
        ));
    };
    let (Some(num), Some(den)) = (to_bigint(items[0]), to_bigint(items[1])) else {
        return type_error("Fraction.from_decimal() got a non-integer ratio".to_string());
    };
    match Ratio::new(num, den) {
        Ok(ratio) => fraction_from_ratio(class, ratio),
        Err(error) => error,
    }
}

fn limit_denominator(args: &[i64]) -> i64 {
    let Some(ratio) = read_ratio(args[0]) else {
        return type_error("limit_denominator() requires a Fraction".to_string());
    };
    let max = match args.get(1).copied() {
        None | Some(NONE) => BigInt::from(1_000_000),
        Some(argument) => match to_bigint(argument) {
            Some(value) => value,
            None => {
                return type_error(format!(
                    "max_denominator should be an integer, not {}",
                    value::type_name(argument)
                ))
            }
        },
    };
    if max < BigInt::from(1) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "max_denominator should be at least 1",
        );
    }
    let class = value::instance_class_value(args[0]).unwrap_or_else(fraction_class);
    if ratio.den <= max {
        return fraction_from_ratio(class, ratio);
    }
    let (mut p0, mut q0, mut p1, mut q1) = (
        BigInt::from(0),
        BigInt::from(1),
        BigInt::from(1),
        BigInt::from(0),
    );
    let mut n = ratio.num.clone();
    let mut d = ratio.den.clone();
    loop {
        let a = floor_div_big(&n, &d);
        let q2 = &q0 + &a * &q1;
        if q2 > max {
            break;
        }
        let p2 = &p0 + &a * &p1;
        p0 = p1;
        q0 = q1;
        p1 = p2;
        q1 = q2;
        let r = &n - &a * &d;
        n = d;
        d = r;
    }
    let k = (&max - &q0) / &q1;
    let candidate_num = &p0 + &k * &p1;
    let candidate_den = &q0 + &k * &q1;
    let two = BigInt::from(2);
    if &two * &d * &candidate_den <= ratio.den {
        fraction_from_ratio(class, Ratio { num: p1, den: q1 })
    } else {
        fraction_from_ratio(
            class,
            Ratio {
                num: candidate_num,
                den: candidate_den,
            },
        )
    }
}

// -------------------------------------------------------------------------
// Module dispatch
// -------------------------------------------------------------------------

fn fraction_construct(args: &[i64]) -> i64 {
    let instance = value::instance_new(fraction_class());
    let mut all = Vec::with_capacity(args.len() + 1);
    all.push(instance);
    all.extend_from_slice(args);
    let roots = crate::heap::root_values(&all);
    let result = fraction_init(&all);
    crate::heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    instance
}

fn ratio_operand(value: i64) -> Option<Ratio> {
    other_operand(value).ratio()
}

fn ratio_add(a: &Ratio, b: &Ratio) -> Result<Ratio, i64> {
    Ratio::new(
        &a.num * &b.den + &b.num * &a.den,
        &a.den * &b.den,
    )
}

fn ratio_sub(a: &Ratio, b: &Ratio) -> Result<Ratio, i64> {
    Ratio::new(
        &a.num * &b.den - &b.num * &a.den,
        &a.den * &b.den,
    )
}

fn ratio_mul(a: &Ratio, b: &Ratio) -> Result<Ratio, i64> {
    Ratio::new(&a.num * &b.num, &a.den * &b.den)
}

fn ratio_div(a: &Ratio, b: &Ratio) -> Result<Ratio, i64> {
    Ratio::new(&a.num * &b.den, &a.den * &b.num)
}

fn ratio_floor_div(a: &Ratio, b: &Ratio) -> Result<BigInt, i64> {
    let num = &a.num * &b.den;
    let den = &a.den * &b.num;
    if den.sign() == Sign::NoSign {
        return Err(exc::raise_with_message(
            ZERO_DIVISION_ERROR,
            "Fraction division by zero",
        ));
    }
    let mut quotient = &num / &den;
    let remainder = &num % &den;
    if remainder.sign() != Sign::NoSign
        && (num.sign() == Sign::Minus) != (den.sign() == Sign::Minus)
    {
        quotient -= 1;
    }
    Ok(quotient)
}

/// `divmod(a, b)` for two normalized rationals: the integer floor quotient and
/// the exact remainder (`a - b * q`).
fn ratio_divmod(a: &Ratio, b: &Ratio) -> Result<(BigInt, Ratio), i64> {
    let quotient = ratio_floor_div(a, b)?;
    let product = ratio_mul(b, &Ratio::from_integer(quotient.clone()))?;
    let remainder = ratio_sub(a, &product)?;
    Ok((quotient, remainder))
}

/// `Fraction.__divmod__(self, other)` / `__rdivmod__`, returning `(int,
/// Fraction)` exactly like CPython's pure-Python implementation.
fn ratio_divmod_call(args: &[i64], reversed: bool) -> i64 {
    let Some(self_ratio) = args.first().copied().and_then(read_ratio) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied().and_then(ratio_operand) else {
        return value::NOT_IMPLEMENTED;
    };
    let (a, b) = if reversed {
        (&other, &self_ratio)
    } else {
        (&self_ratio, &other)
    };
    let (quotient, remainder) = match ratio_divmod(a, b) {
        Ok(pair) => pair,
        Err(err) => return err,
    };
    let quotient = encode(quotient);
    let remainder = build(remainder);
    let roots = crate::heap::root_values(&[quotient, remainder]);
    let tuple = value::tuple_new(vec![quotient, remainder]);
    crate::heap::release_roots(roots);
    tuple
}

/// `round(num / den)` with CPython's half-to-even rule, for `den > 0`.
fn ratio_round_half_even(ratio: &Ratio) -> BigInt {
    let (mut quotient, mut remainder) = (&ratio.num / &ratio.den, &ratio.num % &ratio.den);
    if remainder.sign() == Sign::Minus {
        quotient -= 1;
        remainder += &ratio.den;
    }
    match (&remainder * 2i32).cmp(&ratio.den) {
        Ordering::Greater => quotient + 1,
        Ordering::Less => quotient,
        // Exact tie: round to the even neighbour.
        Ordering::Equal => {
            if (&quotient % 2i32).sign() == Sign::NoSign {
                quotient
            } else {
                quotient + 1
            }
        }
    }
}

/// `Fraction.__round__(self, ndigits=None)`.
///
/// Without `ndigits` the result is an `int`; with `ndigits` it is a `Fraction`
/// rounded half-to-even to that many decimal places, matching CPython's
/// pure-Python implementation.
fn fraction_round(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(read_ratio) else {
        return type_error("Fraction.__round__ called on a non-Fraction".to_string());
    };
    let ndigits = args.get(1).copied().unwrap_or(NONE);
    if ndigits == NONE {
        return encode(ratio_round_half_even(&ratio));
    }
    let Some(n) = value::as_integer(ndigits) else {
        return type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name_of(ndigits)
        ));
    };
    let magnitude = n.unsigned_abs();
    if magnitude > 100_000 {
        // Rounding to that many places either leaves the value untouched
        // (`n > 0`) or collapses it to zero (`n < 0`).
        let result = if n >= 0 {
            ratio
        } else {
            Ratio::from_integer(BigInt::from(0))
        };
        return build(result);
    }
    let shift = BigInt::from(10).pow(magnitude as u32);
    let scaled = if n >= 0 {
        Ratio::new(&ratio.num * &shift, ratio.den.clone())
    } else {
        Ratio::new(ratio.num.clone(), &ratio.den * &shift)
    };
    let scaled = match scaled {
        Ok(scaled) => scaled,
        Err(err) => return err,
    };
    let rounded = ratio_round_half_even(&scaled);
    let result = if n >= 0 {
        Ratio::new(rounded, shift)
    } else {
        Ratio::new(rounded * shift, BigInt::from(1))
    };
    match result {
        Ok(result) => build(result),
        Err(err) => err,
    }
}

fn ratio_binary(args: &[i64], op: char, reversed: bool) -> i64 {
    let Some(left) = args.first().copied().and_then(read_ratio) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(right) = args.get(1).copied().and_then(ratio_operand) else {
        return value::NOT_IMPLEMENTED;
    };
    let (a, b) = if reversed {
        (&right, &left)
    } else {
        (&left, &right)
    };
    let result = match op {
        '+' => ratio_add(a, b).map(build),
        '-' => ratio_sub(a, b).map(build),
        '*' => ratio_mul(a, b).map(build),
        '/' => ratio_div(a, b).map(build),
        'f' => ratio_floor_div(a, b).map(value::bigint_new),
        '%' => {
            let quotient = match ratio_floor_div(a, b) {
                Ok(quotient) => quotient,
                Err(err) => return err,
            };
            let product = match ratio_mul(b, &Ratio::from_integer(quotient)) {
                Ok(product) => product,
                Err(err) => return err,
            };
            ratio_sub(a, &product).map(build)
        }
        _ => return value::NOT_IMPLEMENTED,
    };
    match result {
        Ok(value) => value,
        Err(err) => err,
    }
}

fn ratio_pow(args: &[i64], reversed: bool) -> i64 {
    let Some(base) = args.first().copied().and_then(read_ratio) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(exponent) = args.get(1).copied().and_then(to_bigint) else {
        return value::NOT_IMPLEMENTED;
    };
    let (base, exponent) = if reversed {
        let Some(other) = args.get(1).copied().and_then(ratio_operand) else {
            return value::NOT_IMPLEMENTED;
        };
        (other, to_bigint(args[0]))
    } else {
        (base, Some(exponent))
    };
    let Some(exponent) = exponent else {
        return value::NOT_IMPLEMENTED;
    };
    let negative = exponent.sign() == Sign::Minus;
    let exponent = if negative { -exponent } else { exponent };
    let Ok(exp) = u32::try_from(exponent) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "exponent too large");
    };
    let ratio = if negative {
        Ratio::new(base.den.pow(exp), base.num.pow(exp))
    } else {
        Ratio::new(base.num.pow(exp), base.den.pow(exp))
    };
    match ratio {
        Ok(ratio) => build(ratio),
        Err(err) => err,
    }
}

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // `fractions.Fraction(...)` lowered as a module call constructs the
        // class instance directly.
        "Fraction" => fraction_construct(args),
        INIT => fraction_init(args),
        REPR => repr_args(args),
        STR => str_args(args),
        HASH => hash_args(args),
        EQ => eq_args(args),
        NE => ne_args(args),
        LT => rich_compare(args, |order| order == std::cmp::Ordering::Less),
        LE => rich_compare(args, |order| order != std::cmp::Ordering::Greater),
        GT => rich_compare(args, |order| order == std::cmp::Ordering::Greater),
        GE => rich_compare(args, |order| order != std::cmp::Ordering::Less),
        FLOAT => float_value(args),
        INT => int_value(args),
        BOOL => bool_value(args),
        NEG => negate(args),
        POS => positive(args),
        ABS => absolute(args),
        ADD => ratio_binary(args, '+', false),
        RADD => ratio_binary(args, '+', true),
        SUB => ratio_binary(args, '-', false),
        RSUB => ratio_binary(args, '-', true),
        MUL => ratio_binary(args, '*', false),
        RMUL => ratio_binary(args, '*', true),
        TRUEDIV => ratio_binary(args, '/', false),
        RTRUEDIV => ratio_binary(args, '/', true),
        FLOORDIV => ratio_binary(args, 'f', false),
        RFLOORDIV => ratio_binary(args, 'f', true),
        MOD => ratio_binary(args, '%', false),
        RMOD => ratio_binary(args, '%', true),
        POW => ratio_pow(args, false),
        RPOW => ratio_pow(args, true),
        DIVMOD => ratio_divmod_call(args, false),
        RDIVMOD => ratio_divmod_call(args, true),
        ROUND => fraction_round(args),
        NUMERATOR => numerator(args),
        DENOMINATOR => denominator(args),
        FROM_FLOAT => from_float(args),
        FROM_COPRIME => from_coprime(args),
        FROM_DECIMAL => from_decimal(args),
        LIMIT_DENOMINATOR => limit_denominator(args),
        FLOOR => fraction_floor(args),
        CEIL => fraction_ceil(args),
        TRUNC => fraction_trunc(args),
        IS_INTEGER => fraction_is_integer(args),
        AS_INTEGER_RATIO => fraction_as_integer_ratio(args),
        REDUCE => fraction_reduce(args),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'fractions' has no attribute '{function}'"),
        ),
    }
}

fn getattr(name: &str) -> Option<i64> {
    (name == "Fraction").then(fraction_class)
}

fn constant(name: &str) -> Option<i64> {
    (name == "Fraction").then(fraction_class)
}

static SPECS: &[(&str, hydro_ir::stdlib::FunctionSpec)] = &[
    (INIT, spec(INIT, 1, 3)),
    (REPR, spec(REPR, 1, 1)),
    (STR, spec(STR, 1, 1)),
    (HASH, spec(HASH, 1, 1)),
    (EQ, spec(EQ, 2, 2)),
    (NE, spec(NE, 2, 2)),
    (LT, spec(LT, 2, 2)),
    (LE, spec(LE, 2, 2)),
    (GT, spec(GT, 2, 2)),
    (GE, spec(GE, 2, 2)),
    (FLOAT, spec(FLOAT, 1, 1)),
    (INT, spec(INT, 1, 1)),
    (BOOL, spec(BOOL, 1, 1)),
    (NEG, spec(NEG, 1, 1)),
    (POS, spec(POS, 1, 1)),
    (ABS, spec(ABS, 1, 1)),
    (ADD, spec(ADD, 2, 2)),
    (RADD, spec(RADD, 2, 2)),
    (SUB, spec(SUB, 2, 2)),
    (RSUB, spec(RSUB, 2, 2)),
    (MUL, spec(MUL, 2, 2)),
    (RMUL, spec(RMUL, 2, 2)),
    (TRUEDIV, spec(TRUEDIV, 2, 2)),
    (RTRUEDIV, spec(RTRUEDIV, 2, 2)),
    (FLOORDIV, spec(FLOORDIV, 2, 2)),
    (RFLOORDIV, spec(RFLOORDIV, 2, 2)),
    (MOD, spec(MOD, 2, 2)),
    (RMOD, spec(RMOD, 2, 2)),
    (POW, spec(POW, 2, 2)),
    (RPOW, spec(RPOW, 2, 2)),
    (DIVMOD, spec(DIVMOD, 2, 2)),
    (RDIVMOD, spec(RDIVMOD, 2, 2)),
    (ROUND, spec(ROUND, 1, 2)),
    (NUMERATOR, spec(NUMERATOR, 1, 1)),
    (DENOMINATOR, spec(DENOMINATOR, 1, 1)),
    (FROM_FLOAT, spec(FROM_FLOAT, 2, 2)),
    (FROM_COPRIME, spec(FROM_COPRIME, 3, 3)),
    (FROM_DECIMAL, spec(FROM_DECIMAL, 2, 2)),
    (LIMIT_DENOMINATOR, spec(LIMIT_DENOMINATOR, 1, 2)),
    (FLOOR, spec(FLOOR, 1, 1)),
    (CEIL, spec(CEIL, 1, 1)),
    (TRUNC, spec(TRUNC, 1, 1)),
    (IS_INTEGER, spec(IS_INTEGER, 1, 1)),
    (AS_INTEGER_RATIO, spec(AS_INTEGER_RATIO, 1, 1)),
    (REDUCE, spec(REDUCE, 1, 1)),
];

const fn spec(
    name: &'static str,
    min_args: usize,
    max_args: usize,
) -> hydro_ir::stdlib::FunctionSpec {
    hydro_ir::stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params: &[],
        dynamic_keywords: false,
    }
}

fn function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    SPECS.iter().find(|(key, _)| *key == name).map(|(_, spec)| spec)
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    getattr: Some(getattr),
    constant: Some(constant),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

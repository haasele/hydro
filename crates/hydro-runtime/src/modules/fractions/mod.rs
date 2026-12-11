//! `fractions.Fraction`: exact rational numbers.
//!
<<<<<<< HEAD
//! Values are stored in a native class instance as a normalized numerator and
//! denominator (`BigInt` when they do not fit a tagged integer), so
//! `numerator`, `denominator`, comparisons against `int`/`float`/`Decimal`, the
//! CPython numeric hash and `float(fraction)` follow the reference semantics.
//! Arithmetic outside comparisons is intentionally limited to `+`/`-`/`*`/`/`
//! returning exact fractions, which covers the official `test_numeric_tower`
//! and `test_compare` requirements.

use num_bigint::{BigInt, Sign};

use crate::container;
use crate::core::globals;
use crate::exc::{self, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR, ZERO_DIVISION_ERROR};
use crate::ops;
=======
//! `fractions.Fraction` is a real class value (registry-cached) so Python code
//! can subclass it (`class D(fractions.Fraction): ...`) and instances keep
//! their subclass identity. The constructor, the arithmetic/comparison method
//! surface and the integer conversions are implemented here; the numerator
//! and denominator are stored exactly as arbitrary-precision Python integers.
//!
//! Instances also carry the exact IEEE-754 quotient as a scalar payload. That
//! keeps `float(Fraction(...))` and the runtime's numeric fallbacks working
//! the way they did when `Fraction` evaluated to a plain float, while the
//! methods below provide the exact rational semantics.

use num_bigint::{BigInt, Sign};
use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::core::builtins;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR, ZERO_DIVISION_ERROR};
>>>>>>> main
use crate::value::{self, NONE};

use super::ModuleDef;

const MODULE: &str = "fractions";
<<<<<<< HEAD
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
const NUMERATOR: &str = "Fraction.numerator";
const DENOMINATOR: &str = "Fraction.denominator";
const FROM_FLOAT: &str = "Fraction.from_float";
const FROM_COPRIME: &str = "Fraction._from_coprime_ints";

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
        NUMERATOR => numerator(args),
        DENOMINATOR => denominator(args),
        FROM_FLOAT => from_float(args),
        FROM_COPRIME => from_coprime(args),
=======
const CLASS_KEY: &str = "fractions.Fraction.class";
const NUMERATOR_ATTR: &str = "_numerator";
const DENOMINATOR_ATTR: &str = "_denominator";
const DEFAULT_MAX_DENOMINATOR: i64 = 1_000_000;

/// Dispatches a native `fractions` function or class method. Arity is enforced
/// by the central spec (or the local method table) before this point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "Fraction" => construct_from_args(fraction_class(), args),
        "Fraction.__init__" => fraction_init(args),
        "Fraction.__repr__" => repr(args),
        "Fraction.__str__" => to_str(args),
        "Fraction.__format__" => format(args),
        "Fraction.__eq__" => eq(args),
        "Fraction.__lt__" => ordering(args, Ordering::Lt),
        "Fraction.__le__" => ordering(args, Ordering::Le),
        "Fraction.__gt__" => ordering(args, Ordering::Gt),
        "Fraction.__ge__" => ordering(args, Ordering::Ge),
        "Fraction.__hash__" => hash(args),
        "Fraction.__bool__" => bool_value(args),
        "Fraction.__add__" => add_sub(args, false, false),
        "Fraction.__radd__" => add_sub(args, false, true),
        "Fraction.__sub__" => add_sub(args, true, false),
        "Fraction.__rsub__" => add_sub(args, true, true),
        "Fraction.__mul__" => mul(args, false),
        "Fraction.__rmul__" => mul(args, true),
        "Fraction.__truediv__" => truediv(args, false),
        "Fraction.__rtruediv__" => truediv(args, true),
        "Fraction.__floordiv__" => floordiv(args, false),
        "Fraction.__rfloordiv__" => floordiv(args, true),
        "Fraction.__mod__" => modulo(args, false),
        "Fraction.__rmod__" => modulo(args, true),
        "Fraction.__pow__" => pow(args, false),
        "Fraction.__rpow__" => pow(args, true),
        "Fraction.__neg__" => negate(args),
        "Fraction.__pos__" => unary_self(args),
        "Fraction.__abs__" => absolute(args),
        "Fraction.__float__" => to_float(args),
        "Fraction.__int__" | "Fraction.__trunc__" => to_int(args, Truncation::Trunc),
        "Fraction.__floor__" => to_int(args, Truncation::Floor),
        "Fraction.__ceil__" => to_int(args, Truncation::Ceil),
        "Fraction.__round__" => round(args),
        "Fraction.__complex__" => to_complex(args),
        "Fraction.is_integer" => is_integer(args),
        "Fraction.as_integer_ratio" => as_integer_ratio(args),
        "Fraction.limit_denominator" => limit_denominator(args),
        "Fraction.from_float" => from_float(args),
        "Fraction.from_decimal" => from_decimal(args),
        "Fraction.from_number" => from_number(args),
        "Fraction.__reduce__" => reduce(args),
        "Fraction.__copy__" => copy(args),
        "Fraction.__deepcopy__" => copy(args),
        "Fraction.numerator" => numerator_property(args),
        "Fraction.denominator" => denominator_property(args),
        "Fraction.real" => unary_self(args),
        "Fraction.imag" => value::encode_int(0).unwrap_or(NONE),
>>>>>>> main
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'fractions' has no attribute '{function}'"),
        ),
    }
}

<<<<<<< HEAD
=======
/// Keyword-capable dispatch. The shared binder has already moved declared
/// parameter names into their positional slots; nothing else is accepted.
fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        let shown = function.strip_prefix("Fraction.").unwrap_or(function);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{shown}() got an unexpected keyword argument '{name}'"),
        );
    }
    call(function, args)
}

>>>>>>> main
fn getattr(name: &str) -> Option<i64> {
    (name == "Fraction").then(fraction_class)
}

<<<<<<< HEAD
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
    (NUMERATOR, spec(NUMERATOR, 1, 1)),
    (DENOMINATOR, spec(DENOMINATOR, 1, 1)),
    (FROM_FLOAT, spec(FROM_FLOAT, 2, 2)),
    (FROM_COPRIME, spec(FROM_COPRIME, 3, 3)),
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

=======
>>>>>>> main
/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
<<<<<<< HEAD
    getattr: Some(getattr),
    constant: Some(constant),
=======
    call_kw: Some(call_kw),
    getattr: Some(getattr),
>>>>>>> main
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

<<<<<<< HEAD
=======
fn native(name: &'static str, arity: usize) -> i64 {
    value::native_function_new(MODULE, name, arity)
}

/// The cached `fractions.Fraction` class value.
pub(crate) fn fraction_class() -> i64 {
    if let Some(cached) = globals::registry_get(CLASS_KEY) {
        return cached;
    }
    let mut methods: Vec<(String, i64, hydro_ir::MethodKind)> = Vec::new();
    for (name, arity, kind) in [
        ("__init__", usize::MAX, hydro_ir::MethodKind::Normal),
        ("__repr__", 1, hydro_ir::MethodKind::Normal),
        ("__str__", 1, hydro_ir::MethodKind::Normal),
        ("__format__", 2, hydro_ir::MethodKind::Normal),
        ("__eq__", 2, hydro_ir::MethodKind::Normal),
        ("__lt__", 2, hydro_ir::MethodKind::Normal),
        ("__le__", 2, hydro_ir::MethodKind::Normal),
        ("__gt__", 2, hydro_ir::MethodKind::Normal),
        ("__ge__", 2, hydro_ir::MethodKind::Normal),
        ("__hash__", 1, hydro_ir::MethodKind::Normal),
        ("__bool__", 1, hydro_ir::MethodKind::Normal),
        ("__add__", 2, hydro_ir::MethodKind::Normal),
        ("__radd__", 2, hydro_ir::MethodKind::Normal),
        ("__sub__", 2, hydro_ir::MethodKind::Normal),
        ("__rsub__", 2, hydro_ir::MethodKind::Normal),
        ("__mul__", 2, hydro_ir::MethodKind::Normal),
        ("__rmul__", 2, hydro_ir::MethodKind::Normal),
        ("__truediv__", 2, hydro_ir::MethodKind::Normal),
        ("__rtruediv__", 2, hydro_ir::MethodKind::Normal),
        ("__floordiv__", 2, hydro_ir::MethodKind::Normal),
        ("__rfloordiv__", 2, hydro_ir::MethodKind::Normal),
        ("__mod__", 2, hydro_ir::MethodKind::Normal),
        ("__rmod__", 2, hydro_ir::MethodKind::Normal),
        ("__pow__", 2, hydro_ir::MethodKind::Normal),
        ("__rpow__", 2, hydro_ir::MethodKind::Normal),
        ("__neg__", 1, hydro_ir::MethodKind::Normal),
        ("__pos__", 1, hydro_ir::MethodKind::Normal),
        ("__abs__", 1, hydro_ir::MethodKind::Normal),
        ("__float__", 1, hydro_ir::MethodKind::Normal),
        ("__int__", 1, hydro_ir::MethodKind::Normal),
        ("__trunc__", 1, hydro_ir::MethodKind::Normal),
        ("__floor__", 1, hydro_ir::MethodKind::Normal),
        ("__ceil__", 1, hydro_ir::MethodKind::Normal),
        ("__round__", 2, hydro_ir::MethodKind::Normal),
        ("__complex__", 1, hydro_ir::MethodKind::Normal),
        ("is_integer", 1, hydro_ir::MethodKind::Normal),
        ("as_integer_ratio", 1, hydro_ir::MethodKind::Normal),
        ("limit_denominator", 2, hydro_ir::MethodKind::Normal),
        ("from_float", 2, hydro_ir::MethodKind::Classmethod),
        ("from_decimal", 2, hydro_ir::MethodKind::Classmethod),
        ("from_number", 2, hydro_ir::MethodKind::Classmethod),
        ("__reduce__", 1, hydro_ir::MethodKind::Normal),
        ("__copy__", 1, hydro_ir::MethodKind::Normal),
        ("__deepcopy__", 2, hydro_ir::MethodKind::Normal),
    ] {
        methods.push((
            name.to_string(),
            native(method_name(name), arity),
            kind,
        ));
    }
    let numerator = value::property_new(native("Fraction.numerator", 1), NONE, NONE);
    let denominator = value::property_new(native("Fraction.denominator", 1), NONE, NONE);
    let real = value::property_new(native("Fraction.real", 1), NONE, NONE);
    let imag = value::property_new(native("Fraction.imag", 1), NONE, NONE);
    let attrs = vec![
        ("numerator".to_string(), numerator),
        ("denominator".to_string(), denominator),
        ("real".to_string(), real),
        ("imag".to_string(), imag),
    ];
    let mut roots_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    roots_values.push(numerator);
    roots_values.push(denominator);
    roots_values.push(real);
    roots_values.push(imag);
    let method_roots = crate::heap::root_values(&roots_values);
    let class = value::class_new_full("Fraction".to_string(), NONE, methods, attrs);
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(CLASS_KEY, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(method_roots);
    class
}

fn method_name(name: &str) -> &'static str {
    match name {
        "__init__" => "Fraction.__init__",
        "__repr__" => "Fraction.__repr__",
        "__str__" => "Fraction.__str__",
        "__format__" => "Fraction.__format__",
        "__eq__" => "Fraction.__eq__",
        "__lt__" => "Fraction.__lt__",
        "__le__" => "Fraction.__le__",
        "__gt__" => "Fraction.__gt__",
        "__ge__" => "Fraction.__ge__",
        "__hash__" => "Fraction.__hash__",
        "__bool__" => "Fraction.__bool__",
        "__add__" => "Fraction.__add__",
        "__radd__" => "Fraction.__radd__",
        "__sub__" => "Fraction.__sub__",
        "__rsub__" => "Fraction.__rsub__",
        "__mul__" => "Fraction.__mul__",
        "__rmul__" => "Fraction.__rmul__",
        "__truediv__" => "Fraction.__truediv__",
        "__rtruediv__" => "Fraction.__rtruediv__",
        "__floordiv__" => "Fraction.__floordiv__",
        "__rfloordiv__" => "Fraction.__rfloordiv__",
        "__mod__" => "Fraction.__mod__",
        "__rmod__" => "Fraction.__rmod__",
        "__pow__" => "Fraction.__pow__",
        "__rpow__" => "Fraction.__rpow__",
        "__neg__" => "Fraction.__neg__",
        "__pos__" => "Fraction.__pos__",
        "__abs__" => "Fraction.__abs__",
        "__float__" => "Fraction.__float__",
        "__int__" => "Fraction.__int__",
        "__trunc__" => "Fraction.__trunc__",
        "__floor__" => "Fraction.__floor__",
        "__ceil__" => "Fraction.__ceil__",
        "__round__" => "Fraction.__round__",
        "__complex__" => "Fraction.__complex__",
        "is_integer" => "Fraction.is_integer",
        "as_integer_ratio" => "Fraction.as_integer_ratio",
        "limit_denominator" => "Fraction.limit_denominator",
        "from_float" => "Fraction.from_float",
        "from_decimal" => "Fraction.from_decimal",
        "from_number" => "Fraction.from_number",
        "__reduce__" => "Fraction.__reduce__",
        "__copy__" => "Fraction.__copy__",
        "__deepcopy__" => "Fraction.__deepcopy__",
        _ => unreachable!("method name table is complete"),
    }
}

/// Native method table consumed by the shared dispatcher. The central
/// `ModuleSpec` only declares the module-level `Fraction` constructor, so the
/// class methods carry their arity here.
const fn method_spec(
    name: &'static str,
    min: usize,
    max: usize,
    params: &'static [&'static str],
) -> hydro_ir::stdlib::FunctionSpec {
    hydro_ir::stdlib::FunctionSpec {
        name,
        min_args: min,
        max_args: max,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: false,
    }
}

static METHOD_SPECS: &[hydro_ir::stdlib::FunctionSpec] = &[
    method_spec("Fraction", 0, 2, &["numerator", "denominator"]),
    method_spec(
        "Fraction.__init__",
        1,
        3,
        &["self", "numerator", "denominator"],
    ),
    method_spec("Fraction.__repr__", 1, 1, &[]),
    method_spec("Fraction.__str__", 1, 1, &[]),
    method_spec("Fraction.__format__", 1, 2, &["self", "format_spec"]),
    method_spec("Fraction.__eq__", 2, 2, &[]),
    method_spec("Fraction.__lt__", 2, 2, &[]),
    method_spec("Fraction.__le__", 2, 2, &[]),
    method_spec("Fraction.__gt__", 2, 2, &[]),
    method_spec("Fraction.__ge__", 2, 2, &[]),
    method_spec("Fraction.__hash__", 1, 1, &[]),
    method_spec("Fraction.__bool__", 1, 1, &[]),
    method_spec("Fraction.__add__", 2, 2, &[]),
    method_spec("Fraction.__radd__", 2, 2, &[]),
    method_spec("Fraction.__sub__", 2, 2, &[]),
    method_spec("Fraction.__rsub__", 2, 2, &[]),
    method_spec("Fraction.__mul__", 2, 2, &[]),
    method_spec("Fraction.__rmul__", 2, 2, &[]),
    method_spec("Fraction.__truediv__", 2, 2, &[]),
    method_spec("Fraction.__rtruediv__", 2, 2, &[]),
    method_spec("Fraction.__floordiv__", 2, 2, &[]),
    method_spec("Fraction.__rfloordiv__", 2, 2, &[]),
    method_spec("Fraction.__mod__", 2, 2, &[]),
    method_spec("Fraction.__rmod__", 2, 2, &[]),
    method_spec("Fraction.__pow__", 2, 2, &[]),
    method_spec("Fraction.__rpow__", 2, 2, &[]),
    method_spec("Fraction.__neg__", 1, 1, &[]),
    method_spec("Fraction.__pos__", 1, 1, &[]),
    method_spec("Fraction.__abs__", 1, 1, &[]),
    method_spec("Fraction.__float__", 1, 1, &[]),
    method_spec("Fraction.__int__", 1, 1, &[]),
    method_spec("Fraction.__trunc__", 1, 1, &[]),
    method_spec("Fraction.__floor__", 1, 1, &[]),
    method_spec("Fraction.__ceil__", 1, 1, &[]),
    method_spec("Fraction.__round__", 1, 2, &["self", "ndigits"]),
    method_spec("Fraction.__complex__", 1, 1, &[]),
    method_spec("Fraction.is_integer", 1, 1, &[]),
    method_spec("Fraction.as_integer_ratio", 1, 1, &[]),
    method_spec(
        "Fraction.limit_denominator",
        1,
        2,
        &["self", "max_denominator"],
    ),
    method_spec("Fraction.from_float", 2, 2, &[]),
    method_spec("Fraction.from_decimal", 2, 2, &[]),
    method_spec("Fraction.from_number", 2, 2, &[]),
    method_spec("Fraction.__reduce__", 1, 1, &[]),
    method_spec("Fraction.__copy__", 1, 1, &[]),
    method_spec("Fraction.__deepcopy__", 1, 2, &[]),
    method_spec("Fraction.numerator", 1, 1, &[]),
    method_spec("Fraction.denominator", 1, 1, &[]),
    method_spec("Fraction.real", 1, 1, &[]),
    method_spec("Fraction.imag", 1, 1, &[]),
];

fn function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    METHOD_SPECS.iter().find(|spec| spec.name == name)
}

// ---------------------------------------------------------------------------
// Exact ratios
// ---------------------------------------------------------------------------

/// An exact rational value as a pair of arbitrary-precision integers.
#[derive(Clone)]
struct Ratio {
    numerator: BigInt,
    denominator: BigInt,
}

impl Ratio {
    fn new(numerator: BigInt, denominator: BigInt) -> Ratio {
        Ratio {
            numerator,
            denominator,
        }
    }
}

fn pow10(exp: u32) -> BigInt {
    // Exponentiation by squaring keeps the 5000-digit literals in
    // `test_fractions` cheap.
    let mut result = BigInt::one();
    let mut base = BigInt::from(10);
    let mut exp = exp;
    while exp > 0 {
        if exp & 1 == 1 {
            result *= &base;
        }
        exp >>= 1;
        if exp > 0 {
            base = &base * &base;
        }
    }
    result
}

fn gcd(mut a: BigInt, mut b: BigInt) -> BigInt {
    a = a.abs();
    b = b.abs();
    while !b.is_zero() {
        let remainder = &a % &b;
        a = b;
        b = remainder;
    }
    a
}

fn floor_div(a: &BigInt, b: &BigInt) -> BigInt {
    let quotient = a / b;
    let remainder = a % b;
    if !remainder.is_zero() && (remainder.sign() == Sign::Minus) != (b.sign() == Sign::Minus) {
        quotient - 1
    } else {
        quotient
    }
}

/// Reduces `n/d` to lowest terms with a positive denominator. Returns `None`
/// when the denominator is zero; callers choose the error message.
fn reduced(numerator: BigInt, denominator: BigInt) -> Option<Ratio> {
    if denominator.is_zero() {
        return None;
    }
    let (mut numerator, mut denominator) = (numerator, denominator);
    if denominator.sign() == Sign::Minus {
        numerator = -numerator;
        denominator = -denominator;
    }
    let divisor = gcd(numerator.clone(), denominator.clone());
    if !divisor.is_zero() && !divisor.is_one() {
        numerator /= &divisor;
        denominator /= &divisor;
    }
    Some(Ratio::new(numerator, denominator))
}

/// Exact ratio of a finite IEEE-754 float; `None` for NaN/infinity.
fn float_ratio(float: f64) -> Option<Ratio> {
    if !float.is_finite() {
        return None;
    }
    if float == 0.0 {
        return Some(Ratio::new(BigInt::zero(), BigInt::one()));
    }
    let bits = float.to_bits();
    let negative = (bits >> 63) != 0;
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if exponent_bits == 0 {
        (BigInt::from(fraction), -1074)
    } else {
        (
            BigInt::from(fraction | (1u64 << 52)),
            exponent_bits - 1075,
        )
    };
    let mut numerator = mantissa;
    if negative {
        numerator = -numerator;
    }
    if exponent >= 0 {
        Some(Ratio::new(numerator << exponent as u32, BigInt::one()))
    } else {
        Some(Ratio::new(
            numerator,
            BigInt::one() << (-exponent) as u32,
        ))
    }
}

/// Approximate a ratio as a finite double. Values whose components exceed
/// the double range are scaled from their leading bits, so `float(huge / huge)`
/// stays the quotient instead of `inf / inf`.
fn ratio_to_f64(ratio: &Ratio) -> f64 {
    let numerator = &ratio.numerator;
    let denominator = &ratio.denominator;
    if numerator.is_zero() {
        return 0.0;
    }
    let sign = if numerator.sign() == Sign::Minus {
        -1.0
    } else {
        1.0
    };
    let numerator = numerator.abs();
    let denominator = denominator.abs();
    let numerator_bits = numerator.bits();
    let denominator_bits = denominator.bits();
    if numerator_bits <= 950 && denominator_bits <= 950 {
        let numerator = value::bigint_to_f64(&numerator).unwrap_or(f64::INFINITY);
        let denominator = value::bigint_to_f64(&denominator).unwrap_or(f64::INFINITY);
        return sign * numerator / denominator;
    }
    let exponent = numerator_bits as i64 - denominator_bits as i64;
    let numerator = top_bits(&numerator) as f64;
    let denominator = top_bits(&denominator) as f64;
    sign * (numerator / denominator) * 2f64.powi(exponent.clamp(-4000, 4000) as i32)
}

fn top_bits(value: &BigInt) -> u64 {
    let bits = value.bits();
    let shifted = if bits > 64 {
        value >> (bits - 64) as usize
    } else {
        value.clone()
    };
    shifted.to_u64().unwrap_or(u64::MAX)
}

/// Integer value of a Python int (or int subclass instance).
fn exact_int(value: i64) -> Option<BigInt> {
    if let Some(integer) = value::to_bigint(value) {
        return Some(integer);
    }
    // An int subclass instance wraps its value as a scalar payload; tagged
    // payloads are not heap BigInts, so `to_bigint` cannot see them directly.
    value::scalar_payload(value).and_then(value::to_bigint)
}

fn raise_zero(numerator: &BigInt) -> i64 {
    exc::raise_with_message(
        ZERO_DIVISION_ERROR,
        &format!("Fraction({numerator}, 0)"),
    )
}

/// Parses an integer literal with Python's underscore rules.
fn parse_int_literal(text: &str) -> Option<BigInt> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let digits = strip_underscores(text)?;
    digits.parse::<BigInt>().ok()
}

fn strip_underscores(text: &str) -> Option<String> {
    if text.is_empty() {
        return Some(String::new());
    }
    let bytes = text.as_bytes();
    if bytes.first() == Some(&b'_') || bytes.last() == Some(&b'_') {
        return None;
    }
    let mut result = String::with_capacity(text.len());
    let mut previous_underscore = false;
    for ch in text.chars() {
        if ch == '_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
        } else {
            previous_underscore = false;
            result.push(ch);
        }
    }
    Some(result)
}

/// Parses `"n/d"`, `"n"` or a decimal/exponent spelling exactly.
fn parse_fraction_string(text: &str) -> Result<Ratio, i64> {
    let body = text.trim();
    let mut rest = body;
    let mut negative = false;
    if let Some(stripped) = rest.strip_prefix(['+', '-']) {
        negative = rest.starts_with('-');
        rest = stripped;
    }
    if rest.is_empty() {
        return Err(invalid_literal(text));
    }
    if let Some(index) = rest.find('/') {
        let numerator_text = rest[..index].trim_end();
        let denominator_text = rest[index + 1..].trim_start();
        if numerator_text.chars().any(char::is_whitespace)
            || denominator_text.chars().any(char::is_whitespace)
            || numerator_text.contains(['.', 'e', 'E', '+', '-'])
            || denominator_text.contains(['.', 'e', 'E', '+', '-'])
        {
            return Err(invalid_literal(text));
        }
        let Some(mut numerator) = parse_int_literal(numerator_text) else {
            return Err(invalid_literal(text));
        };
        let Some(denominator) = parse_int_literal(denominator_text) else {
            return Err(invalid_literal(text));
        };
        if negative {
            numerator = -numerator;
        }
        if denominator.is_zero() {
            return Err(raise_zero(&numerator));
        }
        return reduced(numerator, denominator).ok_or_else(|| invalid_literal(text));
    }
    // Decimal spelling: digits, optional fractional part and exponent.
    let (mantissa_text, exponent_text) = match rest.find(['e', 'E']) {
        Some(index) => (&rest[..index], Some(&rest[index + 1..])),
        None => (rest, None),
    };
    if mantissa_text.is_empty() {
        return Err(invalid_literal(text));
    }
    let (integer_text, fractional_text) = match mantissa_text.split_once('.') {
        Some((integer, fractional)) => (integer, Some(fractional)),
        None => (mantissa_text, None),
    };
    if integer_text.chars().any(char::is_whitespace)
        || fractional_text
            .is_some_and(|fractional| fractional.chars().any(char::is_whitespace))
    {
        return Err(invalid_literal(text));
    }
    if integer_text.is_empty() && fractional_text.is_none_or(str::is_empty) {
        return Err(invalid_literal(text));
    }
    let integer_digits = if integer_text.is_empty() {
        String::new()
    } else {
        match strip_underscores(integer_text) {
            Some(digits) => digits,
            None => return Err(invalid_literal(text)),
        }
    };
    if integer_digits.chars().any(|ch| !ch.is_ascii_digit()) {
        return Err(invalid_literal(text));
    }
    let fractional_digits = match fractional_text {
        Some(fractional) => match strip_underscores(fractional) {
            Some(digits) => digits,
            None => return Err(invalid_literal(text)),
        },
        None => String::new(),
    };
    if fractional_digits
        .chars()
        .any(|ch| !ch.is_ascii_digit())
    {
        return Err(invalid_literal(text));
    }
    if integer_digits.is_empty() && fractional_digits.is_empty() {
        return Err(invalid_literal(text));
    }
    let mut exponent: i64 = 0;
    if let Some(exponent_text) = exponent_text {
        let mut digits = exponent_text;
        let mut exponent_negative = false;
        if let Some(stripped) = digits.strip_prefix(['+', '-']) {
            exponent_negative = digits.starts_with('-');
            digits = stripped;
        }
        if digits.is_empty() || digits.chars().any(|ch| !ch.is_ascii_digit() && ch != '_') {
            return Err(invalid_literal(text));
        }
        let Some(clean) = strip_underscores(digits) else {
            return Err(invalid_literal(text));
        };
        let Some(parsed) = clean.parse::<i64>().ok() else {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                &format!("Invalid literal for Fraction: {text:?}"),
            ));
        };
        exponent = if exponent_negative { -parsed } else { parsed };
    }
    let digits = format!("{integer_digits}{fractional_digits}");
    let Some(mut numerator) = digits.parse::<BigInt>().ok() else {
        return Err(invalid_literal(text));
    };
    if negative {
        numerator = -numerator;
    }
    let scale = fractional_digits.len() as i64;
    let exponent = exponent - scale;
    if exponent >= 0 {
        let Ok(shift) = u32::try_from(exponent) else {
            return Err(overflow_ratio());
        };
        numerator *= pow10(shift);
        Ok(Ratio::new(numerator, BigInt::one()))
    } else {
        let Ok(shift) = u32::try_from(-exponent) else {
            return Err(overflow_ratio());
        };
        reduced(numerator, pow10(shift)).ok_or_else(|| invalid_literal(text))
    }
}

fn invalid_literal(text: &str) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("Invalid literal for Fraction: {text:?}"),
    )
}

fn overflow_ratio() -> i64 {
    exc::raise_with_message(OVERFLOW_ERROR, "integer ratio is too large")
}

// ---------------------------------------------------------------------------
// Operand conversion
// ---------------------------------------------------------------------------

/// Raw stored pair of a `Fraction` (or subclass) instance.
fn fraction_parts(value_arg: i64) -> Option<Ratio> {
    let instance = value::as_instance(value_arg)?;
    if !value::is_subclass_of(instance.class, fraction_class()) {
        return None;
    }
    let numerator = value::instance_attr(value_arg, NUMERATOR_ATTR)?;
    let denominator = value::instance_attr(value_arg, DENOMINATOR_ATTR)?;
    Some(Ratio::new(exact_int(numerator)?, exact_int(denominator)?))
}

/// Reads the exact value of a finite `decimal.Decimal` instance from its
/// native state attributes (the decimal module has no public ratio helper).
fn decimal_ratio(value_arg: i64) -> Option<Result<Ratio, i64>> {
    value::as_instance(value_arg)?;
    let digits = value::instance_attr(value_arg, "_dec_digits")?;
    let digits = value::as_str(digits)?;
    let exponent = value::instance_attr(value_arg, "_dec_exp").and_then(value::as_integer)?;
    let sign_negative = value::instance_attr(value_arg, "_dec_sign")
        .map(value::truthy)
        .unwrap_or(false);
    let special = value::instance_attr(value_arg, "_dec_special")
        .and_then(value::as_integer)
        .unwrap_or(0);
    match special {
        1 | 2 => Some(Err(exc::raise_with_message(
            VALUE_ERROR,
            "cannot convert NaN to integer ratio",
        ))),
        3 => Some(Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "cannot convert Infinity to integer ratio",
        ))),
        _ => {
            let Some(mut coefficient) = digits.parse::<BigInt>().ok() else {
                return Some(Err(exc::raise_with_message(
                    VALUE_ERROR,
                    "cannot convert NaN to integer ratio",
                )));
            };
            if sign_negative {
                coefficient = -coefficient;
            }
            let Ok(exponent) = i32::try_from(exponent) else {
                return Some(Err(overflow_ratio()));
            };
            if exponent >= 0 {
                coefficient *= pow10(exponent as u32);
                Some(Ok(Ratio::new(coefficient, BigInt::one())))
            } else {
                Some(
                    reduced(coefficient, pow10(exponent.unsigned_abs()))
                        .ok_or_else(overflow_ratio),
                )
            }
        }
    }
}

/// Probes a method/attribute on a value; a missing attribute clears the
/// `AttributeError` the probe raised and reports absence.
fn probe_attr(object: i64, name: &str) -> Option<i64> {
    let attribute = crate::core::methods::getattr(object, name.as_ptr(), name.len());
    if exc::pending() {
        exc::clear();
        None
    } else {
        Some(attribute)
    }
}

/// Converts any supported operand to an exact ratio, silently (`None` when
/// unsupported). Pending exceptions are left untouched; probing clears its
/// own `AttributeError`s.
fn ratio_operand(value_arg: i64) -> Option<Ratio> {
    if value::as_instance(value_arg).is_some() {
        if let Some(parts) = fraction_parts(value_arg) {
            return Some(parts);
        }
        if let Some(decimal) = decimal_ratio(value_arg) {
            return match decimal {
                Ok(ratio) => Some(ratio),
                Err(_) => {
                    // Numeric operators treat NaN/infinity Decimals as an
                    // unsupported operand; the constructor paths check the
                    // Decimal protocol before calling here, so their errors
                    // are not swallowed.
                    exc::clear();
                    None
                }
            };
        }
    }
    if let Some(integer) = exact_int(value_arg) {
        return Some(Ratio::new(integer, BigInt::one()));
    }
    if let Some(float) = value::as_float(value_arg) {
        if let Some(ratio) = float_ratio(float) {
            return Some(ratio);
        }
        return None;
    }
    // User Rational-style objects: prefer `numerator`/`denominator`, then an
    // `as_integer_ratio()` method (CPython's constructor order).
    if value::as_instance(value_arg).is_some() {
        if let (Some(numerator), Some(denominator)) = (
            probe_attr(value_arg, "numerator"),
            probe_attr(value_arg, "denominator"),
        ) {
            if let (Some(numerator), Some(denominator)) =
                (exact_int(numerator), exact_int(denominator))
            {
                return reduced(numerator, denominator);
            }
        }
        if probe_attr(value_arg, "as_integer_ratio").is_some() {
            let attribute = crate::core::methods::getattr(
                value_arg,
                b"as_integer_ratio".as_ptr(),
                "as_integer_ratio".len(),
            );
            if exc::pending() {
                return None;
            }
            let pair = builtins::call(attribute, 0, std::ptr::null());
            if exc::pending() {
                return None;
            }
            let Some(items) = value::as_tuple(pair) else {
                // CPython unpacks the result; a non-iterable raises TypeError.
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "cannot unpack non-iterable {} object",
                        value::type_name(pair)
                    ),
                );
                return None;
            };
            if items.len() != 2 {
                exc::raise_with_message(
                    VALUE_ERROR,
                    &match items.len() {
                        0 => "not enough values to unpack (expected 2, got 0)".to_string(),
                        1 => "not enough values to unpack (expected 2, got 1)".to_string(),
                        count => format!("too many values to unpack (expected 2, got {count})"),
                    },
                );
                return None;
            }
            let numerator = exact_int(items[0]);
            let denominator = exact_int(items[1]);
            match (numerator, denominator) {
                (Some(numerator), Some(denominator)) => return reduced(numerator, denominator),
                _ => {
                    exc::raise_with_message(
                        TYPE_ERROR,
                        "as_integer_ratio() must return a pair of integers",
                    );
                    return None;
                }
            }
        }
    }
    None
}

/// Constructor operand: strings are parsed, everything else goes through the
/// ratio protocols.
fn constructor_operand(value_arg: i64) -> Result<Ratio, i64> {
    if let Some(text) = value::as_str(value_arg) {
        return parse_fraction_string(text);
    }
    if let Some(decimal) = decimal_ratio(value_arg) {
        return decimal;
    }
    if value::as_instance(value_arg).is_none() {
        if let Some(float) = value::as_float(value_arg) {
            if float.is_nan() {
                return Err(exc::raise_with_message(
                    VALUE_ERROR,
                    "cannot convert NaN to integer ratio",
                ));
            }
            if float.is_infinite() {
                return Err(exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "cannot convert Infinity to integer ratio",
                ));
            }
        }
    }
    if let Some(ratio) = ratio_operand(value_arg) {
        return Ok(ratio);
    }
    if exc::pending() {
        return Err(NONE);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        "argument should be a string or a Rational instance or have the as_integer_ratio() method",
    ))
}

/// Operand accepted by the two-argument form: CPython requires both values to
/// be `numbers.Rational` (ints, Fractions and Rational-style objects), so an
/// object that only has `as_integer_ratio()` is rejected here.
fn rational_operand(value_arg: i64) -> Option<Ratio> {
    if let Some(parts) = fraction_parts(value_arg) {
        return Some(parts);
    }
    if let Some(integer) = exact_int(value_arg) {
        return Some(Ratio::new(integer, BigInt::one()));
    }
    if value::as_instance(value_arg).is_some() {
        if let (Some(numerator), Some(denominator)) = (
            probe_attr(value_arg, "numerator"),
            probe_attr(value_arg, "denominator"),
        ) {
            if let (Some(numerator), Some(denominator)) =
                (exact_int(numerator), exact_int(denominator))
            {
                return reduced(numerator, denominator);
            }
        }
    }
    None
}

fn two_argument_operand(value_arg: i64) -> Result<Ratio, i64> {
    if let Some(ratio) = rational_operand(value_arg) {
        return Ok(ratio);
    }
    if exc::pending() {
        return Err(NONE);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        "both arguments should be Rational instances",
    ))
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

/// Stores a ratio in a fresh instance of `class`.
fn store_ratio(class: i64, ratio: Ratio) -> i64 {
    let instance = value::instance_new(class);
    let instance_roots = crate::heap::root_values(std::slice::from_ref(&instance));
    write_ratio(instance, ratio);
    crate::heap::release_roots(instance_roots);
    instance
}

/// Writes the exact value onto an existing instance. The caller keeps the
/// instance rooted while the Python integers and the float payload allocate.
fn write_ratio(instance: i64, ratio: Ratio) {
    let numerator = value::bigint_new(ratio.numerator.clone());
    let denominator = value::bigint_new(ratio.denominator.clone());
    let payload = value::float_new(ratio_to_f64(&ratio));
    let roots = crate::heap::root_values(&[numerator, denominator, payload]);
    value::instance_setattr(instance, NUMERATOR_ATTR.to_string(), numerator);
    value::instance_setattr(instance, DENOMINATOR_ATTR.to_string(), denominator);
    value::instance_set_scalar_payload(instance, payload);
    crate::heap::release_roots(roots);
}

/// `Fraction(...)` module call (the class call path goes through
/// `Fraction.__init__`).
fn construct_from_args(class: i64, args: &[i64]) -> i64 {
    let numerator_arg = args.first().copied().unwrap_or(NONE);
    let denominator_arg = args.get(1).copied().unwrap_or(NONE);
    match build_ratio(numerator_arg, denominator_arg) {
        Ok(ratio) => store_ratio(class, ratio),
        Err(error) => error,
    }
}

fn build_ratio(numerator_arg: i64, denominator_arg: i64) -> Result<Ratio, i64> {
    if denominator_arg == NONE {
        if numerator_arg == NONE {
            return Ok(Ratio::new(BigInt::zero(), BigInt::one()));
        }
        let ratio = constructor_operand(numerator_arg)?;
        if ratio.denominator.is_zero() {
            return Err(raise_zero(&ratio.numerator));
        }
        return Ok(ratio);
    }
    let numerator = if numerator_arg == NONE {
        // Keyword-only denominator leaves the omitted numerator at its
        // default (`Fraction(denominator=2)`).
        Ratio::new(BigInt::zero(), BigInt::one())
    } else {
        two_argument_operand(numerator_arg)?
    };
    let denominator = two_argument_operand(denominator_arg)?;
    let combined_numerator = &numerator.numerator * &denominator.denominator;
    let combined_denominator = &numerator.denominator * &denominator.numerator;
    if combined_denominator.is_zero() {
        return Err(exc::raise_with_message(
            ZERO_DIVISION_ERROR,
            &format!("Fraction({}, 0)", value::to_string(numerator_arg)),
        ));
    }
    reduced(combined_numerator, combined_denominator)
        .ok_or_else(|| exc::raise_with_message(ZERO_DIVISION_ERROR, "Fraction denominator is zero"))
}

fn fraction_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Fraction.__init__() missing self");
    };
    // Fractions are immutable: a second `__init__` call is a no-op, matching
    // CPython (all construction happens in `__new__`).
    if value::instance_attr(instance, NUMERATOR_ATTR).is_some() {
        return NONE;
    }
    let numerator_arg = args.get(1).copied().unwrap_or(NONE);
    let denominator_arg = args.get(2).copied().unwrap_or(NONE);
    match build_ratio(numerator_arg, denominator_arg) {
        Ok(ratio) => {
            let roots = crate::heap::root_values(std::slice::from_ref(&instance));
            write_ratio(instance, ratio);
            crate::heap::release_roots(roots);
            NONE
        }
        Err(error) => error,
    }
}

fn class_of(instance: i64) -> i64 {
    value::instance_class_value(instance).unwrap_or_else(fraction_class)
}

fn fraction_of(instance: i64) -> Option<Ratio> {
    fraction_parts(instance)
}

/// Operand accepted by the forward arithmetic methods. CPython's
/// `_operator_fallbacks` handles only `int` and `Fraction` here; every other
/// type is left to its own reflected method (floats and complex are handled
/// before this point).
fn forward_operand(value_arg: i64) -> Option<Ratio> {
    if let Some(parts) = fraction_parts(value_arg) {
        return Some(parts);
    }
    exact_int(value_arg).map(|integer| Ratio::new(integer, BigInt::one()))
}

// ---------------------------------------------------------------------------
// Display and conversions
// ---------------------------------------------------------------------------

fn repr(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let Some(ratio) = fraction_of(instance) else {
        return value::str_alloc("Fraction".to_string());
    };
    let class_name = value::class_display_name(class_of(instance)).unwrap_or("Fraction");
    value::str_alloc(format!(
        "{class_name}({}, {})",
        ratio.numerator, ratio.denominator
    ))
}

fn to_str(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::str_alloc(String::new());
    };
    if ratio.denominator.is_one() {
        value::str_alloc(ratio.numerator.to_string())
    } else {
        value::str_alloc(format!("{}/{}", ratio.numerator, ratio.denominator))
    }
}

fn format(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let spec = args.get(1).copied().unwrap_or(NONE);
    let Some(spec_text) = value::as_str(spec) else {
        return exc::raise_with_message(TYPE_ERROR, "format() argument 2 must be str");
    };
    if spec_text.is_empty() {
        return to_str(&[instance]);
    }
    // Delegate non-empty presentation types to the float formatter over the
    // stored quotient; this covers `:.3f`, `:e`, `:%`, and so on.
    let payload = if let Some(payload) = value::scalar_payload(instance) {
        payload
    } else {
        let quotient = fraction_of(instance)
            .map(|ratio| ratio_to_f64(&ratio))
            .unwrap_or(0.0);
        value::float_new(quotient)
    };
    builtins::format_builtin(payload, spec, 0)
}

fn eq(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if let Some(right) = fraction_parts(other) {
        return value::bool_value(
            left.numerator == right.numerator && left.denominator == right.denominator,
        );
    }
    if let Some(integer) = exact_int(other) {
        return value::bool_value(left.numerator == integer && left.denominator.is_one());
    }
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            if !float.is_finite() {
                return value::bool_value(0.0 == float);
            }
            if let Some(right) = float_ratio(float) {
                return value::bool_value(
                    left.numerator * &right.denominator
                        == right.numerator * &left.denominator,
                );
            }
            return value::bool_value(false);
        }
    }
    value::NOT_IMPLEMENTED
}

#[derive(Clone, Copy)]
enum Ordering {
    Lt,
    Le,
    Gt,
    Ge,
}

fn ordering(args: &[i64], ordering: Ordering) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    let right = if let Some(right) = fraction_parts(other) {
        right
    } else if let Some(integer) = exact_int(other) {
        Ratio::new(integer, BigInt::one())
    } else if value::as_instance(other).is_none() {
        match value::as_float(other) {
            Some(float) if !float.is_finite() => {
                let zero = 0.0;
                let result = match ordering {
                    Ordering::Lt => zero < float,
                    Ordering::Le => zero <= float,
                    Ordering::Gt => zero > float,
                    Ordering::Ge => zero >= float,
                };
                return value::bool_value(result);
            }
            Some(float) => match float_ratio(float) {
                Some(ratio) => ratio,
                None => return value::NOT_IMPLEMENTED,
            },
            None => return value::NOT_IMPLEMENTED,
        }
    } else {
        return value::NOT_IMPLEMENTED;
    };
    let lhs = &left.numerator * &right.denominator;
    let rhs = &left.denominator * &right.numerator;
    value::bool_value(match ordering {
        Ordering::Lt => lhs < rhs,
        Ordering::Le => lhs <= rhs,
        Ordering::Gt => lhs > rhs,
        Ordering::Ge => lhs >= rhs,
    })
}

fn hash(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let quotient = fraction_of(instance)
        .map(|ratio| ratio_to_f64(&ratio))
        .unwrap_or(0.0);
    // Equal Fraction/float values must hash identically; the float quotient
    // is the exact value whenever a float can be equal to this Fraction.
    builtins::hash(value::float_new(quotient))
}

fn bool_value(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::FALSE;
    };
    value::bool_value(!ratio.numerator.is_zero())
}

fn to_float(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::float_new(0.0);
    };
    value::float_new(ratio_to_f64(&ratio))
}

#[derive(Clone, Copy)]
enum Truncation {
    Trunc,
    Floor,
    Ceil,
}

fn to_int(args: &[i64], truncation: Truncation) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::encode_int(0).unwrap_or(NONE);
    };
    let quotient = match truncation {
        Truncation::Trunc => &ratio.numerator / &ratio.denominator,
        Truncation::Floor => floor_div(&ratio.numerator, &ratio.denominator),
        Truncation::Ceil => {
            let floored = floor_div(&ratio.numerator, &ratio.denominator);
            if (&ratio.numerator % &ratio.denominator).is_zero() {
                floored
            } else {
                floored + 1
            }
        }
    };
    value::bigint_new(quotient)
}

fn to_complex(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return builtins::build_complex(0.0, 0.0);
    };
    builtins::build_complex(ratio_to_f64(&ratio), 0.0)
}

fn round(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let Some(ratio) = fraction_of(instance) else {
        return NONE;
    };
    let ndigits = args.get(1).copied().unwrap_or(NONE);
    if ndigits == NONE {
        return value::bigint_new(round_half_even(&ratio.numerator, &ratio.denominator));
    }
    let Some(ndigits) = value::as_integer(ndigits) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "round() argument 2 must be an integer",
        );
    };
    if ndigits >= 0 {
        let shift = pow10(ndigits.min(i64::from(u32::MAX)) as u32);
        let scaled_numerator = &ratio.numerator * &shift;
        let rounded = round_half_even(&scaled_numerator, &ratio.denominator);
        return match reduced(rounded, shift) {
            Some(ratio) => store_ratio(fraction_class(), ratio),
            None => NONE,
        };
    }
    let Some(shift) = ndigits.checked_neg().and_then(|n| u32::try_from(n).ok()) else {
        return value::encode_int(0).unwrap_or(NONE);
    };
    let shift = pow10(shift);
    let quotient = round_half_even(&ratio.numerator, &(&ratio.denominator * &shift));
    value::bigint_new(quotient * shift)
}

/// Python's round-half-to-even on an exact integer ratio.
fn round_half_even(numerator: &BigInt, denominator: &BigInt) -> BigInt {
    let (numerator, denominator) = if denominator.sign() == Sign::Minus {
        (-numerator.clone(), -denominator.clone())
    } else {
        (numerator.clone(), denominator.clone())
    };
    let quotient = floor_div(&numerator, &denominator);
    let remainder = &numerator - &quotient * &denominator;
    let twice = remainder * BigInt::from(2);
    match twice.cmp(&denominator) {
        std::cmp::Ordering::Less => quotient,
        std::cmp::Ordering::Greater => quotient + 1,
        std::cmp::Ordering::Equal => {
            if (&quotient % BigInt::from(2)).is_zero() {
                quotient
            } else {
                quotient + 1
            }
        }
    }
}

fn numerator_property(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    fraction_of(instance)
        .map(|ratio| value::bigint_new(ratio.numerator))
        .unwrap_or(NONE)
}

fn denominator_property(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    fraction_of(instance)
        .map(|ratio| value::bigint_new(ratio.denominator))
        .unwrap_or(NONE)
}

fn is_integer(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::FALSE;
    };
    value::bool_value(ratio.denominator.is_one())
}

fn as_integer_ratio(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::tuple_new(Vec::new());
    };
    let numerator = value::bigint_new(ratio.numerator);
    let denominator = value::bigint_new(ratio.denominator);
    let roots = crate::heap::root_values(&[numerator, denominator]);
    let tuple = value::tuple_new(vec![numerator, denominator]);
    crate::heap::release_roots(roots);
    tuple
}

fn unary_self(args: &[i64]) -> i64 {
    args.first().copied().unwrap_or(NONE)
}

fn negate(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::NOT_IMPLEMENTED;
    };
    store_ratio(fraction_class(), Ratio::new(-ratio.numerator, ratio.denominator))
}

fn absolute(args: &[i64]) -> i64 {
    let Some(ratio) = args.first().copied().and_then(fraction_of) else {
        return value::NOT_IMPLEMENTED;
    };
    store_ratio(
        fraction_class(),
        Ratio::new(ratio.numerator.abs(), ratio.denominator),
    )
}

// ---------------------------------------------------------------------------
// Arithmetic
// ---------------------------------------------------------------------------

fn add_sub(args: &[i64], subtract: bool, reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            let left = ratio_to_f64(&left);
            let result = if reflected {
                if subtract {
                    float - left
                } else {
                    float + left
                }
            } else if subtract {
                left - float
            } else {
                left + float
            };
            return value::float_new(result);
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (first, second) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    let numerator = if subtract {
        &first.numerator * &second.denominator - &second.numerator * &first.denominator
    } else {
        &first.numerator * &second.denominator + &second.numerator * &first.denominator
    };
    let denominator = &first.denominator * &second.denominator;
    match reduced(numerator, denominator) {
        Some(ratio) => store_ratio(fraction_class(), ratio),
        None => NONE,
    }
}

fn mul(args: &[i64], reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            return value::float_new(ratio_to_f64(&left) * float);
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (first, second) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    match reduced(
        &first.numerator * &second.numerator,
        &first.denominator * &second.denominator,
    ) {
        Some(ratio) => store_ratio(fraction_class(), ratio),
        None => NONE,
    }
}

fn truediv(args: &[i64], reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            let left = ratio_to_f64(&left);
            let (dividend, divisor) = if reflected {
                (float, left)
            } else {
                (left, float)
            };
            if divisor == 0.0 {
                return exc::raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
            }
            return value::float_new(dividend / divisor);
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (first, second) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    if second.numerator.is_zero() {
        return raise_zero(&first.numerator);
    }
    match reduced(
        &first.numerator * &second.denominator,
        &first.denominator * &second.numerator,
    ) {
        Some(ratio) => store_ratio(fraction_class(), ratio),
        None => NONE,
    }
}

fn floordiv(args: &[i64], reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            let left = ratio_to_f64(&left);
            let (dividend, divisor) = if reflected {
                (float, left)
            } else {
                (left, float)
            };
            if divisor == 0.0 {
                return exc::raise_with_message(ZERO_DIVISION_ERROR, "float floor division by zero");
            }
            return value::float_new((dividend / divisor).floor());
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (first, second) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    if second.numerator.is_zero() {
        return exc::raise_with_message(
            ZERO_DIVISION_ERROR,
            "Fraction division by zero",
        );
    }
    let quotient = floor_div(
        &(&first.numerator * &second.denominator),
        &(&first.denominator * &second.numerator),
    );
    store_ratio(fraction_class(), Ratio::new(quotient, BigInt::one()))
}

fn modulo(args: &[i64], reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            let left = ratio_to_f64(&left);
            let (dividend, divisor) = if reflected {
                (float, left)
            } else {
                (left, float)
            };
            if divisor == 0.0 {
                return exc::raise_with_message(ZERO_DIVISION_ERROR, "float modulo");
            }
            let quotient = (dividend / divisor).floor();
            return value::float_new(dividend - quotient * divisor);
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (first, second) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    if second.numerator.is_zero() {
        return exc::raise_with_message(ZERO_DIVISION_ERROR, "Fraction modulo by zero");
    }
    let quotient = floor_div(
        &(&first.numerator * &second.denominator),
        &(&first.denominator * &second.numerator),
    );
    // remainder = first - quotient * second
    let numerator = &first.numerator * &second.denominator
        - &quotient * &second.numerator * &first.denominator;
    let denominator = &first.denominator * &second.denominator;
    match reduced(numerator, denominator) {
        Some(ratio) => store_ratio(fraction_class(), ratio),
        None => NONE,
    }
}

fn pow(args: &[i64], reflected: bool) -> i64 {
    let Some(instance) = args.first().copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(other) = args.get(1).copied() else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(left) = fraction_of(instance) else {
        return value::NOT_IMPLEMENTED;
    };
    if value::as_instance(other).is_none() {
        if let Some(float) = value::as_float(other) {
            let left = ratio_to_f64(&left);
            let result = if reflected {
                float.powf(left)
            } else {
                left.powf(float)
            };
            return value::float_new(result);
        }
    }
    let right = if reflected {
        ratio_operand(other)
    } else {
        forward_operand(other)
    };
    let Some(right) = right else {
        return value::NOT_IMPLEMENTED;
    };
    let (base, exponent) = if reflected {
        (right, left)
    } else {
        (left, right)
    };
    if !exponent.denominator.is_one() {
        // A fractional exponent produces a float, matching CPython.
        return value::float_new(ratio_to_f64(&base).powf(ratio_to_f64(&exponent)));
    }
    let Ok(exponent) = exponent.numerator.to_string().parse::<i64>() else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Fraction exponent is too large");
    };
    let Ok(magnitude) = u32::try_from(exponent.unsigned_abs()) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Fraction exponent is too large");
    };
    let numerator = pow_bigint(&base.numerator, magnitude);
    let denominator = pow_bigint(&base.denominator, magnitude);
    let ratio = if exponent >= 0 {
        Ratio::new(numerator, denominator)
    } else {
        if numerator.is_zero() {
            return raise_zero(&base.numerator);
        }
        Ratio::new(denominator, numerator)
    };
    match reduced(ratio.numerator, ratio.denominator) {
        Some(ratio) => store_ratio(fraction_class(), ratio),
        None => NONE,
    }
}

fn pow_bigint(base: &BigInt, exponent: u32) -> BigInt {
    let mut result = BigInt::one();
    let mut factor = base.clone();
    let mut exponent = exponent;
    while exponent > 0 {
        if exponent & 1 == 1 {
            result *= &factor;
        }
        exponent >>= 1;
        if exponent > 0 {
            factor = &factor * &factor;
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Other methods
// ---------------------------------------------------------------------------

fn getter_class(args: &[i64]) -> i64 {
    args.first()
        .copied()
        .filter(|&class| value::as_class(class).is_some())
        .unwrap_or_else(fraction_class)
}

fn from_float(args: &[i64]) -> i64 {
    let class = getter_class(args);
    let Some(value_arg) = args.get(1).copied() else {
        return NONE;
    };
    if let Some(integer) = exact_int(value_arg) {
        return store_ratio(
            class,
            Ratio::new(integer, BigInt::one()),
        );
    }
    let Some(float) = value::as_float(value_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}.from_float() only takes floats, not {} ({})",
                value::class_display_name(class).unwrap_or("Fraction"),
                value::repr(value_arg),
                value::type_name(value_arg)
            ),
        );
    };
    if float.is_nan() {
        return exc::raise_with_message(VALUE_ERROR, "cannot convert NaN to integer ratio");
    }
    if float.is_infinite() {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "cannot convert Infinity to integer ratio",
        );
    }
    match float_ratio(float) {
        Some(ratio) => store_ratio(class, ratio),
        None => NONE,
    }
}

fn from_decimal(args: &[i64]) -> i64 {
    let class = getter_class(args);
    let Some(value_arg) = args.get(1).copied() else {
        return NONE;
    };
    if let Some(integer) = exact_int(value_arg) {
        return store_ratio(
            class,
            Ratio::new(integer, BigInt::one()),
        );
    }
    if let Some(decimal) = decimal_ratio(value_arg) {
        return match decimal {
            Ok(ratio) => store_ratio(class, ratio),
            Err(error) => error,
        };
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{}.from_decimal() only takes Decimals, not {} ({})",
            value::class_display_name(class).unwrap_or("Fraction"),
            value::repr(value_arg),
            value::type_name(value_arg)
        ),
    )
}

fn from_number(args: &[i64]) -> i64 {
    let class = getter_class(args);
    let Some(value_arg) = args.get(1).copied() else {
        return NONE;
    };
    if let Some(decimal) = decimal_ratio(value_arg) {
        return match decimal {
            Ok(ratio) => store_ratio(class, ratio),
            Err(error) => error,
        };
    }
    if let Some(ratio) = ratio_operand(value_arg) {
        return store_ratio(class, ratio);
    }
    if let Some(float) = value::as_float(value_arg) {
        if float.is_nan() {
            return exc::raise_with_message(VALUE_ERROR, "cannot convert NaN to integer ratio");
        }
        if float.is_infinite() {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "cannot convert Infinity to integer ratio",
            );
        }
    }
    exc::raise_with_message(
        TYPE_ERROR,
        "argument should be a Rational instance or have the as_integer_ratio() method",
    )
}

fn reduce(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let Some(ratio) = fraction_of(instance) else {
        return NONE;
    };
    let numerator = value::bigint_new(ratio.numerator);
    let denominator = value::bigint_new(ratio.denominator);
    let roots = crate::heap::root_values(&[numerator, denominator]);
    let pair = value::tuple_new(vec![numerator, denominator]);
    let pair_roots = crate::heap::root_values(std::slice::from_ref(&pair));
    let reduced = value::tuple_new(vec![class_of(instance), pair]);
    crate::heap::release_roots(pair_roots);
    crate::heap::release_roots(roots);
    reduced
}

fn copy(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let Some(ratio) = fraction_of(instance) else {
        return NONE;
    };
    let class = class_of(instance);
    if class == fraction_class() {
        return instance;
    }
    store_ratio(class, ratio)
}

fn limit_denominator(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return NONE;
    };
    let Some(fraction) = fraction_of(instance) else {
        return NONE;
    };
    let max = args
        .get(1)
        .copied()
        .filter(|&arg| arg != NONE)
        .and_then(value::as_integer)
        .unwrap_or(DEFAULT_MAX_DENOMINATOR);
    if max < 1 {
        return exc::raise_with_message(
            VALUE_ERROR,
            "max_denominator should be at least 1",
        );
    }
    let max = BigInt::from(max);
    if fraction.denominator <= max {
        return store_ratio(fraction_class(), fraction);
    }
    let mut p0 = BigInt::zero();
    let mut q0 = BigInt::one();
    let mut p1 = BigInt::one();
    let mut q1 = BigInt::zero();
    let mut n = fraction.numerator.clone();
    let mut d = fraction.denominator.clone();
    loop {
        let a = floor_div(&n, &d);
        let q2 = &q0 + &a * &q1;
        if q2 > max {
            break;
        }
        let new_p = &p0 + &a * &p1;
        p0 = std::mem::replace(&mut p1, new_p);
        q0 = std::mem::replace(&mut q1, q2);
        let new_n = d.clone();
        let new_d = &n - &a * &d;
        n = new_n;
        d = new_d;
    }
    let k = (&max - &q0) / &q1;
    let candidate_denominator = &q0 + &k * &q1;
    let lhs = &d * &candidate_denominator * BigInt::from(2);
    if lhs <= fraction.denominator {
        store_ratio(fraction_class(), Ratio::new(p1, q1))
    } else {
        store_ratio(
            fraction_class(),
            Ratio::new(&p0 + &k * &p1, candidate_denominator),
        )
    }
}

>>>>>>> main
#[cfg(test)]
mod class_value_tests {
    use super::*;
    use crate::value::{encode_int, str_alloc};

    fn int(value: i64) -> i64 {
        encode_int(value).expect("small integer")
    }

    fn class_value() -> i64 {
        getattr("Fraction").expect("fractions.Fraction is exposed")
    }

    #[test]
    fn fraction_is_a_class_value() {
        exc::init();
        let class = class_value();
        assert!(value::as_class(class).is_some());
        assert_eq!(value::class_display_name(class), Some("Fraction"));
        assert!(!exc::pending());
    }

    #[test]
    fn construction_still_accepts_the_documented_forms() {
        exc::init();
        let class = class_value();
        let half = construct_from_args(class, &[int(1), int(2)]);
        assert_eq!(value::as_float(half), Some(0.5));
        let quarter = construct_from_args(class, &[str_alloc("1/4".to_string())]);
        assert_eq!(value::as_float(quarter), Some(0.25));
        let whole = construct_from_args(class, &[value::float_new(2.0)]);
        assert_eq!(value::as_float(whole), Some(2.0));
        assert!(!exc::pending());
    }

    #[test]
    fn instances_keep_subclass_identity_and_arithmetic_is_exact() {
        exc::init();
        let base = class_value();
        let subclass = value::class_new("DummyFraction".to_string(), base, Vec::new());
        let denominator = int(2);
        let numerator = int(1);
        let args = [numerator, denominator];
        let created = builtins::call(subclass, args.len(), args.as_ptr());
        assert_eq!(value::instance_class_value(created), Some(subclass));
        assert_eq!(builtins::isinstance(created, subclass), value::TRUE);

        let left = construct_from_args(base, &[int(1), int(2)]);
        let right = construct_from_args(base, &[int(1), int(3)]);
        let sum = crate::core::ops::binop(crate::core::ops::OP_ADD, left, right);
        let expected = construct_from_args(base, &[int(5), int(6)]);
        assert_eq!(
            crate::core::ops::binop(crate::core::ops::OP_EQ, sum, expected),
            value::TRUE
        );
        assert!(!exc::pending());
    }

    #[test]
    fn mixed_float_arithmetic_returns_a_float() {
        exc::init();
        let half = construct_from_args(class_value(), &[int(1), int(2)]);
        let sum = crate::core::ops::binop(
            crate::core::ops::OP_ADD,
            half,
            value::float_new(0.5),
        );
        assert_eq!(value::as_float(sum), Some(1.0));
        assert!(value::as_instance(sum).is_none());
        assert!(!exc::pending());
    }

    #[test]
    fn properties_conversions_and_repr() {
        exc::init();
        let class = class_value();
        let fraction = construct_from_args(class, &[int(4), int(6)]);
        assert_eq!(
            value::to_string(numerator_property(&[fraction])),
            "2".to_string()
        );
        assert_eq!(
            value::to_string(denominator_property(&[fraction])),
            "3".to_string()
        );
        assert_eq!(value::to_string(repr(&[fraction])), "Fraction(2, 3)");
        assert_eq!(value::to_string(to_str(&[fraction])), "2/3");
        assert_eq!(value::as_integer(to_int(&[fraction], Truncation::Trunc)), Some(0));
        assert_eq!(is_integer(&[fraction]), value::FALSE);
        assert!(!exc::pending());
    }
}

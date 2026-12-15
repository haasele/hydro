//! `math`: the native mathematical functions and constants.

use super::ModuleDef;
use super::*;

// `x * 2**exponent`, rounded once by the C library so subnormal results are
// preserved (`2f64.powi(-1074)` underflows to zero before multiplying).
#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "ldexp"]
    fn c_ldexp(x: f64, exponent: i32) -> f64;
}

fn ldexp_value(x: f64, exponent: i32) -> f64 {
    #[cfg(unix)]
    {
        // SAFETY: `ldexp` is a pure libm function with no preconditions.
        unsafe { c_ldexp(x, exponent) }
    }
    #[cfg(not(unix))]
    {
        if exponent > 1023 {
            if x == 0.0 {
                x
            } else {
                x * f64::INFINITY
            }
        } else if exponent < -1022 {
            x * 2f64.powi(-1022) * 2f64.powi(exponent + 1022)
        } else {
            x * 2f64.powi(exponent)
        }
    }
}

fn domain_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "math domain error")
}

fn range_error() -> i64 {
    exc::raise_with_message(OVERFLOW_ERROR, "math range error")
}

/// Numeric view for the classification predicates (`isfinite`, `isnan`,
/// `isinf`, `isclose`). CPython converts every argument through `float`, so
/// integers are accepted (including `BigInt`s that fit a `float`) and a
/// `BigInt` outside the `float` range raises `OverflowError` instead of
/// silently becoming an infinity.
fn classification_number(v: i64) -> Result<f64, i64> {
    if let Some(n) = value::as_bigint(v) {
        return match value::bigint_to_f64(n) {
            Some(f) => Ok(f),
            None => Err(exc::raise_with_message(
                OVERFLOW_ERROR,
                "int too large to convert to float",
            )),
        };
    }
    number(v)
}

/// `math.isclose` on already-converted doubles: exact equality short-circuits
/// (so equal infinities are close), infinities are otherwise never close, and
/// the remaining values use the weaker of the two tolerances. A negative
/// tolerance raises `ValueError` before any comparison, as CPython does.
fn math_isclose(a: f64, b: f64, rel_tol: f64, abs_tol: f64) -> i64 {
    if rel_tol < 0.0 || abs_tol < 0.0 {
        return exc::raise_with_message(VALUE_ERROR, "tolerances must be non-negative");
    }
    if a == b {
        return value::bool_value(true);
    }
    if a.is_infinite() || b.is_infinite() {
        return value::bool_value(false);
    }
    let diff = (b - a).abs();
    value::bool_value(diff <= (rel_tol * b).abs() || diff <= (rel_tol * a).abs() || diff <= abs_tol)
}

/// Exact floor square root by Newton's method. `x` starts at a power of two
/// above `sqrt(n)` and strictly decreases until the fixed point is the floor.
fn isqrt_bigint(n: &BigInt) -> BigInt {
    if n.is_zero() {
        return BigInt::zero();
    }
    let bits = n.bits();
    let mut x = BigInt::one() << bits.div_ceil(2) as usize;
    loop {
        let next = (&x + n / &x) >> 1usize;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Natural logarithm of a positive arbitrary-precision integer.
///
/// Converting a 10**10000 magnitude to `f64` overflows, but `math.log` must
/// still answer. The top 53 bits plus the exponent give a double with a
/// relative error far below `test_long`'s `assertAlmostEqual` tolerance.
fn bigint_ln(n: &BigInt) -> f64 {
    let bits = n.bits();
    let shift = bits.saturating_sub(53) as usize;
    let top = n >> shift;
    let top = value::bigint_to_f64(&top).unwrap_or(1.0);
    top.ln() + (shift as f64) * std::f64::consts::LN_2
}

fn math_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "sqrt" => match number(args[0]) {
            Ok(x) if x < 0.0 => exc::raise_with_message(
                VALUE_ERROR,
                &format!("expected a nonnegative input, got {x:?}"),
            ),
            Ok(x) => value::float_new(x.sqrt()),
            Err(err) => err,
        },
        // `hypot(*coordinates)`: the Euclidean norm. Each argument is scaled
        // through `f64::hypot`, so large intermediates never overflow; an
        // infinity wins over a NaN exactly as in C's `hypot`.
        "hypot" => {
            let mut norm = 0.0_f64;
            for arg in args {
                match number(*arg) {
                    Ok(x) => norm = norm.hypot(x),
                    Err(err) => return err,
                }
            }
            value::float_new(norm)
        }
        "sin" | "cos" | "tan" => match number(args[0]) {
            // CPython rejects infinite inputs for the trigonometric family.
            Ok(x) if x.is_infinite() => domain_error(),
            Ok(x) => {
                let result = match function {
                    "sin" => x.sin(),
                    "cos" => x.cos(),
                    _ => x.tan(),
                };
                value::float_new(result)
            }
            Err(err) => err,
        },
        "cbrt" => match number(args[0]) {
            Ok(x) => value::float_new(x.cbrt()),
            Err(err) => err,
        },
        "cosh" => match number(args[0]) {
            Ok(x) => value::float_new(x.cosh()),
            Err(err) => err,
        },
        "sinh" => match number(args[0]) {
            Ok(x) => value::float_new(x.sinh()),
            Err(err) => err,
        },
        "tanh" => match number(args[0]) {
            Ok(x) => value::float_new(x.tanh()),
            Err(err) => err,
        },
        "expm1" => match number(args[0]) {
            Ok(x) => value::float_new(x.exp_m1()),
            Err(err) => err,
        },
        "log1p" => match number(args[0]) {
            Ok(x) => value::float_new(x.ln_1p()),
            Err(err) => err,
        },
        "erf" => match number(args[0]) {
            Ok(x) => value::float_new(libm::erf(x)),
            Err(err) => err,
        },
        "erfc" => match number(args[0]) {
            Ok(x) => value::float_new(libm::erfc(x)),
            Err(err) => err,
        },
        "gamma" => match number(args[0]) {
            Ok(x) => value::float_new(libm::tgamma(x)),
            Err(err) => err,
        },
        "lgamma" => match number(args[0]) {
            Ok(x) => value::float_new(libm::lgamma(x)),
            Err(err) => err,
        },
        "fmod" => match (number(args[0]), number(args[1])) {
            (Ok(x), Ok(y)) => value::float_new(libm::fmod(x, y)),
            (Err(err), _) | (_, Err(err)) => err,
        },
        "remainder" => match (number(args[0]), number(args[1])) {
            (Ok(x), Ok(y)) => value::float_new(libm::remainder(x, y)),
            (Err(err), _) | (_, Err(err)) => err,
        },
        "fma" => match (number(args[0]), number(args[1]), number(args[2])) {
            (Ok(x), Ok(y), Ok(z)) => value::float_new(x.mul_add(y, z)),
            (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => err,
        },
        "nextafter" => {
            let x = match number(args[0]) {
                Ok(x) => x,
                Err(err) => return err,
            };
            let y = match number(args[1]) {
                Ok(y) => y,
                Err(err) => return err,
            };
            let steps = if args.len() > 2 {
                match value::as_integer(args[2]) {
                    Some(n) => n,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "nextafter() steps must be an integer",
                        )
                    }
                }
            } else {
                1
            };
            let mut result = x;
            if steps >= 0 {
                for _ in 0..steps {
                    result = libm::nextafter(result, y);
                }
            } else {
                for _ in steps..0 {
                    result = libm::nextafter(result, y);
                }
            }
            value::float_new(result)
        }
        "ulp" => match number(args[0]) {
            Ok(x) if x.is_nan() || x.is_infinite() || x == 0.0 => {
                value::float_new(x.abs().max(f64::from_bits(1)))
            }
            Ok(x) => {
                let magnitude = x.abs();
                value::float_new(libm::nextafter(magnitude, f64::INFINITY) - magnitude)
            }
            Err(err) => err,
        },
        "frexp" => match number(args[0]) {
            Ok(x) => {
                let (mantissa, exponent) = libm::frexp(x);
                value::tuple_new(vec![
                    value::float_new(mantissa),
                    ops::int_result(exponent as i64),
                ])
            }
            Err(err) => err,
        },
        "factorial" => match math_bigint_arg(args[0]) {
            Ok(n) if n >= BigInt::zero() => {
                let mut result = BigInt::one();
                let mut index = BigInt::one();
                while index <= n {
                    result *= &index;
                    index += 1;
                }
                math_bigint_result(result)
            }
            Ok(_) => {
                exc::raise_with_message(VALUE_ERROR, "factorial() not defined for negative values")
            }
            Err(err) => err,
        },
        "comb" | "perm" => {
            let n = match math_bigint_arg(args[0]) {
                Ok(n) => n,
                Err(err) => return err,
            };
            let k = if function == "perm" && args.len() == 1 {
                n.clone()
            } else {
                match math_bigint_arg(args[1]) {
                    Ok(k) => k,
                    Err(err) => return err,
                }
            };
            if n < BigInt::zero() {
                return exc::raise_with_message(VALUE_ERROR, "n must be a non-negative integer");
            }
            if k < BigInt::zero() {
                return exc::raise_with_message(VALUE_ERROR, "k must be a non-negative integer");
            }
            if k > n {
                return math_bigint_result(BigInt::zero());
            }
            // `comb(n, k) == comb(n, n - k)`, so bound the loop by the smaller
            // side exactly like CPython; without this `comb(n, n)` with a huge
            // `n` iterates `n` times.
            let mut k = k;
            if function == "comb" {
                let complement = &n - &k;
                if complement < k {
                    k = complement;
                }
            }
            let mut result = BigInt::one();
            let mut index = BigInt::zero();
            while index < k {
                result *= &n - &index;
                if function == "comb" {
                    result /= &index + 1;
                }
                index += 1;
            }
            math_bigint_result(result)
        }
        "lcm" => {
            let mut result = BigInt::one();
            for &arg in args {
                let value = match math_bigint_arg(arg) {
                    Ok(value) => value,
                    Err(err) => return err,
                };
                if value.is_zero() {
                    result = BigInt::zero();
                    continue;
                }
                result = (&result / gcd_bigint(result.clone(), value.clone())) * value;
            }
            math_bigint_result(result.abs())
        }
        "fsum" => {
            let iterator = iter::iter_new(args[0]);
            if failed() {
                return NONE;
            }
            let mut sum = 0.0f64;
            let mut compensation = 0.0f64;
            loop {
                let mut item = NONE;
                let status = iter::iter_next(iterator, &mut item);
                if failed() {
                    return NONE;
                }
                if status == 0 {
                    break;
                }
                let x = match number(item) {
                    Ok(x) => x,
                    Err(err) => return err,
                };
                let t = sum + x;
                if sum.abs() >= x.abs() {
                    compensation += (sum - t) + x;
                } else {
                    compensation += (x - t) + sum;
                }
                sum = t;
            }
            value::float_new(sum + compensation)
        }
        "dist" => math_dist(args[0], args[1]),
        "sumprod" => math_sumprod(args[0], args[1]),
        "acosh" => match number(args[0]) {
            Ok(x) => value::float_new(x.acosh()),
            Err(err) => err,
        },
        "asinh" => match number(args[0]) {
            Ok(x) => value::float_new(x.asinh()),
            Err(err) => err,
        },
        "atanh" => match number(args[0]) {
            Ok(x) => value::float_new(x.atanh()),
            Err(err) => err,
        },
        "asin" | "acos" => match number(args[0]) {
            Ok(x) => {
                if !x.is_nan() && !(-1.0..=1.0).contains(&x) {
                    exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("expected a number in range from -1 up to 1, got {x:?}"),
                    )
                } else if function == "asin" {
                    value::float_new(x.asin())
                } else {
                    value::float_new(x.acos())
                }
            }
            Err(err) => err,
        },
        "atan" => match number(args[0]) {
            Ok(x) => value::float_new(x.atan()),
            Err(err) => err,
        },
        // `atan2(y, x)` keeps the sign of both operands, so the result is the
        // angle of the point `(x, y)` in radians.
        "atan2" => {
            let y = match number(args[0]) {
                Ok(y) => y,
                Err(err) => return err,
            };
            let x = match number(args[1]) {
                Ok(x) => x,
                Err(err) => return err,
            };
            value::float_new(y.atan2(x))
        }
        "radians" => match number(args[0]) {
            Ok(x) => value::float_new(x.to_radians()),
            Err(err) => err,
        },
        "degrees" => match number(args[0]) {
            Ok(x) => value::float_new(x.to_degrees()),
            Err(err) => err,
        },
        "exp2" => match number(args[0]) {
            Ok(x) => value::float_new(x.exp2()),
            Err(err) => err,
        },
        "exp" => match number(args[0]) {
            Ok(x) => {
                let result = x.exp();
                if result.is_infinite() && x.is_finite() {
                    range_error()
                } else {
                    value::float_new(result)
                }
            }
            Err(err) => err,
        },
        // `log2(x)` shares `log`/`log10`'s domain rules: a non-positive input
        // raises `ValueError: math domain error`, NaN propagates and infinity
        // maps to infinity.
        "log" | "log10" | "log2" => {
            // An out-of-f64-range integer still has a logarithm.
            if let Some(n) = value::as_bigint(args[0]) {
                if n.sign() != num_bigint::Sign::Plus {
                    return exc::raise_with_message(VALUE_ERROR, "expected a positive input");
                }
                let ln = bigint_ln(n);
                let mut result = match function {
                    "log" => ln,
                    "log10" => ln / std::f64::consts::LN_10,
                    _ => ln / std::f64::consts::LN_2,
                };
                if function == "log" && args.len() > 1 {
                    match number(args[1]) {
                        Ok(base) if !base.is_nan() && base <= 0.0 => return domain_error(),
                        Ok(base) => result /= base.ln(),
                        Err(err) => return err,
                    }
                }
                return value::float_new(result);
            }
            match number(args[0]) {
                Ok(x) if !x.is_nan() && x <= 0.0 => {
                    exc::raise_with_message(VALUE_ERROR, "expected a positive input")
                }
                Ok(x) => {
                    let mut result = match function {
                        "log" => x.ln(),
                        "log10" => x.log10(),
                        _ => x.log2(),
                    };
                    if function == "log" && args.len() > 1 {
                        match number(args[1]) {
                            Ok(base) if !base.is_nan() && base <= 0.0 => return domain_error(),
                            Ok(base) => result /= base.ln(),
                            Err(err) => return err,
                        }
                    }
                    value::float_new(result)
                }
                Err(err) => err,
            }
        }
        "pow" => {
            let base = match number(args[0]) {
                Ok(value) => value,
                Err(err) => return err,
            };
            let exponent = match number(args[1]) {
                Ok(value) => value,
                Err(err) => return err,
            };
            if base == 0.0 && exponent < 0.0 {
                return domain_error();
            }
            if base < 0.0 && exponent.is_finite() && exponent.fract() != 0.0 {
                return domain_error();
            }
            let result = base.powf(exponent);
            if result.is_infinite() && base.is_finite() && exponent.is_finite() {
                range_error()
            } else {
                value::float_new(result)
            }
        }
        "fabs" => match number(args[0]) {
            Ok(x) => value::float_new(x.abs()),
            Err(err) => err,
        },
        // `ldexp(x, i)`: `x * 2**i`, computed by the C `ldexp` so the
        // rounding and subnormal results match CPython. The exponent must be
        // an integer; magnitudes beyond `C int` saturate the way CPython
        // handles arbitrary-sized Python ints.
        "ldexp" => {
            let x = match number(args[0]) {
                Ok(x) => x,
                Err(err) => return err,
            };
            if let Some(exponent) = value::as_integer(args[1]) {
                if x == 0.0 || !x.is_finite() {
                    return value::float_new(x);
                }
                if exponent > i64::from(i32::MAX) {
                    return range_error();
                }
                if exponent < i64::from(i32::MIN) {
                    return value::float_new(0.0_f64.copysign(x));
                }
                let result = if exponent > 5_000 {
                    f64::INFINITY
                } else if exponent < -5_000 {
                    0.0_f64.copysign(x)
                } else {
                    ldexp_value(x, exponent as i32)
                };
                return if result.is_infinite() && x.is_finite() {
                    range_error()
                } else {
                    value::float_new(result)
                };
            }
            let Some(exponent) = value::to_bigint(args[1]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "Expected an int as second argument to ldexp.",
                );
            };
            // Zeros, infinities and NaNs come back unchanged regardless of
            // the exponent (CPython checks this before the range tests).
            if x == 0.0 || !x.is_finite() {
                return value::float_new(x);
            }
            if exponent > BigInt::from(i32::MAX) {
                return range_error();
            }
            if exponent < BigInt::from(i32::MIN) {
                return value::float_new(0.0_f64.copysign(x));
            }
            let exponent = exponent.to_i32().unwrap_or(0);
            // Outside this window `2**n` is certainly 0 or infinite for a
            // binary64, so the scale is applied without calling `powi` with
            // an extreme exponent.
            let result = if exponent > 5_000 {
                f64::INFINITY
            } else if exponent < -5_000 {
                0.0_f64.copysign(x)
            } else {
                // `2f64.powi(n)` is exact for every in-range power of two, so
                // the multiplication rounds exactly like `ldexp` (a power-of-
                // two scale never introduces an intermediate rounding error).
                ldexp_value(x, exponent)
            };
            if result.is_infinite() && x.is_finite() {
                range_error()
            } else {
                value::float_new(result)
            }
        }
        // `modf(x)`: the fractional and integral parts, both floats and both
        // carrying the sign of `x`. C's `modf` maps infinities to `(±0.0,
        // ±inf)` and NaN to `(nan, nan)`; Rust's `fract` would turn an
        // infinity into NaN, so those cases are explicit.
        "modf" => match number(args[0]) {
            Ok(x) if x.is_nan() => {
                let nan = value::float_new(x);
                value::tuple_new(vec![nan, nan])
            }
            Ok(x) if x.is_infinite() => {
                let fraction = value::float_new(if x.is_sign_negative() { -0.0 } else { 0.0 });
                let integral = value::float_new(x);
                value::tuple_new(vec![fraction, integral])
            }
            Ok(x) => {
                let fraction = value::float_new(x.fract());
                let integral = value::float_new(x.trunc());
                value::tuple_new(vec![fraction, integral])
            }
            Err(err) => err,
        },
        // `copysign(x, y)`: x's magnitude (including a NaN payload) with y's
        // sign bit. Both operands are converted to double exactly as CPython.
        "copysign" => {
            let x = match number(args[0]) {
                Ok(x) => x,
                Err(err) => return err,
            };
            let y = match number(args[1]) {
                Ok(y) => y,
                Err(err) => return err,
            };
            value::float_new(x.copysign(y))
        }
        // `isqrt(n)`: exact floor square root of a non-negative integer.
        "isqrt" => {
            let Some(n) = value::to_bigint(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(args[0])
                    ),
                );
            };
            if n.is_negative() {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "isqrt() argument must be nonnegative",
                );
            }
            value::bigint_new(isqrt_bigint(&n))
        }
        "isfinite" | "isnan" => match classification_number(args[0]) {
            Ok(x) if function == "isfinite" => value::bool_value(x.is_finite()),
            Ok(x) => value::bool_value(x.is_nan()),
            Err(err) => err,
        },
        "isinf" => match classification_number(args[0]) {
            Ok(x) => value::bool_value(x.is_infinite()),
            Err(err) => err,
        },
        "isclose" => {
            let a = match classification_number(args[0]) {
                Ok(a) => a,
                Err(err) => return err,
            };
            let b = match classification_number(args[1]) {
                Ok(b) => b,
                Err(err) => return err,
            };
            math_isclose(a, b, 1e-9, 0.0)
        }
        "floor" | "ceil" | "trunc" => {
            // Integers are already integral: return the same exact value.
            if value::is_bigint(args[0]) {
                return args[0];
            }
            if let Some(n) = value::as_integer(args[0]) {
                return ops::int_result(n);
            }
            match number(args[0]) {
                Ok(x) => float_to_int(function, x),
                Err(err) => err,
            }
        }
        // `gcd(*integers)`: CPython accepts any number of integers and
        // returns 0 for none. Floats are rejected even when integral.
        "gcd" => {
            let mut result = BigInt::from(0);
            for arg in args {
                let Some(n) = value::to_bigint(*arg) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "'{}' object cannot be interpreted as an integer",
                            value::type_name(*arg)
                        ),
                    );
                };
                result = gcd_bigint(result, n);
            }
            value::bigint_new(result)
        }
        // `prod(iterable, *, start=1)`: the number protocol decides the
        // result type, so the start value (or the integer 1) is multiplied
        // by each element. `start` is the only keyword.
        "prod" => math_prod(args[0], ops::int_result(1)),
        _ => missing_attribute("math", function),
    }
}

/// Keyword-aware `math` dispatch: `prod` binds its keyword-only `start`, and
/// `isclose` its keyword-only `rel_tol` and `abs_tol` tolerances.
fn math_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    match function {
        "prod" => {
            let mut start = ops::int_result(1);
            let mut bound = false;
            for (name, value) in keywords {
                if name != "start" {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("prod() got an unexpected keyword argument '{name}'"),
                    );
                }
                if bound {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "prod() got multiple values for keyword argument 'start'",
                    );
                }
                bound = true;
                start = value;
            }
            math_prod(args[0], start)
        }
        "isclose" => {
            let a = match classification_number(args[0]) {
                Ok(a) => a,
                Err(err) => return err,
            };
            let b = match classification_number(args[1]) {
                Ok(b) => b,
                Err(err) => return err,
            };
            let mut rel_tol = 1e-9_f64;
            let mut abs_tol = 0.0_f64;
            let mut rel_bound = false;
            let mut abs_bound = false;
            for (name, value) in keywords {
                match name.as_str() {
                    "rel_tol" if !rel_bound => {
                        rel_tol = match classification_number(value) {
                            Ok(tolerance) => tolerance,
                            Err(err) => return err,
                        };
                        rel_bound = true;
                    }
                    "abs_tol" if !abs_bound => {
                        abs_tol = match classification_number(value) {
                            Ok(tolerance) => tolerance,
                            Err(err) => return err,
                        };
                        abs_bound = true;
                    }
                    "rel_tol" | "abs_tol" | "a" | "b" => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("isclose() got multiple values for keyword argument '{name}'"),
                        );
                    }
                    _ => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("isclose() got an unexpected keyword argument '{name}'"),
                        );
                    }
                }
            }
            math_isclose(a, b, rel_tol, abs_tol)
        }
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("math.{function}() does not accept keyword arguments"),
        ),
    }
}

fn math_bigint_arg(value_arg: i64) -> Result<BigInt, i64> {
    if let Some(n) = value::as_integer(value_arg) {
        return Ok(BigInt::from(n));
    }
    match value::as_bigint(value_arg) {
        Some(n) => Ok(n.clone()),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(value_arg)
            ),
        )),
    }
}

fn math_bigint_result(value: BigInt) -> i64 {
    if let Some(n) = value.to_i64() {
        if let Some(tagged) = value::encode_int(n) {
            return tagged;
        }
    }
    value::bigint_new(value)
}

fn math_float_items(iterable: i64) -> Result<Vec<f64>, i64> {
    let iterator = iter::iter_new(iterable);
    if failed() {
        return Err(NONE);
    }
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if failed() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        items.push(number(item)?);
    }
    Ok(items)
}

fn math_dist(left: i64, right: i64) -> i64 {
    let left = match math_float_items(left) {
        Ok(items) => items,
        Err(err) => return err,
    };
    let right = match math_float_items(right) {
        Ok(items) => items,
        Err(err) => return err,
    };
    if left.len() != right.len() {
        return exc::raise_with_message(
            VALUE_ERROR,
            "dist() requires two points of the same dimension",
        );
    }
    let mut sum = 0.0f64;
    for (a, b) in left.iter().zip(&right) {
        let difference = a - b;
        sum += difference * difference;
    }
    value::float_new(sum.sqrt())
}

fn math_sumprod(left: i64, right: i64) -> i64 {
    // `sumprod` uses the number protocol, not `float()`: integer inputs keep
    // an exact integer sum, while a float anywhere promotes the result.
    let left = iter::iter_new(left);
    if failed() {
        return NONE;
    }
    let right = iter::iter_new(right);
    if failed() {
        return NONE;
    }
    let mut total = ops::int_result(0);
    loop {
        let mut a = NONE;
        let mut b = NONE;
        let left_status = iter::iter_next(left, &mut a);
        if failed() {
            return NONE;
        }
        let right_status = iter::iter_next(right, &mut b);
        if failed() {
            return NONE;
        }
        match (left_status, right_status) {
            (0, 0) => break,
            (0, _) | (_, 0) => {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "Inputs are not the same length",
                )
            }
            _ => {}
        }
        let product = ops::binop(ops::OP_MUL, a, b);
        if failed() {
            return NONE;
        }
        total = ops::binop(ops::OP_ADD, total, product);
        if failed() {
            return NONE;
        }
    }
    total
}

/// `math.prod(iterable, *, start=1)`: multiplies every element into `start`
/// using Python's number protocol. Tagged ints stay exact and promote to
/// `BigInt` on overflow, floats promote the running product to `float`, and
/// any type with `__mul__`/`__rmul__` (or sequence repetition) follows the
/// same rules as `*`. An empty iterable yields `start`.
fn math_prod(iterable: i64, start: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
    if failed() {
        return NONE;
    }
    let mut product = start;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if failed() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        product = ops::binop(ops::OP_MUL, product, item);
        if failed() {
            return NONE;
        }
    }
    product
}

/// Greatest common divisor over exact magnitudes (`math.gcd` accepts
/// negatives and integers beyond the tagged range).
fn gcd_bigint(a: BigInt, b: BigInt) -> BigInt {
    let mut a = a.abs();
    let mut b = b.abs();
    while b.sign() != Sign::NoSign {
        let remainder = a % &b;
        a = b;
        b = remainder;
    }
    a
}

/// Converts an integral float to a tagged int, matching CPython's
/// `math.floor`/`ceil`/`trunc` error for non-finite inputs.
fn float_to_int(function: &str, x: f64) -> i64 {
    if x.is_nan() {
        return exc::raise_with_message(OVERFLOW_ERROR, "cannot convert float NaN to integer");
    }
    if x.is_infinite() {
        return exc::raise_with_message(OVERFLOW_ERROR, "cannot convert float infinity to integer");
    }
    let rounded = match function {
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        _ => x.trunc(),
    };
    if rounded < i64::MIN as f64 || rounded > i64::MAX as f64 {
        return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow");
    }
    ops::int_result(rounded as i64)
}

/// `hydro_math_floor_sqrt_int`: fallback for the codegen fast path of
/// `math.floor(math.sqrt(x))` with a statically `int` `x`.
///
/// The generated code handles non-negative tagged ints inline; this helper
/// covers the remaining values (negatives raise the `math.sqrt` domain
/// `ValueError`, bools and small `BigInt`s keep their numeric conversion, and
/// values the generic path cannot convert keep its exact error).
pub(crate) fn floor_sqrt_int(v: i64) -> i64 {
    let Some(n) = value::as_integer(v) else {
        let root = math_call("sqrt", &[v]);
        if failed() {
            return root;
        }
        return math_call("floor", &[root]);
    };
    if n < 0 {
        return domain_error();
    }
    // `sqrt(n) < 2^31` for every `i64`, so the result always fits a tagged
    // immediate and never overflows the conversion.
    ops::int_result((n as f64).sqrt().floor() as i64)
}

/// `math` constants materialised from the central spec.
fn math_constant(name: &str) -> Option<i64> {
    Some(match name {
        "pi" => value::float_new(std::f64::consts::PI),
        "e" => value::float_new(std::f64::consts::E),
        "tau" => value::float_new(std::f64::consts::TAU),
        "inf" => value::float_new(f64::INFINITY),
        "nan" => value::float_new(f64::NAN),
        _ => return None,
    })
}

/// Slice adapter for the keyword-only `math` dispatch.
fn math_call_kw_adapter(
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    math_call_kw(function, args, keywords.to_vec())
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(math_call),
    call_kw: Some(math_call_kw_adapter),
    constant: Some(math_constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

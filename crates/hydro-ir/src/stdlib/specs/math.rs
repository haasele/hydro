//! `math` stdlib module spec.

use super::super::prelude::*;

pub static MATH: ModuleSpec = ModuleSpec {
    name: "math",
    functions: &[
        f("sqrt", 1, 1, Type::Float),
        f("sin", 1, 1, Type::Float),
        f("cos", 1, 1, Type::Float),
        f("tan", 1, 1, Type::Float),
        f("asin", 1, 1, Type::Float),
        f("acos", 1, 1, Type::Float),
        f("acosh", 1, 1, Type::Float),
        f("asinh", 1, 1, Type::Float),
        f("atanh", 1, 1, Type::Float),
        f("atan", 1, 1, Type::Float),
        // `atan2(y, x)`: the quadrant-aware arctangent of `y/x`, in radians.
        f("atan2", 2, 2, Type::Float),
        // `hypot(*coordinates)`: Euclidean norm of any number of arguments
        // (zero arguments yield `0.0`), computed without intermediate overflow.
        f("hypot", 0, usize::MAX, Type::Float),
        f("exp", 1, 1, Type::Float),
        f("exp2", 1, 1, Type::Float),
        f("cbrt", 1, 1, Type::Float),
        f("cosh", 1, 1, Type::Float),
        f("sinh", 1, 1, Type::Float),
        f("tanh", 1, 1, Type::Float),
        f("expm1", 1, 1, Type::Float),
        f("log1p", 1, 1, Type::Float),
        f("erf", 1, 1, Type::Float),
        f("erfc", 1, 1, Type::Float),
        f("gamma", 1, 1, Type::Float),
        f("lgamma", 1, 1, Type::Float),
        f("fmod", 2, 2, Type::Float),
        f("remainder", 2, 2, Type::Float),
        f("fma", 3, 3, Type::Float),
        f("ulp", 1, 1, Type::Float),
        f("frexp", 1, 1, Type::Tuple),
        f("factorial", 1, 1, Type::Int),
        f("comb", 2, 2, Type::Int),
        // `perm(n, k=None)`: `k` is optional and defaults to `n`.
        f("perm", 1, 2, Type::Int),
        f("lcm", 0, usize::MAX, Type::Int),
        f("dist", 2, 2, Type::Float),
        f("sumprod", 2, 2, Type::Float),
        f("log", 1, 2, Type::Float),
        f("log10", 1, 1, Type::Float),
        f("log2", 1, 1, Type::Float),
        f("pow", 2, 2, Type::Float),
        // `ldexp(x, i)`: `x * 2**i`. The exponent is a C `int` slot in
        // CPython (positional-only), and both arguments are validated by the
        // runtime before the scale is applied.
        f("ldexp", 2, 2, Type::Float),
        f("floor", 1, 1, Type::Int),
        f("ceil", 1, 1, Type::Int),
        f("trunc", 1, 1, Type::Int),
        f("fabs", 1, 1, Type::Float),
        // `radians(deg)` / `degrees(rad)`: angle conversion between degrees
        // and radians.
        f("radians", 1, 1, Type::Float),
        f("degrees", 1, 1, Type::Float),
        // `modf(x)`: the `(fractional, integral)` pair, both as floats.
        f("modf", 1, 1, Type::Tuple),
        // `copysign(x, y)`: magnitude of `x` with the sign of `y`.
        f("copysign", 2, 2, Type::Float),
        // `isqrt(n)`: integer square root of a non-negative integer.
        f("isqrt", 1, 1, Type::Int),
        // Classification predicates accept any real number and return `bool`.
        f("isfinite", 1, 1, Type::Bool),
        f("isnan", 1, 1, Type::Bool),
        // `isinf(x, /)`: like CPython, exactly one positional-only argument.
        f("isinf", 1, 1, Type::Bool),
        // `isclose(a, b, *, rel_tol=1e-09, abs_tol=0.0)`: both tolerances are
        // keyword-only, so they are not positional slots; the runtime binds
        // them and rejects unknown names.
        kw_dynamic("isclose", 2, 2, Type::Bool, &["a", "b"]),
        // `gcd(*integers)`: CPython accepts any number of integers (zero
        // arguments return 0) and rejects floats.
        f("gcd", 0, usize::MAX, Type::Int),
        // `prod(iterable, *, start=1)`: the result type follows the operands
        // (`int`, promoted `BigInt`, `float`, or a sequence repeated by an
        // integer start), so it stays dynamic. `start` is keyword-only, hence
        // `dynamic_keywords` rather than a positional slot.
        kw_dynamic("prod", 1, 1, Type::Any, &["iterable"]),
        // `fsum(iterable)`: the accurately rounded sum of floats.
        f("fsum", 1, 1, Type::Float),
        // `nextafter(x, y, steps=1)`: the `steps`-th representable float from
        // `x` toward `y` (3.12+ optional step count).
        f("nextafter", 2, 3, Type::Float),
    ],
    constants: &[
        c("pi", Type::Float),
        c("e", Type::Float),
        c("tau", Type::Float),
        c("inf", Type::Float),
        c("nan", Type::Float),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;
#[test]
    fn math_gcd_is_registered_as_a_variadic_int_function() {
        let gcd = function("math", "gcd").expect("math.gcd");
        assert_eq!((gcd.min_args, gcd.max_args), (0, usize::MAX));
        assert_eq!(gcd.ret, Type::Int);
    }
#[test]
    fn math_log2_is_registered_as_a_float_function() {
        for name in ["log", "log10", "log2"] {
            let spec = function("math", name).unwrap_or_else(|| panic!("math.{name}"));
            let arity = if name == "log" { (1, 2) } else { (1, 1) };
            assert_eq!((spec.min_args, spec.max_args), arity, "{name}");
            assert_eq!(spec.ret, Type::Float, "{name}");
        }
    }
#[test]
    fn math_hypot_atan2_radians_and_degrees_are_registered() {
        // `hypot(*coordinates)` is variadic and accepts zero arguments.
        let hypot = function("math", "hypot").expect("math.hypot");
        assert_eq!((hypot.min_args, hypot.max_args), (0, usize::MAX));
        assert_eq!(hypot.ret, Type::Float);
        assert!(hypot.params.is_empty());
        let atan2 = function("math", "atan2").expect("math.atan2");
        assert_eq!((atan2.min_args, atan2.max_args), (2, 2));
        assert_eq!(atan2.ret, Type::Float);
        for name in ["radians", "degrees"] {
            let spec = function("math", name).unwrap_or_else(|| panic!("math.{name}"));
            assert_eq!((spec.min_args, spec.max_args), (1, 1), "{name}");
            assert_eq!(spec.ret, Type::Float, "{name}");
            assert!(!spec.dynamic_keywords, "{name}");
        }
    }
#[test]
    fn math_prod_is_registered_with_a_keyword_only_start() {
        let prod = function("math", "prod").expect("math.prod");
        // `iterable` is the only positional slot; `start` is keyword-only.
        assert_eq!((prod.min_args, prod.max_args), (1, 1));
        assert_eq!(prod.ret, Type::Any);
        assert!(prod.dynamic_keywords);
        assert_eq!(prod.params, &["iterable"][..]);
    }
#[test]
    fn math_classification_predicates_are_registered_as_bool_functions() {
        for name in ["isfinite", "isnan", "isinf", "isclose"] {
            let spec = function("math", name).unwrap_or_else(|| panic!("math.{name}"));
            assert_eq!(spec.ret, Type::Bool, "{name}");
        }
        for name in ["isfinite", "isnan", "isinf"] {
            let spec = function("math", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (1, 1), "{name}");
            assert!(spec.params.is_empty(), "{name}");
            assert!(!spec.dynamic_keywords, "{name}");
        }
        let isclose = function("math", "isclose").expect("math.isclose");
        // `rel_tol` and `abs_tol` are keyword-only, so the positional arity is
        // the mandatory `a`/`b` pair.
        assert_eq!((isclose.min_args, isclose.max_args), (2, 2));
        assert_eq!(isclose.params, &["a", "b"][..]);
        assert!(isclose.dynamic_keywords);
    }
}

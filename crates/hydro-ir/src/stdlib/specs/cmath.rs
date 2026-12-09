//! `cmath` stdlib module spec.

use super::super::prelude::*;

/// `cmath`: complex-number versions of the `math` functions. Unary functions
/// return `complex` (even for real results), `phase` returns a float,
/// `polar` a `(r, phi)` pair and `rect` a complex value; the constants mirror
/// `math` plus the imaginary `infj`/`nanj`.
pub static CMATH: ModuleSpec = ModuleSpec {
    name: "cmath",
    functions: &[
        f("acos", 1, 1, Type::Complex),
        f("acosh", 1, 1, Type::Complex),
        f("asin", 1, 1, Type::Complex),
        f("asinh", 1, 1, Type::Complex),
        f("atan", 1, 1, Type::Complex),
        f("atanh", 1, 1, Type::Complex),
        f("cos", 1, 1, Type::Complex),
        f("cosh", 1, 1, Type::Complex),
        f("exp", 1, 1, Type::Complex),
        f("sin", 1, 1, Type::Complex),
        f("sinh", 1, 1, Type::Complex),
        f("sqrt", 1, 1, Type::Complex),
        f("tan", 1, 1, Type::Complex),
        f("tanh", 1, 1, Type::Complex),
        f("log10", 1, 1, Type::Complex),
        // `log(z[, base])`: the optional base keeps the complex result type.
        f("log", 1, 2, Type::Complex),
        f("phase", 1, 1, Type::Float),
        f("polar", 1, 1, Type::Tuple),
        f("rect", 2, 2, Type::Complex),
        f("isfinite", 1, 1, Type::Bool),
        f("isinf", 1, 1, Type::Bool),
        f("isnan", 1, 1, Type::Bool),
        // `isclose(a, b, *, rel_tol=1e-09, abs_tol=0.0)`: both tolerances are
        // keyword-only, so the runtime binds them (`dynamic_keywords`).
        kw_dynamic("isclose", 2, 4, Type::Bool, &[]),
    ],
    constants: &[
        c("pi", Type::Float),
        c("e", Type::Float),
        c("tau", Type::Float),
        c("inf", Type::Float),
        c("nan", Type::Float),
        c("infj", Type::Complex),
        c("nanj", Type::Complex),
    ],
};

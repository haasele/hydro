//! `fractions` stdlib module spec.

use super::super::prelude::*;

/// `fractions`: `Fraction` evaluates to a float quotient in this runtime.
pub static FRACTIONS: ModuleSpec = ModuleSpec {
    name: "fractions",
    functions: &[f("Fraction", 1, 2, Type::Float)],
    constants: &[],
};

//! `fractions` stdlib module spec.

use super::super::prelude::*;

/// `fractions`: `Fraction` constructs an exact-rational instance of the
/// runtime's native `Fraction` class (an object value, not a binary64).
pub static FRACTIONS: ModuleSpec = ModuleSpec {
    name: "fractions",
    functions: &[f("Fraction", 1, 2, Type::Any)],
    constants: &[],
};

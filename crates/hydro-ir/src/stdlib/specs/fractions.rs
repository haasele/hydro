//! `fractions` stdlib module spec.

use super::super::prelude::*;

/// `fractions`: `Fraction` constructs an exact-rational instance of the
/// runtime's native `Fraction` class (an object value, not a binary64). The
/// frontend keeps the constructor's arity metadata here so direct
/// `fractions.Fraction(...)` calls stay statically checked.
pub static FRACTIONS: ModuleSpec = ModuleSpec {
    name: "fractions",
    functions: &[f("Fraction", 1, 2, Type::Any)],
    constants: &[],
};

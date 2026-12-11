//! `fractions` stdlib module spec.

use super::super::prelude::*;

/// `fractions`: `Fraction` is a native class value at runtime (see the
/// runtime module), but the frontend keeps the constructor's arity metadata
/// here so direct `fractions.Fraction(...)` calls stay statically checked.
/// The declared return type stays `Float` because that is how the runtime
/// historically spelled the constructor's value; the runtime now returns a
/// `Fraction` instance carrying that exact quotient as its scalar payload.
pub static FRACTIONS: ModuleSpec = ModuleSpec {
    name: "fractions",
    functions: &[f("Fraction", 1, 2, Type::Float)],
    constants: &[],
};

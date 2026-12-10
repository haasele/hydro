//! `_posixsubprocess` stdlib module spec.

use super::super::prelude::*;

/// `_posixsubprocess`: CPython's single native entry point behind
/// `subprocess`. All 22 arguments are positional-only.
pub static POSIXSUBPROCESS: ModuleSpec = ModuleSpec {
    name: "_posixsubprocess",
    functions: &[f("fork_exec", 22, 22, Type::Int)],
    constants: &[],
};

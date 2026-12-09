//! `_ast` stdlib module spec.

use super::super::prelude::*;
use super::ast::AST;

/// `_ast`: the C accelerator behind `ast`.
pub static _AST: ModuleSpec = ModuleSpec {
    name: "_ast",
    functions: AST.functions,
    constants: AST.constants,
};

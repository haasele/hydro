//! `_typing` stdlib module spec.

use super::super::prelude::*;

use super::typing::TYPING;

/// `_typing`: the C accelerator behind `typing`.
pub static _TYPING: ModuleSpec = ModuleSpec {
    name: "_typing",
    functions: TYPING.functions,
    constants: TYPING.constants,
};

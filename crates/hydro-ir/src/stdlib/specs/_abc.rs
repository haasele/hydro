//! `_abc` stdlib module spec.

use super::super::prelude::*;
use super::abc::ABC;

/// `_abc`: the C accelerator behind `abc`.
pub static _ABC: ModuleSpec = ModuleSpec {
    name: "_abc",
    functions: ABC.functions,
    constants: ABC.constants,
};

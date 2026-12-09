//! `_types` stdlib module spec.

use super::super::prelude::*;

use super::types::TYPES;

/// `_types`: the C accelerator behind `types`.
pub static _TYPES: ModuleSpec = ModuleSpec {
    name: "_types",
    functions: TYPES.functions,
    constants: TYPES.constants,
};

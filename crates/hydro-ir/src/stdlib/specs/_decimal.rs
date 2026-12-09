//! `_decimal` stdlib module spec.

use super::super::prelude::*;

pub static _DECIMAL: ModuleSpec = ModuleSpec {
    name: "_decimal",
    functions: &DECIMAL_FUNCTIONS,
    constants: &DECIMAL_CONSTANTS,
};

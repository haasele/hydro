//! `decimal` stdlib module spec.

use super::super::prelude::*;

pub static DECIMAL: ModuleSpec = ModuleSpec {
    name: "decimal",
    functions: &DECIMAL_FUNCTIONS,
    constants: &DECIMAL_CONSTANTS,
};

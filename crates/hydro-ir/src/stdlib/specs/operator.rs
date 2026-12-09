//! `operator` stdlib module spec.

use super::super::prelude::*;

pub static OPERATOR: ModuleSpec = ModuleSpec {
    name: "operator",
    functions: &OPERATOR_FUNCTIONS,
    constants: &[],
};

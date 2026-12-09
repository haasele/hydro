//! `_operator` stdlib module spec.

use super::super::prelude::*;

/// `_operator`: the accelerator alias of `operator`.
pub static _OPERATOR: ModuleSpec = ModuleSpec {
    name: "_operator",
    functions: &OPERATOR_FUNCTIONS,
    constants: &[],
};

//! `_bisect` stdlib module spec.

use super::super::prelude::*;

/// `_bisect`: the accelerator alias of `bisect`.
pub static _BISECT: ModuleSpec = ModuleSpec {
    name: "_bisect",
    functions: &BISECT_FUNCTIONS,
    constants: &[],
};

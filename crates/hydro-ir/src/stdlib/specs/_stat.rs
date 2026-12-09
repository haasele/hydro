//! `_stat` stdlib module spec.

use super::super::prelude::*;

/// `_stat`: the accelerator alias of `stat`.
pub static _STAT: ModuleSpec = ModuleSpec {
    name: "_stat",
    functions: &STAT_FUNCTIONS,
    constants: &STAT_CONSTANTS,
};

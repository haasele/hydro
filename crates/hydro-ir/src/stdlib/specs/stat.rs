//! `stat` stdlib module spec.

use super::super::prelude::*;

/// `stat` and `_stat` share the same function and constant tables.
pub static STAT: ModuleSpec = ModuleSpec {
    name: "stat",
    functions: &STAT_FUNCTIONS,
    constants: &STAT_CONSTANTS,
};

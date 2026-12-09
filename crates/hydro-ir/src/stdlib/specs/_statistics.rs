//! `_statistics` stdlib module spec.

use super::super::prelude::*;

use super::statistics::STATISTICS;

/// `_statistics`: the C accelerator behind `statistics`.
pub static _STATISTICS: ModuleSpec = ModuleSpec {
    name: "_statistics",
    functions: STATISTICS.functions,
    constants: STATISTICS.constants,
};

//! `_datetime` stdlib module spec.

use super::super::prelude::*;
use super::datetime::DATETIME;

/// `_datetime`: the C accelerator behind `datetime`.
pub static _DATETIME: ModuleSpec = ModuleSpec {
    name: "_datetime",
    functions: DATETIME.functions,
    constants: DATETIME.constants,
};

//! `_sysconfig` stdlib module spec.

use super::super::prelude::*;

use super::sysconfig::SYSCONFIG;

/// `_sysconfig`: the C accelerator behind `sysconfig`.
pub static _SYSCONFIG: ModuleSpec = ModuleSpec {
    name: "_sysconfig",
    functions: SYSCONFIG.functions,
    constants: SYSCONFIG.constants,
};

//! `_zoneinfo` stdlib module spec.

use super::super::prelude::*;

use super::zoneinfo::ZONEINFO;

/// `_zoneinfo`: the C accelerator behind `zoneinfo`.
pub static _ZONEINFO: ModuleSpec = ModuleSpec {
    name: "_zoneinfo",
    functions: ZONEINFO.functions,
    constants: ZONEINFO.constants,
};

//! `_ctypes` stdlib module spec.

use super::super::prelude::*;

pub static _CTYPES: ModuleSpec = ModuleSpec {
    name: "_ctypes",
    functions: &CTYPES_FUNCTIONS,
    constants: &CTYPES_CONSTANTS,
};

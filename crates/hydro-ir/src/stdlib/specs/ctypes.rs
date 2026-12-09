//! `ctypes` stdlib module spec.

use super::super::prelude::*;

pub static CTYPES: ModuleSpec = ModuleSpec {
    name: "ctypes",
    functions: &CTYPES_FUNCTIONS,
    constants: &CTYPES_CONSTANTS,
};

//! `_io` stdlib module spec.

use super::super::prelude::*;

/// `_io`: the accelerator alias of `io`.
pub static _IO: ModuleSpec = ModuleSpec {
    name: "_io",
    functions: &IO_FUNCTIONS,
    constants: &[],
};

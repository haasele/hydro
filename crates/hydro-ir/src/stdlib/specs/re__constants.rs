//! `re._constants` stdlib module spec.

use super::super::prelude::*;

/// `re._constants`: the SRE limits, flag bits and error class.
pub static RE_CONSTANTS_MODULE: ModuleSpec = ModuleSpec {
    name: "re._constants",
    functions: &[],
    constants: &RE_CONSTANTS,
};

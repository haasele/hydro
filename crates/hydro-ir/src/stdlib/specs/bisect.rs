//! `bisect` stdlib module spec.

use super::super::prelude::*;

pub static BISECT: ModuleSpec = ModuleSpec {
    name: "bisect",
    functions: &BISECT_FUNCTIONS,
    constants: &[],
};

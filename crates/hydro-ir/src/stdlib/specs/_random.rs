//! `_random` stdlib module spec.

use super::super::prelude::*;

use super::random::RANDOM;

/// `_random`: the C accelerator behind `random`.
pub static _RANDOM: ModuleSpec = ModuleSpec {
    name: "_random",
    functions: RANDOM.functions,
    constants: RANDOM.constants,
};

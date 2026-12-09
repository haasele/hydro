//! `_pickle` stdlib module spec.

use super::super::prelude::*;

use super::pickle::PICKLE;

/// `_pickle`: the C accelerator behind `pickle`.
pub static _PICKLE: ModuleSpec = ModuleSpec {
    name: "_pickle",
    functions: PICKLE.functions,
    constants: PICKLE.constants,
};

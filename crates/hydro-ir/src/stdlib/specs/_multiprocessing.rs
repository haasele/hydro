//! `_multiprocessing` stdlib module spec.

use super::super::prelude::*;

use super::multiprocessing::MULTIPROCESSING;

/// `_multiprocessing`: the C accelerator behind `multiprocessing`.
pub static _MULTIPROCESSING: ModuleSpec = ModuleSpec {
    name: "_multiprocessing",
    functions: MULTIPROCESSING.functions,
    constants: MULTIPROCESSING.constants,
};

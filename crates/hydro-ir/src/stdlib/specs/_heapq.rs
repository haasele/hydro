//! `_heapq` stdlib module spec.

use super::super::prelude::*;

/// `_heapq`: the accelerator alias of `heapq`.
pub static _HEAPQ: ModuleSpec = ModuleSpec {
    name: "_heapq",
    functions: &HEAPQ_FUNCTIONS,
    constants: &[],
};

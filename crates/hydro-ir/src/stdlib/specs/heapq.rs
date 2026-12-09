//! `heapq` stdlib module spec.

use super::super::prelude::*;

pub static HEAPQ: ModuleSpec = ModuleSpec {
    name: "heapq",
    functions: &HEAPQ_FUNCTIONS,
    constants: &[],
};

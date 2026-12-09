//! `_queue` stdlib module spec.

use super::super::prelude::*;

use super::queue::QUEUE;

/// `_queue`: the C accelerator behind `queue`.
pub static _QUEUE: ModuleSpec = ModuleSpec {
    name: "_queue",
    functions: QUEUE.functions,
    constants: QUEUE.constants,
};

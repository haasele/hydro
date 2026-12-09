//! `queue` stdlib module spec.

use super::super::prelude::*;

pub(crate) static QUEUE_FUNCTIONS: [FunctionSpec; 5] = [
        kw("Queue", 0, 1, Type::Any, &["maxsize"]),
        // `SimpleQueue()`: CPython's unbounded FIFO. It takes no arguments
        // (the runtime backs it with the same state as `Queue(0)`).
        f("SimpleQueue", 0, 0, Type::Any),
        // `LifoQueue(maxsize=0)` / `PriorityQueue(maxsize=0)`.
        kw("LifoQueue", 0, 1, Type::Any, &["maxsize"]),
        kw("PriorityQueue", 0, 1, Type::Any, &["maxsize"]),
        // `_PySimpleQueue`: the pre-3.7 Python implementation spelling.
        f("_PySimpleQueue", 0, 0, Type::Any),
];

pub(crate) static QUEUE_CONSTANTS: [ConstantSpec; 3] = [
        // The exception classes and the `shutdown()` sentinel.
        c("Empty", Type::Any),
        c("Full", Type::Any),
        c("ShutDown", Type::Any),
];

pub static QUEUE: ModuleSpec = ModuleSpec {
    name: "queue",
    functions: &QUEUE_FUNCTIONS,
    constants: &QUEUE_CONSTANTS,
};

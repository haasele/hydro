//! `queue` / `_queue`: thread-safe FIFO queues.
//!
//! `_queue` is the C accelerator spelling of `queue`; both modules share this
//! implementation.

use super::ModuleDef;
use super::*;

fn queue_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "Queue" => match crate::modules::_thread::maxsize_argument(
            crate::modules::_thread::optional(args, 0),
        ) {
            Ok(maxsize) => value::queue_new(maxsize),
            Err(err) => err,
        },
        // `LifoQueue(maxsize=0)`/`PriorityQueue(maxsize=0)`: the same queue
        // object with a different dequeue order.
        "LifoQueue" => match crate::modules::_thread::maxsize_argument(
            crate::modules::_thread::optional(args, 0),
        ) {
            Ok(maxsize) => value::queue_new_kind(value::QueueKind::Lifo, maxsize),
            Err(err) => err,
        },
        "PriorityQueue" => match crate::modules::_thread::maxsize_argument(
            crate::modules::_thread::optional(args, 0),
        ) {
            Ok(maxsize) => value::queue_new_kind(value::QueueKind::Priority, maxsize),
            Err(err) => err,
        },
        // `SimpleQueue()`: CPython's unbounded FIFO. It shares the queue
        // object, condition variables and blocking `get` timeout of `Queue`;
        // capacity `0` is the unbounded marker, so `put` never waits for room
        // and `full()` stays false. The spec declares the zero-argument
        // signature, so a stray argument is rejected before reaching here.
        "SimpleQueue" => value::queue_new(0),
        _ => missing_attribute("queue", function),
    }
}

pub(crate) fn error_class(name: &str) -> i64 {
    let key = format!("queue.{name}");
    if let Some(class) = crate::core::globals::registry_get(&key) {
        return class;
    }
    let base = crate::exc::exception_class(crate::exc::EXCEPTION);
    let class = value::class_new(name.to_string(), base, Vec::new());
    crate::core::globals::registry_set(&key, class);
    class
}

fn constant(name: &str) -> Option<i64> {
    match name {
        "Empty" | "Full" => Some(error_class(name)),
        _ => None,
    }
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(queue_call),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

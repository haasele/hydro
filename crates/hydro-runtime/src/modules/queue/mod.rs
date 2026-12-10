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
        // `SimpleQueue()`: CPython's unbounded FIFO. It shares the queue
        // object, condition variables and blocking `get` timeout of `Queue`;
        // capacity `0` is the unbounded marker, so `put` never waits for room
        // and `full()` stays false. The spec declares the zero-argument
        // signature, so a stray argument is rejected before reaching here.
        "SimpleQueue" => value::queue_new(0),
        _ => missing_attribute("queue", function),
    }
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(queue_call),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

//! `contextvars` stdlib module spec.

use super::super::prelude::*;

/// `contextvars`: `Context`, `ContextVar`, `Token` and `copy_context`.
pub static CONTEXTVARS: ModuleSpec = ModuleSpec {
    name: "contextvars",
    functions: &CONTEXTVARS_FUNCTIONS,
    constants: &CONTEXTVARS_CONSTANTS,
};

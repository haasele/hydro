//! `_contextvars` stdlib module spec.

use super::super::prelude::*;

/// `_contextvars`: the native context-variable implementation. The pure
/// `contextvars` module in CPython is only a re-export of this module, so an
/// explicit `contextvars` table keeps both import spellings native.
pub static _CONTEXTVARS: ModuleSpec = ModuleSpec {
    name: "_contextvars",
    functions: &CONTEXTVARS_FUNCTIONS,
    constants: &CONTEXTVARS_CONSTANTS,
};

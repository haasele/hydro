//! `_json` stdlib module spec.

use super::super::prelude::*;

use super::json::JSON;

/// `_json`: the C accelerator behind `json`. Only the encoder/decoder helpers
/// are C-level in CPython; sharing the whole table keeps both spellings
/// consistent here.
pub static _JSON: ModuleSpec = ModuleSpec {
    name: "_json",
    functions: JSON.functions,
    constants: JSON.constants,
};

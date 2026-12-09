//! `_functools` stdlib module spec.

use super::super::prelude::*;

/// `_functools`: the accelerator alias of `functools`.
pub static _FUNCTOOLS: ModuleSpec = ModuleSpec {
    name: "_functools",
    functions: &FUNCTOOLS_FUNCTIONS,
    constants: &[
        c("Placeholder", Type::Any),
        c("_PlaceholderType", Type::Any),
    ],
};

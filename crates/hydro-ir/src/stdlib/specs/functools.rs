//! `functools` stdlib module spec.

use super::super::prelude::*;

pub static FUNCTOOLS: ModuleSpec = ModuleSpec {
    name: "functools",
    functions: &FUNCTOOLS_FUNCTIONS,
    constants: &[
        // `functools.Placeholder` is the singleton `_PlaceholderType`
        // instance that marks an argument slot in `partial`/`partialmethod`.
        c("Placeholder", Type::Any),
        c("_PlaceholderType", Type::Any),
        // Default assignment lists used by `update_wrapper`/`wraps`.
        c("WRAPPER_ASSIGNMENTS", Type::Any),
        c("WRAPPER_UPDATES", Type::Any),
        // The `lru_cache`/`cache` statistics tuple class.
        c("_CacheInfo", Type::Any),
    ],
};

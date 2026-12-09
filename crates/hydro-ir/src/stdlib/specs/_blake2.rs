//! `_blake2` stdlib module spec.

use super::super::prelude::*;

/// `_blake2`: the BLAKE2 accelerator constructors.
pub static _BLAKE2: ModuleSpec = ModuleSpec {
    name: "_blake2",
    functions: &[
        kw("blake2b", 0, 1, Type::Any, &["data"]),
        kw("blake2s", 0, 1, Type::Any, &["data"]),
    ],
    constants: &[],
};

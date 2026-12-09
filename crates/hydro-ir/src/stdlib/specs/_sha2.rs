//! `_sha2` stdlib module spec.

use super::super::prelude::*;

/// `_sha2`: the SHA-2 accelerator constructors.
pub static _SHA2: ModuleSpec = ModuleSpec {
    name: "_sha2",
    functions: &[
        kw("sha224", 0, 1, Type::Any, &["data"]),
        kw("sha256", 0, 1, Type::Any, &["data"]),
        kw("sha384", 0, 1, Type::Any, &["data"]),
        kw("sha512", 0, 1, Type::Any, &["data"]),
    ],
    constants: &[],
};

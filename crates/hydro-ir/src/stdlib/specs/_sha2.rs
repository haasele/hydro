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
    constants: &[
        // `_GIL_MINSIZE`: CPython's `HASHLIB_GIL_MINSIZE`, the input length at
        // which the accelerator stops holding the interpreter lock while it
        // hashes. `test_hmac` sizes its "large update" case from it.
        c("_GIL_MINSIZE", Type::Int),
    ],
};

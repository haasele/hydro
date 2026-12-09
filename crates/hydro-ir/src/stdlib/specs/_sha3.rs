//! `_sha3` stdlib module spec.

use super::super::prelude::*;

/// `_sha3`: the SHA-3 (FIPS 202) and SHAKE accelerator constructors. CPython's
/// `hashlib` imports exactly these names from it when the OpenSSL accelerator
/// is unavailable; the runtime routes the alias to the `hashlib`
/// implementation.
pub static _SHA3: ModuleSpec = ModuleSpec {
    name: "_sha3",
    functions: &[
        kw("sha3_224", 0, 1, Type::Any, &["data"]),
        kw("sha3_256", 0, 1, Type::Any, &["data"]),
        kw("sha3_384", 0, 1, Type::Any, &["data"]),
        kw("sha3_512", 0, 1, Type::Any, &["data"]),
        kw("shake_128", 0, 1, Type::Any, &["data"]),
        kw("shake_256", 0, 1, Type::Any, &["data"]),
    ],
    constants: &[],
};

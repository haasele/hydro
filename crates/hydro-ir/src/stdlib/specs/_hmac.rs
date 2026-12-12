//! `_hmac` stdlib module spec.

use super::super::prelude::*;

/// `_hmac`: the HMAC accelerator. `new` builds the streaming object,
/// `compute_digest` the one-shot form of `hmac_digest`; the unknown digest
/// error is exposed as a class value.
pub static _HMAC: ModuleSpec = ModuleSpec {
    name: "_hmac",
    functions: &[
        kw("new", 1, 3, Type::Any, &["key", "msg", "digestmod"]),
        // `compute_digest(key, msg, digest)`: the one-shot digest.
        kw("compute_digest", 3, 3, Type::Bytes, &["key", "msg", "digest"]),
    ],
    constants: &[
        c("UnknownHashError", Type::Any),
        // `_hmac.HMAC`: the cached HMAC class value.
        c("HMAC", Type::Any),
    ],
};

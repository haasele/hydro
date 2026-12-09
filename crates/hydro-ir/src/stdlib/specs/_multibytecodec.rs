//! `_multibytecodec` stdlib module spec.

use super::super::prelude::*;

/// `_multibytecodec`: the incremental codec base classes the `encodings`
/// wrappers derive from, plus `__create_codec` (wraps a codec object in a
/// `MultibyteCodec`).
pub static MULTIBYTECODEC: ModuleSpec = ModuleSpec {
    name: "_multibytecodec",
    functions: &[f("__create_codec", 1, 1, Type::Any)],
    constants: &[
        c("MultibyteCodec", Type::Any),
        c("MultibyteIncrementalEncoder", Type::Any),
        c("MultibyteIncrementalDecoder", Type::Any),
        c("MultibyteStreamReader", Type::Any),
        c("MultibyteStreamWriter", Type::Any),
    ],
};

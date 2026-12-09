//! `_sha1` stdlib module spec.

use super::super::prelude::*;

/// `_sha1`: the SHA-1 accelerator constructor.
pub static _SHA1: ModuleSpec = ModuleSpec {
    name: "_sha1",
    functions: &[kw("sha1", 0, 1, Type::Any, &["data"])],
    constants: &[],
};

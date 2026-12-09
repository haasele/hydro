//! `_md5` stdlib module spec.

use super::super::prelude::*;

/// `_md5`: the MD5 accelerator constructor.
pub static _MD5: ModuleSpec = ModuleSpec {
    name: "_md5",
    functions: &[kw("md5", 0, 1, Type::Any, &["data"])],
    constants: &[],
};

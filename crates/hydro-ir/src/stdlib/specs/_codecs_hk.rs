//! `_codecs_hk` stdlib module spec.

use super::super::prelude::*;

pub static _CODECS_HK: ModuleSpec = ModuleSpec {
    name: "_codecs_hk",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

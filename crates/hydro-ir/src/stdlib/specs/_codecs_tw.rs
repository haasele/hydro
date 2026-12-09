//! `_codecs_tw` stdlib module spec.

use super::super::prelude::*;

pub static _CODECS_TW: ModuleSpec = ModuleSpec {
    name: "_codecs_tw",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

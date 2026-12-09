//! `_codecs_jp` stdlib module spec.

use super::super::prelude::*;

pub static _CODECS_JP: ModuleSpec = ModuleSpec {
    name: "_codecs_jp",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

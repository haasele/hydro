//! `_codecs_kr` stdlib module spec.

use super::super::prelude::*;

pub static _CODECS_KR: ModuleSpec = ModuleSpec {
    name: "_codecs_kr",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

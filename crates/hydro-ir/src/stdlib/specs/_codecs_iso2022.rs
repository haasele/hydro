//! `_codecs_iso2022` stdlib module spec.

use super::super::prelude::*;

pub static _CODECS_ISO2022: ModuleSpec = ModuleSpec {
    name: "_codecs_iso2022",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

//! `_codecs_cn` stdlib module spec.

use super::super::prelude::*;

/// The per-language codec accelerators: each exposes `getcodec(name)`, the
/// entry point `encodings/*.py` uses to obtain a codec object.
pub static _CODECS_CN: ModuleSpec = ModuleSpec {
    name: "_codecs_cn",
    functions: &[f("getcodec", 1, 1, Type::Any)],
    constants: &[],
};

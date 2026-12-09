//! `_bz2` stdlib module spec.

use super::super::prelude::*;

/// `_bz2`: the libbz2 codec classes and their native method bodies. No module
/// constants are exposed.
pub static _BZ2: ModuleSpec = ModuleSpec {
    name: "_bz2",
    functions: &[
        kw("BZ2Compressor", 0, 1, Type::Any, &["compresslevel"]),
        f("BZ2Decompressor", 0, 0, Type::Any),
        f("_bz2_compress", 2, 2, Type::Bytes),
        f("_bz2_flush", 1, 1, Type::Bytes),
        f("_bz2_decompress", 2, 3, Type::Bytes),
        f("_bz2_compressor_init", 1, 2, Type::None),
        f("_bz2_decompressor_init", 1, 1, Type::None),
    ],
    constants: &[],
};

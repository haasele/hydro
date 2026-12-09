//! `_lzma` stdlib module spec.

use super::super::prelude::*;

/// `_lzma`: the liblzma codec classes, filter helpers and the format/check
/// constants.
pub static _LZMA: ModuleSpec = ModuleSpec {
    name: "_lzma",
    functions: &[
        kw(
            "LZMACompressor",
            0,
            4,
            Type::Any,
            &["format", "check", "preset", "filters"],
        ),
        kw(
            "LZMADecompressor",
            0,
            3,
            Type::Any,
            &["format", "memlimit", "filters"],
        ),
        f("_lzma_compress", 2, 2, Type::Bytes),
        f("_lzma_flush", 1, 1, Type::Bytes),
        f("_lzma_decompress", 2, 3, Type::Bytes),
        f("_lzma_compressor_init", 1, 5, Type::None),
        f("_lzma_decompressor_init", 1, 4, Type::None),
        f("is_check_supported", 1, 1, Type::Bool),
        f("_encode_filter_properties", 1, 1, Type::Bytes),
        f("_decode_filter_properties", 2, 2, Type::Any),
    ],
    constants: &[
        c("LZMAError", Type::Any),
        c("FORMAT_AUTO", Type::Int),
        c("FORMAT_XZ", Type::Int),
        c("FORMAT_ALONE", Type::Int),
        c("FORMAT_RAW", Type::Int),
        c("CHECK_NONE", Type::Int),
        c("CHECK_CRC32", Type::Int),
        c("CHECK_CRC64", Type::Int),
        c("CHECK_SHA256", Type::Int),
        c("CHECK_ID_MAX", Type::Int),
        c("CHECK_UNKNOWN", Type::Int),
        c("FILTER_LZMA1", Type::Int),
        c("FILTER_LZMA2", Type::Int),
        c("FILTER_DELTA", Type::Int),
        c("FILTER_X86", Type::Int),
        c("FILTER_POWERPC", Type::Int),
        c("FILTER_IA64", Type::Int),
        c("FILTER_ARM", Type::Int),
        c("FILTER_ARMTHUMB", Type::Int),
        c("FILTER_SPARC", Type::Int),
        c("MF_HC3", Type::Int),
        c("MF_HC4", Type::Int),
        c("MF_BT2", Type::Int),
        c("MF_BT3", Type::Int),
        c("MF_BT4", Type::Int),
        c("MODE_FAST", Type::Int),
        c("MODE_NORMAL", Type::Int),
        c("PRESET_DEFAULT", Type::Int),
        c("PRESET_EXTREME", Type::Int),
    ],
};

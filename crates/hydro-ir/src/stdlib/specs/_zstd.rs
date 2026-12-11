//! `_zstd` stdlib module spec.

use super::super::prelude::*;

/// `_zstd`: the compiled Zstandard codec behind `compression.zstd`. The
/// `Zstd*` classes are cached class values; the `_zstd_*` entries are their
/// native method/descriptor bodies (receiver included in the arity).
pub static _ZSTD: ModuleSpec = ModuleSpec {
    name: "_zstd",
    functions: &[
        f("get_frame_size", 1, 1, Type::Int),
        f("get_frame_info", 1, 1, Type::Tuple),
        f("train_dict", 3, 3, Type::Bytes),
        f("finalize_dict", 5, 5, Type::Bytes),
        // `get_param_bounds($module, /, parameter, is_compress)`.
        kw(
            "get_param_bounds",
            2,
            2,
            Type::Tuple,
            &["parameter", "is_compress"],
        ),
        f("set_parameter_types", 2, 2, Type::Any),
        f("_zstd_compressor_init", 1, 4, Type::Any),
        f("_zstd_compress", 2, 3, Type::Bytes),
        f("_zstd_flush", 1, 2, Type::Bytes),
        f("_zstd_set_pledged_input_size", 2, 2, Type::Any),
        f("_zstd_decompressor_init", 1, 3, Type::Any),
        f("_zstd_decompress", 2, 3, Type::Bytes),
        f("_zstd_dict_init", 2, 3, Type::Any),
        f("_zstd_dict_content", 1, 1, Type::Any),
        f("_zstd_dict_id", 1, 1, Type::Int),
        f("_zstd_dict_digested", 1, 1, Type::Tuple),
        f("_zstd_dict_undigested", 1, 1, Type::Tuple),
        f("_zstd_dict_prefix", 1, 1, Type::Tuple),
        f("_zstd_dict_repr", 1, 1, Type::Str),
    ],
    constants: &[
        c("ZstdCompressor", Type::Any),
        c("ZstdDecompressor", Type::Any),
        c("ZstdDict", Type::Any),
        c("ZstdError", Type::Any),
        c("zstd_version", Type::Str),
        c("zstd_version_number", Type::Int),
        c("ZSTD_CLEVEL_DEFAULT", Type::Int),
        c("ZSTD_DStreamOutSize", Type::Int),
        c("ZSTD_c_compressionLevel", Type::Int),
        c("ZSTD_c_windowLog", Type::Int),
        c("ZSTD_c_hashLog", Type::Int),
        c("ZSTD_c_chainLog", Type::Int),
        c("ZSTD_c_searchLog", Type::Int),
        c("ZSTD_c_minMatch", Type::Int),
        c("ZSTD_c_targetLength", Type::Int),
        c("ZSTD_c_strategy", Type::Int),
        c("ZSTD_c_enableLongDistanceMatching", Type::Int),
        c("ZSTD_c_ldmHashLog", Type::Int),
        c("ZSTD_c_ldmMinMatch", Type::Int),
        c("ZSTD_c_ldmBucketSizeLog", Type::Int),
        c("ZSTD_c_ldmHashRateLog", Type::Int),
        c("ZSTD_c_contentSizeFlag", Type::Int),
        c("ZSTD_c_checksumFlag", Type::Int),
        c("ZSTD_c_dictIDFlag", Type::Int),
        c("ZSTD_c_nbWorkers", Type::Int),
        c("ZSTD_c_jobSize", Type::Int),
        c("ZSTD_c_overlapLog", Type::Int),
        c("ZSTD_d_windowLogMax", Type::Int),
        c("ZSTD_fast", Type::Int),
        c("ZSTD_dfast", Type::Int),
        c("ZSTD_greedy", Type::Int),
        c("ZSTD_lazy", Type::Int),
        c("ZSTD_lazy2", Type::Int),
        c("ZSTD_btlazy2", Type::Int),
        c("ZSTD_btopt", Type::Int),
        c("ZSTD_btultra", Type::Int),
        c("ZSTD_btultra2", Type::Int),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn zstd_specs_are_registered() {
        for (name, min, max, ret) in [
            ("get_frame_size", 1, 1, Type::Int),
            ("get_frame_info", 1, 1, Type::Tuple),
            ("train_dict", 3, 3, Type::Bytes),
            ("finalize_dict", 5, 5, Type::Bytes),
            ("get_param_bounds", 2, 2, Type::Tuple),
            ("set_parameter_types", 2, 2, Type::Any),
            ("_zstd_compressor_init", 1, 4, Type::Any),
            ("_zstd_compress", 2, 3, Type::Bytes),
            ("_zstd_flush", 1, 2, Type::Bytes),
            ("_zstd_set_pledged_input_size", 2, 2, Type::Any),
            ("_zstd_decompressor_init", 1, 3, Type::Any),
            ("_zstd_decompress", 2, 3, Type::Bytes),
            ("_zstd_dict_init", 2, 3, Type::Any),
            ("_zstd_dict_content", 1, 1, Type::Any),
            ("_zstd_dict_id", 1, 1, Type::Int),
            ("_zstd_dict_digested", 1, 1, Type::Tuple),
            ("_zstd_dict_undigested", 1, 1, Type::Tuple),
            ("_zstd_dict_prefix", 1, 1, Type::Tuple),
            ("_zstd_dict_repr", 1, 1, Type::Str),
        ] {
            let spec = function("_zstd", name).unwrap_or_else(|| panic!("_zstd.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        for name in [
            "ZstdCompressor",
            "ZstdDecompressor",
            "ZstdDict",
            "ZstdError",
        ] {
            assert_eq!(
                constant("_zstd", name).expect(name).ty,
                Type::Any,
                "_zstd.{name}"
            );
        }
        assert_eq!(
            constant("_zstd", "zstd_version").expect("zstd_version").ty,
            Type::Str
        );
        for name in [
            "zstd_version_number",
            "ZSTD_CLEVEL_DEFAULT",
            "ZSTD_DStreamOutSize",
            "ZSTD_c_compressionLevel",
            "ZSTD_c_strategy",
            "ZSTD_d_windowLogMax",
            "ZSTD_fast",
            "ZSTD_btultra2",
        ] {
            assert_eq!(
                constant("_zstd", name).expect(name).ty,
                Type::Int,
                "_zstd.{name}"
            );
        }
    }
}

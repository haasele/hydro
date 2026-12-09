//! `zlib` stdlib module spec.

use super::super::prelude::*;

/// `zlib`: real zlib-format compression through the system `libz`.
///
/// The public functions and constants mirror CPython 3.14. The `_zlib_*`
/// entries are the native method bodies of the `Compress`/`Decompress`
/// classes; they are internal hooks, validated through this table like every
/// other native callable.
pub static ZLIB: ModuleSpec = ModuleSpec {
    name: "zlib",
    functions: &[
        kw("compress", 1, 3, Type::Bytes, &["data", "level", "wbits"]),
        kw(
            "decompress",
            1,
            3,
            Type::Bytes,
            &["data", "wbits", "bufsize"],
        ),
        kw("crc32", 1, 2, Type::Int, &["data", "value"]),
        kw("adler32", 1, 2, Type::Int, &["data", "value"]),
        kw(
            "compressobj",
            0,
            6,
            Type::Any,
            &["level", "method", "wbits", "memLevel", "strategy", "zdict"],
        ),
        kw("decompressobj", 0, 2, Type::Any, &["wbits", "zdict"]),
        // `Compress` / `Decompress` native method bodies.
        f("_zlib_compress", 2, 2, Type::Bytes),
        f("_zlib_flush", 1, 2, Type::Bytes),
        f("_zlib_copy", 1, 1, Type::Any),
        f("_zlib_decompress", 2, 3, Type::Bytes),
        f("_zlib_decompress_flush", 1, 2, Type::Bytes),
        f("_zlib_decompress_copy", 1, 1, Type::Any),
    ],
    constants: &[
        c("error", Type::Any),
        c("Z_NO_COMPRESSION", Type::Int),
        c("Z_BEST_SPEED", Type::Int),
        c("Z_BEST_COMPRESSION", Type::Int),
        c("Z_DEFAULT_COMPRESSION", Type::Int),
        c("DEFLATED", Type::Int),
        c("DEF_BUF_SIZE", Type::Int),
        c("DEF_MEM_LEVEL", Type::Int),
        c("MAX_WBITS", Type::Int),
        c("Z_DEFAULT_STRATEGY", Type::Int),
        c("Z_FILTERED", Type::Int),
        c("Z_HUFFMAN_ONLY", Type::Int),
        c("Z_RLE", Type::Int),
        c("Z_FIXED", Type::Int),
        c("Z_NO_FLUSH", Type::Int),
        c("Z_PARTIAL_FLUSH", Type::Int),
        c("Z_SYNC_FLUSH", Type::Int),
        c("Z_FULL_FLUSH", Type::Int),
        c("Z_FINISH", Type::Int),
        c("Z_BLOCK", Type::Int),
        c("Z_TREES", Type::Int),
        c("Z_OK", Type::Int),
        c("Z_STREAM_END", Type::Int),
        c("Z_NEED_DICT", Type::Int),
        c("Z_ERRNO", Type::Int),
        c("Z_STREAM_ERROR", Type::Int),
        c("Z_DATA_ERROR", Type::Int),
        c("Z_MEM_ERROR", Type::Int),
        c("Z_BUF_ERROR", Type::Int),
        c("Z_VERSION_ERROR", Type::Int),
        c("ZLIB_VERSION", Type::Str),
        c("ZLIB_RUNTIME_VERSION", Type::Str),
        // `_ZlibDecompressor`: the raw decompressor class `gzip` uses as its
        // `_decomp_factory` (`_ZlibDecompressor(wbits=-MAX_WBITS)`). It is a
        // class value, not a module function, so calls take the class
        // construction path.
        c("_ZlibDecompressor", Type::Any),
        // `_ZlibCompressor`: the mirror incremental-compression class, also
        // routed by the runtime module.
        c("_ZlibCompressor", Type::Any),
    ],
};


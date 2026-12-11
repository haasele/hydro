//! `codecs` stdlib module spec.

use super::super::prelude::*;

/// `codecs`: the pure-Python wrapper surface over the native `_codecs`
/// registry. `lookup` is the same native implementation the accelerator
/// exports; the byte-order marks carry their real CPython values.
pub static CODECS: ModuleSpec = ModuleSpec {
    name: "codecs",
    functions: &[
        f("lookup", 1, 1, Type::Any),
        // `encode(obj, encoding='utf-8', errors='strict')` and
        // `decode(obj, encoding='utf-8', errors='strict')`.
        f("encode", 1, 3, Type::Bytes),
        f("decode", 1, 3, Type::Str),
        // The codec-search registry. `register` takes a callable search
        // function; `unregister` removes matching callables.
        f("register", 1, 1, Type::None),
        f("unregister", 1, 1, Type::None),
        // The error-handler registry.
        f("register_error", 2, 2, Type::None),
        f("lookup_error", 1, 1, Type::Any),
        // The built-in error handlers (`ignore_errors` / `strict_errors` /
        // `replace_errors` and their transliteration variants).
        f("ignore_errors", 1, 1, Type::None),
        f("strict_errors", 1, 1, Type::Any),
        f("replace_errors", 1, 1, Type::Any),
        f("xmlcharrefreplace_errors", 1, 1, Type::Any),
        f("backslashreplace_errors", 1, 1, Type::Any),
        f("surrogatepass_errors", 1, 1, Type::Any),
        f("namereplace_errors", 1, 1, Type::Any),
        // `escape_decode(data, errors='strict')`: the `unicode_escape` /
        // `raw_unicode_escape` decoder shared with `_codecs`.
        f("escape_decode", 1, 2, Type::Tuple),
        f("getreader", 1, 1, Type::Function),
        f("getwriter", 1, 1, Type::Function),
        // `getdecoder(encoding)`/`getencoder(encoding)`: the matching
        // `CodecInfo` member, used by pandas' string accessors.
        f("getdecoder", 1, 1, Type::Function),
        f("getencoder", 1, 1, Type::Function),
        // `getincrementaldecoder`/`getincrementalencoder`: the incremental
        // codec classes used by `io.TextIOWrapper`.
        f("getincrementaldecoder", 1, 1, Type::Any),
        f("getincrementalencoder", 1, 1, Type::Any),
        // `iterencode`/`iterdecode`: streaming (generator) codecs.
        kw_dynamic(
            "iterencode",
            2,
            3,
            Type::Any,
            &["iterator", "encoding", "errors"],
        ),
        kw_dynamic(
            "iterdecode",
            2,
            3,
            Type::Any,
            &["iterator", "encoding", "errors"],
        ),
        // `open(filename, mode='r', encoding=None, errors='strict',
        // buffering=-1)`: the transparent encoded-file wrapper.
        kw(
            "open",
            1,
            5,
            Type::Any,
            &["filename", "mode", "encoding", "errors", "buffering"],
        ),
        // The `surrogateescape` error handler (the other built-ins are above).
        f("surrogateescape_errors", 1, 1, Type::Any),
        // Encoding/decoding entry points CPython exposes from `_codecs`.
        f("readbuffer_encode", 1, 2, Type::Bytes),
        // The single-byte accelerator entry points `Lib/codecs.py` re-exports
        // from `_codecs`.
        f("latin_1_encode", 1, 2, Type::Tuple),
        f("latin_1_decode", 1, 2, Type::Tuple),
        f("ascii_encode", 1, 2, Type::Tuple),
        f("ascii_decode", 1, 2, Type::Tuple),
        f("escape_encode", 1, 2, Type::Tuple),
        f("utf_7_encode", 1, 2, Type::Bytes),
        f("utf_7_decode", 1, 2, Type::Tuple),
        f("utf_8_encode", 1, 1, Type::Bytes),
        f("utf_8_decode", 1, 3, Type::Tuple),
        f("utf_16_encode", 1, 3, Type::Bytes),
        f("utf_16_decode", 1, 3, Type::Tuple),
        f("utf_16_ex_decode", 1, 4, Type::Tuple),
        f("utf_16_le_encode", 1, 2, Type::Bytes),
        f("utf_16_le_decode", 1, 3, Type::Tuple),
        f("utf_16_be_encode", 1, 2, Type::Bytes),
        f("utf_16_be_decode", 1, 3, Type::Tuple),
        f("utf_32_encode", 1, 3, Type::Bytes),
        f("utf_32_decode", 1, 3, Type::Tuple),
        f("utf_32_ex_decode", 1, 4, Type::Tuple),
        f("utf_32_le_encode", 1, 2, Type::Bytes),
        f("utf_32_le_decode", 1, 3, Type::Tuple),
        f("utf_32_be_encode", 1, 2, Type::Bytes),
        f("utf_32_be_decode", 1, 3, Type::Tuple),
        f("unicode_escape_encode", 1, 2, Type::Bytes),
        f("unicode_escape_decode", 1, 2, Type::Tuple),
        f("raw_unicode_escape_encode", 1, 2, Type::Bytes),
        f("raw_unicode_escape_decode", 1, 2, Type::Tuple),
        f("charmap_encode", 1, 3, Type::Tuple),
        f("charmap_decode", 1, 3, Type::Tuple),
        f("charmap_build", 1, 1, Type::Dict),
        // `make_identity_dict(rng)` / `make_encoding_map(decoding_map)`.
        f("make_identity_dict", 1, 1, Type::Dict),
        f("make_encoding_map", 1, 1, Type::Dict),
    ],
    constants: &[
        // `CodecInfo(encode, decode, streamreader=None, streamwriter=None,
        // incrementalencoder=None, incrementaldecoder=None, name=None, *,
        // _is_text_encoding=None)`: the registry-entry class `encodings`
        // constructs and checks with `isinstance`.
        c("CodecInfo", Type::Any),
        c("StreamReader", Type::Any),
        c("StreamWriter", Type::Any),
        c("StreamReaderWriter", Type::Any),
        c("StreamRecoder", Type::Any),
        c("IncrementalEncoder", Type::Any),
        c("IncrementalDecoder", Type::Any),
        c("BOM_UTF8", Type::Bytes),
        c("BOM_UTF16_LE", Type::Bytes),
        c("BOM_UTF16_BE", Type::Bytes),
        c("BOM_UTF32_LE", Type::Bytes),
        c("BOM_UTF32_BE", Type::Bytes),
        c("BOM_LE", Type::Bytes),
        c("BOM_BE", Type::Bytes),
        c("BOM", Type::Bytes),
        // The remaining public classes and the export list.
        c("Codec", Type::Any),
        c("BufferedIncrementalEncoder", Type::Any),
        c("BufferedIncrementalDecoder", Type::Any),
        c("EncodedFile", Type::Any),
        c("__all__", Type::List),
    ],
};

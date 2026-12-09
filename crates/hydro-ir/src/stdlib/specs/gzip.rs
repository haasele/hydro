//! `gzip` stdlib module spec.

use super::super::prelude::*;

/// `gzip`: RFC 1952 gzip compression over the `zlib` primitive.
pub static GZIP: ModuleSpec = ModuleSpec {
    name: "gzip",
    functions: &[
        // `open(filename, mode='rb', compresslevel=9, *, encoding=None,
        // errors=None, newline=None)`.
        kw(
            "open",
            1,
            6,
            Type::Any,
            &[
                "filename",
                "mode",
                "compresslevel",
                "encoding",
                "errors",
                "newline",
            ],
        ),
        // `compress(data, compresslevel=9, *, mtime=0)` / `decompress(data)`.
        kw(
            "compress",
            1,
            3,
            Type::Bytes,
            &["data", "compresslevel", "mtime"],
        ),
        f("decompress", 1, 1, Type::Bytes),
        // `_read_gzip_header(fp)`: `(magic, method, flags, mtime)`.
        f("_read_gzip_header", 1, 1, Type::Tuple),
        f("_read_exact", 2, 2, Type::Bytes),
    ],
    constants: &[
        c("BadGzipFile", Type::Any),
        c("GzipFile", Type::Any),
        // Header flag bits and the binary/text mode strings.
        c("FTEXT", Type::Int),
        c("FHCRC", Type::Int),
        c("FEXTRA", Type::Int),
        c("FNAME", Type::Int),
        c("FCOMMENT", Type::Int),
        c("READ", Type::Str),
        c("WRITE", Type::Str),
        c("READ_BUFFER_SIZE", Type::Int),
        c("__all__", Type::List),
    ],
};

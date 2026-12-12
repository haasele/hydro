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
        // Native method bodies of the `GzipFile` class. The leading `self` is
        // part of the arity, and the dotted spelling keeps them out of the
        // module namespace (`vars(gzip)`). `__init__` is the initializer the
        // class call runs, so it declares the class's parameter names: a
        // keyword call (`gzip.GzipFile(fileobj=...)`) binds through it.
        kw(
            "GzipFile.__init__",
            1,
            6,
            Type::None,
            &["self", "filename", "mode", "compresslevel", "fileobj", "mtime"],
        ),
        f("GzipFile.read", 1, 2, Type::Bytes),
        f("GzipFile.read1", 1, 2, Type::Bytes),
        f("GzipFile.readline", 1, 2, Type::Bytes),
        f("GzipFile.readlines", 1, 2, Type::List),
        f("GzipFile.peek", 1, 2, Type::Bytes),
        f("GzipFile.readinto", 2, 2, Type::Int),
        f("GzipFile.readinto1", 2, 2, Type::Int),
        f("GzipFile.write", 2, 2, Type::Int),
        f("GzipFile.writelines", 2, 2, Type::Any),
        f("GzipFile.flush", 1, 2, Type::Any),
        f("GzipFile.seek", 2, 3, Type::Int),
        f("GzipFile.tell", 1, 1, Type::Int),
        f("GzipFile.close", 1, 1, Type::Any),
        f("GzipFile.fileno", 1, 1, Type::Int),
        f("GzipFile.readable", 1, 1, Type::Any),
        f("GzipFile.writable", 1, 1, Type::Any),
        f("GzipFile.seekable", 1, 1, Type::Any),
        f("GzipFile.__enter__", 1, 1, Type::Any),
        f("GzipFile.__exit__", 1, 4, Type::Any),
        f("GzipFile.__repr__", 1, 1, Type::Str),
    ],
    constants: &[
        c("BadGzipFile", Type::Any),
        // `GzipFile` is a class value, not a constructor function: CPython's
        // `xmlrpc.client` uses it as a base class
        // (`class GzipDecodedResponse(gzip.GzipFile if gzip else object)`), and
        // only a class object satisfies `__build_class__`. A dynamically typed
        // constant keeps calls working (they lower through the runtime class
        // path, which runs the `__init__` method above).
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

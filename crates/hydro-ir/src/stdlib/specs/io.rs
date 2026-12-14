//! `io` stdlib module spec.

use super::super::prelude::*;

pub static IO: ModuleSpec = ModuleSpec {
    name: "io",
    functions: &IO_FUNCTIONS,
    constants: &[
        c("IOBase", Type::Any),
        // CPython's raw-stream base; `FileIO` derives from it.
        c("RawIOBase", Type::Any),
        c("TextIOBase", Type::Any),
        c("BufferedIOBase", Type::Any),
        c("UnsupportedOperation", Type::Any),
        // `io.BufferedRWPair(reader, writer)`: a read/write pair over two raw
        // streams.
        c("BufferedRWPair", Type::Any),
        // `io.BlockingIOError` is the builtin `BlockingIOError` class; CPython
        // re-exports it from `_io` because non-blocking streams raise it.
        c("BlockingIOError", Type::Any),
        // `io.Reader`/`io.Writer` are the ABCs from `Lib/io.py`;
        // `typing_extensions` uses them as its generic I/O protocols.
        c("Reader", Type::Any),
        c("Writer", Type::Any),
        // `seek` whence values shared with `os.SEEK_*`.
        c("SEEK_SET", Type::Int),
        c("SEEK_CUR", Type::Int),
        c("SEEK_END", Type::Int),
        c("SEEK_DATA", Type::Int),
        c("SEEK_HOLE", Type::Int),
        // The exported name list and the default `BufferedReader`/Writer
        // buffer size.
        c("__all__", Type::List),
        c("DEFAULT_BUFFER_SIZE", Type::Int),
    ],
};

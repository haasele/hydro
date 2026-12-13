//! `mmap` stdlib module spec.

use super::super::prelude::*;

/// `mmap`: real memory-mapped files through the platform `mmap`.
///
/// The `_mmap_*` entries are the native method bodies of the `mmap.mmap`
/// class (arity includes `self`); they are internal hooks, validated through
/// this table like every other native callable.
pub static MMAP: ModuleSpec = ModuleSpec {
    name: "mmap",
    functions: &[
        // The Windows spelling accepts `tagname=` (the POSIX runtime ignores
        // it); declaring it keeps cross-platform stdlib sources compilable.
        kw(
            "mmap",
            2,
            8,
            Type::Any,
            &[
                "fileno", "length", "flags", "prot", "access", "offset", "trackfd", "tagname",
            ],
        ),
        kw(
            "_mmap_init",
            3,
            9,
            Type::None,
            &[
                "self", "fileno", "length", "flags", "prot", "access", "offset", "trackfd",
                "tagname",
            ],
        ),
        f("_mmap_close", 1, 1, Type::None),
        f("_mmap_read", 1, 2, Type::Bytes),
        f("_mmap_read_byte", 1, 1, Type::Int),
        f("_mmap_readline", 1, 1, Type::Bytes),
        f("_mmap_write", 2, 2, Type::Int),
        f("_mmap_write_byte", 2, 2, Type::None),
        f("_mmap_seek", 2, 3, Type::Int),
        f("_mmap_seekable", 1, 1, Type::Bool),
        f("_mmap_tell", 1, 1, Type::Int),
        f("_mmap_size", 1, 1, Type::Int),
        f("_mmap_flush", 1, 3, Type::None),
        f("_mmap_resize", 2, 2, Type::None),
        f("_mmap_move", 4, 4, Type::None),
        f("_mmap_find", 2, 4, Type::Int),
        f("_mmap_rfind", 2, 4, Type::Int),
        f("_mmap_getitem", 2, 2, Type::Any),
        f("_mmap_setitem", 3, 3, Type::None),
        f("_mmap_len", 1, 1, Type::Int),
        f("_mmap_enter", 1, 1, Type::Any),
        f("_mmap_exit", 1, 4, Type::None),
        f("_mmap_repr", 1, 1, Type::Str),
    ],
    constants: &[
        c("ACCESS_DEFAULT", Type::Int),
        c("ACCESS_READ", Type::Int),
        c("ACCESS_WRITE", Type::Int),
        c("ACCESS_COPY", Type::Int),
        c("ALLOCATIONGRANULARITY", Type::Int),
        c("PAGESIZE", Type::Int),
        c("MAP_SHARED", Type::Int),
        c("MAP_PRIVATE", Type::Int),
        c("MAP_ANONYMOUS", Type::Int),
        c("PROT_READ", Type::Int),
        c("PROT_WRITE", Type::Int),
        c("error", Type::Any),
    ],
};

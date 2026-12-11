//! `_posixshmem` stdlib module spec.

use super::super::prelude::*;

/// `_posixshmem`: the POSIX shared-memory helpers `multiprocessing.shared_memory`
/// and `multiprocessing.resource_tracker` import on Unix.
///
/// `shm_open(path, flags, mode=0o777, *, dir_fd=None)` returns a file
/// descriptor for the named shared-memory object and `shm_unlink(path, *,
/// dir_fd=None)` removes its name. Both take the name as a string beginning
/// with `/`, like CPython's `Modules/_posixshmem.c`.
pub static _POSIXSHMEM: ModuleSpec = ModuleSpec {
    name: "_posixshmem",
    functions: &[
        kw(
            "shm_open",
            2,
            4,
            Type::Int,
            &["path", "flags", "mode", "dir_fd"],
        ),
        kw("shm_unlink", 1, 2, Type::None, &["path", "dir_fd"]),
    ],
    constants: &[],
};

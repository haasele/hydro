//! `fcntl` stdlib module spec.

use super::super::prelude::*;

/// `fcntl`: descriptor control, advisory locks and `ioctl`. The commands are
/// integer constants from the platform C library.
pub static FCNTL: ModuleSpec = ModuleSpec {
    name: "fcntl",
    functions: &[
        f("fcntl", 2, 3, Type::Any),
        f("ioctl", 2, 4, Type::Any),
        f("flock", 2, 2, Type::None),
        f("lockf", 2, 5, Type::None),
    ],
    constants: &[
        c("F_DUPFD", Type::Int),
        c("F_GETFD", Type::Int),
        c("F_SETFD", Type::Int),
        c("F_GETFL", Type::Int),
        c("F_SETFL", Type::Int),
        c("F_GETLK", Type::Int),
        c("F_SETLK", Type::Int),
        c("F_SETLKW", Type::Int),
        // `struct flock` lock types.
        c("F_RDLCK", Type::Int),
        c("F_WRLCK", Type::Int),
        c("F_UNLCK", Type::Int),
        c("F_GETOWN", Type::Int),
        // Linux exposes the STREAMS push operation even though it fails at
        // runtime; `pty` imports it unconditionally.
        c("I_PUSH", Type::Int),
        c("F_SETOWN", Type::Int),
        // Linux/Android extras beyond the portable set.
        c("F_GETSIG", Type::Int),
        c("F_SETSIG", Type::Int),
        c("F_SETLEASE", Type::Int),
        c("F_GETLEASE", Type::Int),
        c("F_NOTIFY", Type::Int),
        c("F_DUPFD_CLOEXEC", Type::Int),
        c("F_SETPIPE_SZ", Type::Int),
        c("F_GETPIPE_SZ", Type::Int),
        c("F_ADD_SEALS", Type::Int),
        c("F_GET_SEALS", Type::Int),
        // Descriptor flag and `flock(2)` operation bits.
        c("FD_CLOEXEC", Type::Int),
        c("LOCK_SH", Type::Int),
        c("LOCK_EX", Type::Int),
        c("LOCK_NB", Type::Int),
        c("LOCK_UN", Type::Int),
    ],
};

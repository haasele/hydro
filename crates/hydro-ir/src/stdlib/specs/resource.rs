//! `resource` stdlib module spec.

use super::super::prelude::*;

/// `resource`: process resource limits and usage. `getrlimit` returns the
/// `(soft, hard)` pair and `getrusage` a `struct_rusage` namespace; every
/// constant is an integer selector or limit value.
pub static RESOURCE: ModuleSpec = ModuleSpec {
    name: "resource",
    functions: &[
        f("getrlimit", 1, 1, Type::Tuple),
        f("setrlimit", 2, 2, Type::None),
        f("getrusage", 1, 1, Type::Any),
        f("getpagesize", 0, 0, Type::Int),
    ],
    constants: &[
        c("RLIM_INFINITY", Type::Int),
        // Limits available on every supported Unix.
        c("RLIMIT_CPU", Type::Int),
        c("RLIMIT_FSIZE", Type::Int),
        c("RLIMIT_DATA", Type::Int),
        c("RLIMIT_STACK", Type::Int),
        c("RLIMIT_CORE", Type::Int),
        c("RLIMIT_RSS", Type::Int),
        c("RLIMIT_NPROC", Type::Int),
        c("RLIMIT_NOFILE", Type::Int),
        c("RLIMIT_MEMLOCK", Type::Int),
        c("RLIMIT_AS", Type::Int),
        // Linux/Android extras.
        c("RLIMIT_LOCKS", Type::Int),
        c("RLIMIT_SIGPENDING", Type::Int),
        c("RLIMIT_MSGQUEUE", Type::Int),
        c("RLIMIT_NICE", Type::Int),
        c("RLIMIT_RTPRIO", Type::Int),
        c("RLIMIT_RTTIME", Type::Int),
        // `getrusage` selectors.
        c("RUSAGE_SELF", Type::Int),
        c("RUSAGE_CHILDREN", Type::Int),
        c("RUSAGE_THREAD", Type::Int),
    ],
};

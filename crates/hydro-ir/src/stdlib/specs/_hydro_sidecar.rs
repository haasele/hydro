//! `_hydro_sidecar` stdlib module spec.

use super::super::prelude::*;

/// `_hydro_sidecar`: native transport for foreign-runtime sidecar workers.
///
/// A sidecar is a child process speaking a length-prefixed binary protocol on
/// stdin/stdout. `spawn(program, args=None)` launches it and performs the
/// protocol handshake; the returned handle is a capsule-backed worker reused by
/// `call(handle, method, *args)`. `restart` relaunches a worker, `close`
/// terminates it and `alive` reports whether it is still running. The protocol
/// constants are exposed as module constants.
pub static HYDRO_SIDECAR: ModuleSpec = ModuleSpec {
    name: "_hydro_sidecar",
    functions: &[
        f("spawn", 1, 2, Type::Any),
        f("call", 2, usize::MAX, Type::Any),
        f("restart", 1, 1, Type::None),
        f("close", 1, 1, Type::None),
        f("alive", 1, 1, Type::Bool),
    ],
    constants: &[c("PROTOCOL_VERSION", Type::Int), c("MAX_FRAME", Type::Int)],
};

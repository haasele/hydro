//! `socket` stdlib module spec.

use super::super::prelude::*;

// The function and constant tables are shared with the `_socket` accelerator
// alias. `SocketType` is the class `type()` reports for a socket; the
// exception names materialise as class values in the runtime with CPython
// 3.14's inheritance: `error` is `OSError`, `timeout` is `TimeoutError`, and
// `gaierror`/`herror` are `OSError` subclasses.

/// `socket`: the BSD socket API.
pub static SOCKET: ModuleSpec = ModuleSpec {
    name: "socket",
    functions: &SOCKET_FUNCTIONS,
    constants: &SOCKET_CONSTANTS,
};

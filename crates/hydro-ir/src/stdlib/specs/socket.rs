//! `socket` stdlib module spec.

use super::super::prelude::*;

// The function and constant tables are shared with the `_socket` accelerator
// alias. `SocketType` is the class `type()` reports for a socket; `error`,
// `gaierror` and `timeout` are exception classes. Hydro has one tagged
// `OSError` family for socket failures (including resolver and timeout
// errors), so all three names resolve to that class.

/// `socket`: the BSD socket API.
pub static SOCKET: ModuleSpec = ModuleSpec {
    name: "socket",
    functions: &SOCKET_FUNCTIONS,
    constants: &SOCKET_CONSTANTS,
};

//! `_socket` stdlib module spec.

use super::super::prelude::*;

/// `_socket`: CPython's C accelerator.
///
/// pydantic/typing_extensions import it directly (`import _socket;
/// getattr(_socket, "CAPI", None)`), so it is a real native module with the
/// same surface as `socket` and no fake `CAPI` capsule.
pub static _SOCKET: ModuleSpec = ModuleSpec {
    name: "_socket",
    functions: &SOCKET_FUNCTIONS,
    constants: &SOCKET_CONSTANTS,
};

//! `http` supplemental call specs.
//!
//! `http.HTTPStatus` is a native `IntEnum`-shaped class; its member methods are
//! arity-only specs looked up through the directory's `function_spec` hook.

use super::*;

/// The names the central spec table does not declare.
static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "HTTPStatus.__init__",
        native_member("HTTPStatus.__init__", 2, 2),
    ),
    (
        "HTTPStatus.__repr__",
        native_member("HTTPStatus.__repr__", 1, 1),
    ),
    (
        "HTTPStatus.__str__",
        native_member("HTTPStatus.__str__", 1, 1),
    ),
    (
        "HTTPStatus.is_informational",
        native_member("HTTPStatus.is_informational", 1, 1),
    ),
    (
        "HTTPStatus.is_success",
        native_member("HTTPStatus.is_success", 1, 1),
    ),
    (
        "HTTPStatus.is_redirection",
        native_member("HTTPStatus.is_redirection", 1, 1),
    ),
    (
        "HTTPStatus.is_client_error",
        native_member("HTTPStatus.is_client_error", 1, 1),
    ),
    (
        "HTTPStatus.is_server_error",
        native_member("HTTPStatus.is_server_error", 1, 1),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

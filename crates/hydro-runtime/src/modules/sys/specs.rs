//! Supplemental call specs for `sys` values the central spec table does not
//! declare.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_monitoring_register_callback",
        native_member("_monitoring_register_callback", 3, 3),
    ),
    (
        "_monitoring_use_tool_id",
        native_member("_monitoring_use_tool_id", 2, 2),
    ),
    (
        "_monitoring_free_tool_id",
        native_member("_monitoring_free_tool_id", 1, 1),
    ),
    (
        "_monitoring_clear_tool_id",
        native_member("_monitoring_clear_tool_id", 1, 1),
    ),
    (
        "_monitoring_get_tool",
        native_member("_monitoring_get_tool", 1, 1),
    ),
    (
        "_monitoring_set_events",
        native_member("_monitoring_set_events", 2, 2),
    ),
    (
        "_monitoring_get_events",
        native_member("_monitoring_get_events", 1, 1),
    ),
    (
        "_monitoring_set_local_events",
        native_member("_monitoring_set_local_events", 3, 3),
    ),
    (
        "_monitoring_get_local_events",
        native_member("_monitoring_get_local_events", 2, 2),
    ),
    (
        "_monitoring_restart_events",
        native_member("_monitoring_restart_events", 0, 0),
    ),
    (
        "_current_frames",
        stdlib::FunctionSpec {
            name: "_current_frames",
            min_args: 0,
            max_args: 0,
            ret: hydro_ir::Type::Dict,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "_jit.is_enabled",
        native_member_ret("_jit.is_enabled", 0, 0, hydro_ir::Type::Bool),
    ),
    ("exception", native_member("exception", 0, 0)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

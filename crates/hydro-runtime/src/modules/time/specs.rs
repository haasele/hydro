//! Supplemental `FunctionSpec` table for the native `time.struct_time` methods.
//!
//! The central spec cannot express these member entries, so they are looked
//! up through the directory's `function_spec` hook.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_struct_time_init",
        native_member("_struct_time_init", 1, 2),
    ),
    (
        "_struct_time_len",
        native_member("_struct_time_len", 1, 1),
    ),
    (
        "_struct_time_getitem",
        native_member("_struct_time_getitem", 2, 2),
    ),
    (
        "_struct_time_iter",
        native_member("_struct_time_iter", 1, 1),
    ),
    (
        "_struct_time_repr",
        native_member("_struct_time_repr", 1, 1),
    ),
    (
        "_struct_time_eq",
        native_member("_struct_time_eq", 2, 2),
    ),
    (
        "_struct_time_lt",
        native_member("_struct_time_lt", 2, 2),
    ),
    (
        "_struct_time_le",
        native_member("_struct_time_le", 2, 2),
    ),
    (
        "_struct_time_gt",
        native_member("_struct_time_gt", 2, 2),
    ),
    (
        "_struct_time_ge",
        native_member("_struct_time_ge", 2, 2),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

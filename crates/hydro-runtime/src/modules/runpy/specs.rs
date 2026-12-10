//! Function/arity table for `runpy` values the central spec does not model.

use hydro_ir::stdlib;

use crate::modules::{native_keyword_member, native_member};

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_get_module_details",
        native_member("_get_module_details", 1, 2),
    ),
    (
        "run_module",
        native_keyword_member(
            "run_module",
            1,
            4,
            &["mod_name", "init_globals", "run_name", "alter_sys"],
        ),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

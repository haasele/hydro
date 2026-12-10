//! Function/arity table for `_suggestions` helpers the central spec does not
//! model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_generate_suggestions",
        native_member("_generate_suggestions", 2, 2),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

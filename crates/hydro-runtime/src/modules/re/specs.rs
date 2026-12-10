//! Function/arity table for `re` helpers the central spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_compiler_compile",
        native_member("_compiler_compile", 1, 1),
    ),
    (
        "_compiler_isstring",
        native_member("_compiler_isstring", 1, 1),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

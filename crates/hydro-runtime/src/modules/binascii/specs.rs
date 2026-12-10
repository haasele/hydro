//! Function/arity table for `binascii` helpers the central spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "b2a_uu",
        native_keyword_member("b2a_uu", 1, 2, &["data", "backtick"]),
    ),
    ("a2b_uu", native_member("a2b_uu", 1, 1)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

//! Function/arity table for `builtins` values the central spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "eval",
        stdlib::FunctionSpec {
            name: "eval",
            min_args: 1,
            max_args: 3,
            ret: hydro_ir::Type::Any,
            params: &["source", "globals", "locals"],
            dynamic_keywords: false,
        },
    ),
    (
        "exec",
        stdlib::FunctionSpec {
            name: "exec",
            min_args: 1,
            max_args: 4,
            ret: hydro_ir::Type::Any,
            // `exec(source, globals=None, locals=None, /, *, closure=None)`;
            // `closure` is the keyword-only slot the runtime validates.
            params: &["source", "globals", "locals", "closure"],
            dynamic_keywords: false,
        },
    ),
    (
        // `complex` is a builtins constant, not a central function spec. The
        // compiler routes `complex(...)` calls through the module dispatcher,
        // so the arity must be declared here.
        "complex",
        stdlib::FunctionSpec {
            name: "complex",
            min_args: 0,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["real", "imag"],
            dynamic_keywords: false,
        },
    ),
    (
        "__code_init__",
        stdlib::FunctionSpec {
            name: "__code_init__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

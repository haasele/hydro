//! Function/arity table for `abc` metaclass methods the central spec does not
//! model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "ABCMeta.register",
        stdlib::FunctionSpec {
            name: "ABCMeta.register",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ABCMeta.__instancecheck__",
        stdlib::FunctionSpec {
            name: "ABCMeta.__instancecheck__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ABCMeta.__subclasscheck__",
        stdlib::FunctionSpec {
            name: "ABCMeta.__subclasscheck__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ABCMeta.__abstractmethods__",
        stdlib::FunctionSpec {
            name: "ABCMeta.__abstractmethods__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Set,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ABCMeta.__subclasshook__",
        stdlib::FunctionSpec {
            name: "ABCMeta.__subclasshook__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ABCMeta.__subclasses__",
        stdlib::FunctionSpec {
            name: "ABCMeta.__subclasses__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::List,
            params: &[],
            dynamic_keywords: false,
        },
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

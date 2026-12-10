//! Function/arity table for `_struct` members the central spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "Struct.__init__",
        stdlib::FunctionSpec {
            name: "Struct.__init__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "Struct.pack",
        stdlib::FunctionSpec {
            name: "Struct.pack",
            min_args: 1,
            max_args: usize::MAX,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "Struct.pack_into",
        stdlib::FunctionSpec {
            name: "Struct.pack_into",
            min_args: 3,
            max_args: usize::MAX,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "Struct.unpack",
        stdlib::FunctionSpec {
            name: "Struct.unpack",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Tuple,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "Struct.unpack_from",
        stdlib::FunctionSpec {
            name: "Struct.unpack_from",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Tuple,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "Struct.iter_unpack",
        stdlib::FunctionSpec {
            name: "Struct.iter_unpack",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

//! Function/arity table for the `types` constructors the central spec does not
//! model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "CellType",
        stdlib::FunctionSpec {
            name: "CellType",
            min_args: 0,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ModuleType.__init__",
        stdlib::FunctionSpec {
            name: "ModuleType.__init__",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "name", "doc"],
            dynamic_keywords: false,
        },
    ),
    // Native members of the `method` class (`types.MethodType`).
    (
        "MethodType.__init__",
        stdlib::FunctionSpec {
            name: "MethodType.__init__",
            min_args: 3,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "function", "instance"],
            dynamic_keywords: false,
        },
    ),
    (
        "MethodType.__call__",
        stdlib::FunctionSpec {
            name: "MethodType.__call__",
            min_args: 1,
            max_args: usize::MAX,
            ret: hydro_ir::Type::Any,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
    // Native members of the traceback class (`exc::traceback_class`).
    (
        "TracebackType.__init__",
        stdlib::FunctionSpec {
            name: "TracebackType.__init__",
            min_args: 5,
            max_args: 5,
            ret: hydro_ir::Type::None,
            params: &["self", "tb_next", "tb_frame", "tb_lasti", "tb_lineno"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__setattr__",
        stdlib::FunctionSpec {
            name: "TracebackType.__setattr__",
            min_args: 3,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "name", "value"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__delattr__",
        stdlib::FunctionSpec {
            name: "TracebackType.__delattr__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &["self", "name"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__eq__",
        stdlib::FunctionSpec {
            name: "TracebackType.__eq__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["self", "other"],
            dynamic_keywords: false,
        },
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

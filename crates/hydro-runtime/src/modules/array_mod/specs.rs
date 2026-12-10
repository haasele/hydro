//! Function/arity table for `array` methods the central spec does not model.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    ("append", native_member("array.append", 2, 2)),
    (
        "extend",
        native_member_ret("array.extend", 2, 2, hydro_ir::Type::None),
    ),
    (
        "insert",
        native_member_ret("array.insert", 3, 3, hydro_ir::Type::None),
    ),
    ("pop", native_member("array.pop", 1, 2)),
    (
        "remove",
        native_member_ret("array.remove", 2, 2, hydro_ir::Type::None),
    ),
    (
        "count",
        native_member_ret("array.count", 2, 2, hydro_ir::Type::Int),
    ),
    (
        "index",
        native_member_ret("array.index", 2, 4, hydro_ir::Type::Int),
    ),
    (
        "reverse",
        native_member_ret("array.reverse", 1, 1, hydro_ir::Type::None),
    ),
    (
        "tobytes",
        native_member_ret("array.tobytes", 1, 1, hydro_ir::Type::Bytes),
    ),
    (
        "frombytes",
        native_member_ret("array.frombytes", 2, 2, hydro_ir::Type::None),
    ),
    (
        "tolist",
        native_member_ret("array.tolist", 1, 1, hydro_ir::Type::List),
    ),
    (
        "byteswap",
        native_member_ret("array.byteswap", 1, 1, hydro_ir::Type::None),
    ),
    (
        "__init__",
        native_member_ret("array.__init__", 1, 3, hydro_ir::Type::None),
    ),
    (
        "__getitem__",
        native_member("array.__getitem__", 2, 2),
    ),
    (
        "__setitem__",
        native_member_ret("array.__setitem__", 3, 3, hydro_ir::Type::None),
    ),
    (
        "__len__",
        native_member_ret("array.__len__", 1, 1, hydro_ir::Type::Int),
    ),
    ("__iter__", native_member("array.__iter__", 1, 1)),
    (
        "__contains__",
        native_member_ret("array.__contains__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "__repr__",
        native_member_ret("array.__repr__", 1, 1, hydro_ir::Type::Str),
    ),
    (
        "__eq__",
        native_member_ret("array.__eq__", 2, 2, hydro_ir::Type::Bool),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

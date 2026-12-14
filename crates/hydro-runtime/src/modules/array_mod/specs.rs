//! Function/arity table for `array` methods the central spec does not model.
//!
//! Native method values carry fully qualified dispatch names (`array.append`,
//! ...), so the table is keyed by exactly those names: `resolve_native` probes
//! it with `FunctionBody::Native { name }`.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    ("array.append", native_member("array.append", 2, 2)),
    (
        "array.extend",
        native_member_ret("array.extend", 2, 2, hydro_ir::Type::None),
    ),
    (
        "array.insert",
        native_member_ret("array.insert", 3, 3, hydro_ir::Type::None),
    ),
    ("array.pop", native_member("array.pop", 1, 2)),
    (
        "array.remove",
        native_member_ret("array.remove", 2, 2, hydro_ir::Type::None),
    ),
    (
        "array.count",
        native_member_ret("array.count", 2, 2, hydro_ir::Type::Int),
    ),
    (
        "array.index",
        native_member_ret("array.index", 2, 4, hydro_ir::Type::Int),
    ),
    (
        "array.reverse",
        native_member_ret("array.reverse", 1, 1, hydro_ir::Type::None),
    ),
    (
        "array.tobytes",
        native_member_ret("array.tobytes", 1, 1, hydro_ir::Type::Bytes),
    ),
    (
        "array.frombytes",
        native_member_ret("array.frombytes", 2, 2, hydro_ir::Type::None),
    ),
    (
        "array.tolist",
        native_member_ret("array.tolist", 1, 1, hydro_ir::Type::List),
    ),
    (
        "array.fromlist",
        native_member_ret("array.fromlist", 2, 2, hydro_ir::Type::None),
    ),
    (
        "array.tounicode",
        native_member_ret("array.tounicode", 1, 1, hydro_ir::Type::Str),
    ),
    (
        "array.fromunicode",
        native_member_ret("array.fromunicode", 2, 2, hydro_ir::Type::None),
    ),
    ("array.buffer_info", native_member("array.buffer_info", 1, 1)),
    (
        "array.tofile",
        native_member_ret("array.tofile", 2, 2, hydro_ir::Type::None),
    ),
    (
        "array.fromfile",
        native_member_ret("array.fromfile", 3, 3, hydro_ir::Type::None),
    ),
    (
        "array.byteswap",
        native_member_ret("array.byteswap", 1, 1, hydro_ir::Type::None),
    ),
    (
        "array.__init__",
        native_member_ret("array.__init__", 1, 3, hydro_ir::Type::None),
    ),
    (
        "array.clear",
        native_member_ret("array.clear", 1, 1, hydro_ir::Type::None),
    ),
    ("array.__getitem__", native_member("array.__getitem__", 2, 2)),
    (
        "array.__setitem__",
        native_member_ret("array.__setitem__", 3, 3, hydro_ir::Type::None),
    ),
    (
        "array.__len__",
        native_member_ret("array.__len__", 1, 1, hydro_ir::Type::Int),
    ),
    ("array.__iter__", native_member("array.__iter__", 1, 1)),
    (
        "array.__contains__",
        native_member_ret("array.__contains__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__repr__",
        native_member_ret("array.__repr__", 1, 1, hydro_ir::Type::Str),
    ),
    (
        "array.__eq__",
        native_member_ret("array.__eq__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__ne__",
        native_member_ret("array.__ne__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__lt__",
        native_member_ret("array.__lt__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__le__",
        native_member_ret("array.__le__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__gt__",
        native_member_ret("array.__gt__", 2, 2, hydro_ir::Type::Bool),
    ),
    (
        "array.__ge__",
        native_member_ret("array.__ge__", 2, 2, hydro_ir::Type::Bool),
    ),
    ("array.__add__", native_member("array.__add__", 2, 2)),
    ("array.__mul__", native_member("array.__mul__", 2, 2)),
    ("array.__rmul__", native_member("array.__rmul__", 2, 2)),
    ("array.__iadd__", native_member("array.__iadd__", 2, 2)),
    ("array.__imul__", native_member("array.__imul__", 2, 2)),
    ("array.__copy__", native_member("array.__copy__", 1, 1)),
    ("array.__deepcopy__", native_member("array.__deepcopy__", 2, 2)),
    (
        "array.__reduce_ex__",
        native_member("array.__reduce_ex__", 2, 2),
    ),
    (
        "array.__sizeof__",
        native_member_ret("array.__sizeof__", 1, 1, hydro_ir::Type::Int),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

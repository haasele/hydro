//! Function/arity table for `_testbuffer` class methods the central spec does not model.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "ndarray.__init__",
        native_dynamic_member(
            "ndarray.__init__",
            1,
            8,
            &[
                "self", "obj", "shape", "strides", "offset", "format", "flags", "getbuf",
            ],
        ),
    ),
    (
        "ndarray.tolist",
        native_member_ret("ndarray.tolist", 1, 1, hydro_ir::Type::List),
    ),
    (
        "ndarray.tobytes",
        native_member_ret("ndarray.tobytes", 1, 1, hydro_ir::Type::Bytes),
    ),
    (
        "ndarray.push",
        native_dynamic_member(
            "ndarray.push",
            2,
            7,
            &[
                "self", "items", "shape", "strides", "offset", "format", "flags",
            ],
        ),
    ),
    (
        "ndarray.pop",
        native_member_ret("ndarray.pop", 1, 1, hydro_ir::Type::None),
    ),
    (
        "ndarray.add_suboffsets",
        native_member_ret("ndarray.add_suboffsets", 1, 1, hydro_ir::Type::None),
    ),
    (
        "ndarray.memoryview_from_buffer",
        native_member("ndarray.memoryview_from_buffer", 1, 1),
    ),
    (
        "ndarray.getbuffer",
        native_member("ndarray.getbuffer", 1, 2),
    ),
    (
        "ndarray.releasebuffer",
        native_member_ret("ndarray.releasebuffer", 1, 2, hydro_ir::Type::None),
    ),
    (
        "ndarray.__buffer__",
        native_member("ndarray.__buffer__", 1, 2),
    ),
    (
        "ndarray.__release_buffer__",
        native_member_ret("ndarray.__release_buffer__", 1, 2, hydro_ir::Type::None),
    ),
    (
        "ndarray.__getitem__",
        native_member("ndarray.__getitem__", 2, 2),
    ),
    (
        "ndarray.__setitem__",
        native_member_ret("ndarray.__setitem__", 3, 3, hydro_ir::Type::None),
    ),
    (
        "ndarray.__len__",
        native_member_ret("ndarray.__len__", 1, 1, hydro_ir::Type::Int),
    ),
    (
        "ndarray.__repr__",
        native_member_ret("ndarray.__repr__", 1, 1, hydro_ir::Type::Str),
    ),
    (
        "ndarray.__eq__",
        native_member("ndarray.__eq__", 2, 2),
    ),
    (
        "ndarray.__hash__",
        native_member_ret("ndarray.__hash__", 1, 1, hydro_ir::Type::Int),
    ),
    (
        "Py_buffer.release",
        native_member_ret("Py_buffer.release", 1, 1, hydro_ir::Type::None),
    ),
    (
        "Py_buffer.buf",
        native_member("Py_buffer.buf", 1, 1),
    ),
    (
        "Py_buffer.ptr",
        native_member("Py_buffer.ptr", 1, 1),
    ),
    (
        "Py_buffer.__repr__",
        native_member_ret("Py_buffer.__repr__", 1, 1, hydro_ir::Type::Str),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

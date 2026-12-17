//! Function/arity table for `pickle` values the central spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "loads",
        native_dynamic_member(
            "loads",
            1,
            5,
            &["data", "fix_imports", "encoding", "errors", "buffers"],
        ),
    ),
    (
        "Pickler.__init__",
        native_dynamic_member("Pickler.__init__", 1, 3, &["self", "file", "protocol"]),
    ),
    ("Pickler.dump", native_member("Pickler.dump", 2, 2)),
    (
        "Pickler.clear_memo",
        native_member("Pickler.clear_memo", 1, 1),
    ),
    (
        "Pickler.persistent_id",
        native_dynamic_member("Pickler.persistent_id", 2, 2, &["self", "obj"]),
    ),
    (
        "Unpickler.__init__",
        native_dynamic_member(
            "Unpickler.__init__",
            1,
            6,
            &[
                "self",
                "file",
                "fix_imports",
                "encoding",
                "errors",
                "buffers",
            ],
        ),
    ),
    (
        "Unpickler.find_class",
        native_dynamic_member("Unpickler.find_class", 3, 3, &["self", "module", "name"]),
    ),
    (
        "Unpickler.persistent_load",
        native_dynamic_member("Unpickler.persistent_load", 2, 2, &["self", "pid"]),
    ),
    (
        "Unpickler.load",
        native_member("Unpickler.load", 1, 1),
    ),
    (
        "PickleBuffer.__new__",
        native_member("PickleBuffer.__new__", 2, 2),
    ),
    (
        "PickleBuffer.raw",
        native_member("PickleBuffer.raw", 1, 1),
    ),
    (
        "PickleBuffer.release",
        native_member("PickleBuffer.release", 1, 1),
    ),
    (
        "PickleBuffer.__bytes__",
        native_member("PickleBuffer.__bytes__", 1, 1),
    ),
    (
        "PickleBuffer.__init__",
        native_dynamic_member("PickleBuffer.__init__", 1, 2, &["self", "buffer"]),
    ),
    (
        "PickleBuffer.__buffer__",
        native_dynamic_member("PickleBuffer.__buffer__", 1, 2, &["self", "flags"]),
    ),
    (
        "PickleBuffer.__release_buffer__",
        native_dynamic_member("PickleBuffer.__release_buffer__", 1, 2, &["self", "buffer"]),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

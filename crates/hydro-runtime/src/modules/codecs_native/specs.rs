//! Function/arity table for `_multibytecodec` incremental codec methods the central spec does not model.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "MultibyteCodec.__init__",
        native_member("MultibyteCodec.__init__", 1, 1),
    ),
    (
        "MultibyteCodec.encode",
        native_member("MultibyteCodec.encode", 3, 3),
    ),
    (
        "MultibyteCodec.decode",
        native_member("MultibyteCodec.decode", 3, 3),
    ),
    (
        "MultibyteIncrementalEncoder.__init__",
        native_member("MultibyteIncrementalEncoder.__init__", 2, 2),
    ),
    (
        "MultibyteIncrementalEncoder.encode",
        native_member("MultibyteIncrementalEncoder.encode", 3, 3),
    ),
    (
        "MultibyteIncrementalEncoder.getstate",
        native_member("MultibyteIncrementalEncoder.getstate", 1, 1),
    ),
    (
        "MultibyteIncrementalEncoder.setstate",
        native_member("MultibyteIncrementalEncoder.setstate", 2, 2),
    ),
    (
        "MultibyteIncrementalEncoder.reset",
        native_member("MultibyteIncrementalEncoder.reset", 1, 1),
    ),
    (
        "MultibyteIncrementalDecoder.__init__",
        native_member("MultibyteIncrementalDecoder.__init__", 2, 2),
    ),
    (
        "MultibyteIncrementalDecoder.decode",
        native_member("MultibyteIncrementalDecoder.decode", 3, 3),
    ),
    (
        "MultibyteIncrementalDecoder.getstate",
        native_member("MultibyteIncrementalDecoder.getstate", 1, 1),
    ),
    (
        "MultibyteIncrementalDecoder.setstate",
        native_member("MultibyteIncrementalDecoder.setstate", 2, 2),
    ),
    (
        "MultibyteIncrementalDecoder.reset",
        native_member("MultibyteIncrementalDecoder.reset", 1, 1),
    ),
    (
        "MultibyteStreamReader.__init__",
        native_member("MultibyteStreamReader.__init__", 3, 3),
    ),
    (
        "MultibyteStreamWriter.__init__",
        native_member("MultibyteStreamWriter.__init__", 3, 3),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

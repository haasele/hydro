//! `_codecs` stdlib module spec.

use super::super::prelude::*;

/// `_codecs`: the built-in codecs plus the codec and error-handler registries.
pub static _CODECS: ModuleSpec = ModuleSpec {
    name: "_codecs",
    functions: &[
        f("encode", 1, 3, Type::Bytes),
        f("decode", 1, 3, Type::Str),
        f("utf_8_encode", 1, 1, Type::Tuple),
        f("utf_8_decode", 1, 3, Type::Tuple),
        f("ascii_encode", 1, 2, Type::Tuple),
        f("ascii_decode", 1, 2, Type::Tuple),
        f("latin_1_encode", 1, 2, Type::Tuple),
        f("latin_1_decode", 1, 2, Type::Tuple),
        f("escape_encode", 1, 2, Type::Tuple),
        f("escape_decode", 1, 2, Type::Tuple),
        f("getreader", 1, 1, Type::Any),
        f("getwriter", 1, 1, Type::Any),
        f("getdecoder", 1, 1, Type::Any),
        f("getencoder", 1, 1, Type::Any),
        f("getincrementaldecoder", 1, 1, Type::Any),
        f("getincrementalencoder", 1, 1, Type::Any),
        f("lookup", 1, 1, Type::Any),
        f("register", 1, 1, Type::None),
        f("unregister", 1, 1, Type::None),
        f("register_error", 2, 2, Type::None),
        // `_unregister_error(errors)`: removes a custom error handler and
        // reports whether one was registered. CPython 3.14 rejects built-in
        // handler names with `ValueError`.
        f("_unregister_error", 1, 1, Type::Bool),
        f("lookup_error", 1, 1, Type::Any),
        // The handler functions returned by `lookup_error` for the built-in
        // names; exposed so native function values stay dispatchable.
        f("strict_errors", 1, 1, Type::Any),
        f("ignore_errors", 1, 1, Type::Any),
        f("replace_errors", 1, 1, Type::Any),
    ],
    constants: &[
        // The accelerator exports the same `CodecInfo` class object as
        // `codecs`.
        c("CodecInfo", Type::Any),
    ],
};

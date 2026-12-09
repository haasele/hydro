//! `base64` stdlib module spec.

use super::super::prelude::*;

/// `base64`: RFC 4648 encodings plus the legacy uuencode-style helpers.
pub static BASE64: ModuleSpec = ModuleSpec {
    name: "base64",
    functions: &[
        kw("b64encode", 1, 2, Type::Bytes, &["s", "altchars"]),
        kw(
            "b64decode",
            1,
            3,
            Type::Bytes,
            &["s", "altchars", "validate"],
        ),
        f("standard_b64encode", 1, 1, Type::Bytes),
        f("standard_b64decode", 1, 1, Type::Bytes),
        f("urlsafe_b64encode", 1, 1, Type::Bytes),
        kw("urlsafe_b64decode", 1, 2, Type::Bytes, &["s", "padded"]),
        f("encodebytes", 1, 1, Type::Bytes),
        f("decodebytes", 1, 1, Type::Bytes),
        // The legacy file-to-file helpers (`encode(in, out)`/`decode(in, out)`).
        kw("encode", 2, 2, Type::None, &["input", "output"]),
        kw("decode", 2, 2, Type::None, &["input", "output"]),
        f("encodestring", 1, 1, Type::Bytes),
        f("decodestring", 1, 1, Type::Bytes),
        f("b16encode", 1, 1, Type::Bytes),
        kw("b16decode", 1, 2, Type::Bytes, &["s", "casefold"]),
        f("b32encode", 1, 1, Type::Bytes),
        kw("b32decode", 1, 3, Type::Bytes, &["s", "casefold", "map01"]),
        f("b32hexencode", 1, 1, Type::Bytes),
        kw("b32hexdecode", 1, 2, Type::Bytes, &["s", "casefold"]),
        // Base85 family. The names after `b` are keyword-only in CPython;
        // declaring them as keyword-bindable parameters keeps the common
        // `a85encode(data, adobe=True)` call valid.
        kw("b85encode", 1, 2, Type::Bytes, &["b", "pad"]),
        f("b85decode", 1, 1, Type::Bytes),
        f("z85encode", 1, 1, Type::Bytes),
        f("z85decode", 1, 1, Type::Bytes),
        kw(
            "a85encode",
            1,
            5,
            Type::Bytes,
            &["b", "foldspaces", "wrapcol", "pad", "adobe"],
        ),
        kw(
            "a85decode",
            1,
            4,
            Type::Bytes,
            &["b", "foldspaces", "adobe", "ignorechars"],
        ),
    ],
    constants: &[
        // The alphabets and line limits `Lib/base64.py` keeps at module scope.
        c("_b32alphabet", Type::Bytes),
        c("_b32hexalphabet", Type::Bytes),
        c("_b85alphabet", Type::Bytes),
        c("_z85alphabet", Type::Bytes),
        c("_A85START", Type::Bytes),
        c("_A85END", Type::Bytes),
        c("MAXLINESIZE", Type::Int),
        c("MAXBINSIZE", Type::Int),
        c("__all__", Type::Any),
    ],
};

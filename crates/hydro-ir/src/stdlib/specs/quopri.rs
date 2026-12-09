//! `quopri` stdlib module spec.

use super::super::prelude::*;

/// `quopri`: quoted-printable encoding and decoding.
pub static QUOPRI: ModuleSpec = ModuleSpec {
    name: "quopri",
    functions: &[
        kw(
            "encodestring",
            1,
            3,
            Type::Bytes,
            &["data", "quotetabs", "header"],
        ),
        kw("decodestring", 1, 2, Type::Bytes, &["data", "header"]),
        kw(
            "encode",
            3,
            4,
            Type::None,
            &["input", "output", "quotetabs", "header"],
        ),
        kw("decode", 2, 3, Type::None, &["input", "output", "header"]),
        kw(
            "b2a_qp",
            1,
            4,
            Type::Bytes,
            &["data", "quotetabs", "istext", "header"],
        ),
        kw("a2b_qp", 1, 2, Type::Bytes, &["data", "header"]),
    ],
    constants: &[],
};

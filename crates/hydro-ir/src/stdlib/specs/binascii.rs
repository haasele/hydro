//! `binascii` stdlib module spec.

use super::super::prelude::*;

/// `binascii`: conversions between binary data and ASCII encodings.
pub static BINASCII: ModuleSpec = ModuleSpec {
    name: "binascii",
    functions: &[
        kw(
            "hexlify",
            1,
            3,
            Type::Bytes,
            &["data", "sep", "bytes_per_sep"],
        ),
        kw(
            "b2a_hex",
            1,
            3,
            Type::Bytes,
            &["data", "sep", "bytes_per_sep"],
        ),
        f("unhexlify", 1, 1, Type::Bytes),
        f("a2b_hex", 1, 1, Type::Bytes),
        kw("b2a_base64", 1, 2, Type::Bytes, &["data", "newline"]),
        kw("a2b_base64", 1, 2, Type::Bytes, &["data", "strict_mode"]),
        kw("crc32", 1, 2, Type::Int, &["data", "value"]),
        kw("adler32", 1, 2, Type::Int, &["data", "value"]),
        // The uuencode helpers: `a2b_uu(data)` and `b2a_uu(data,
        // backtick=False)`.
        f("a2b_uu", 1, 1, Type::Bytes),
        kw("b2a_uu", 1, 2, Type::Bytes, &["data", "backtick"]),
        // `crc_hqx(data, value)`: the 16-bit CRC with the caller's seed.
        f("crc_hqx", 2, 2, Type::Int),
        // `b2a_qp(data, quotetabs=False, istext=True, header=False)` /
        // `a2b_qp(data, header=False)`: the quoted-printable codecs.
        kw(
            "b2a_qp",
            1,
            4,
            Type::Bytes,
            &["data", "quotetabs", "istext", "header"],
        ),
        kw("a2b_qp", 1, 2, Type::Bytes, &["data", "header"]),
    ],
    constants: &[
        // `binascii.Error` is the exception the codec helpers raise;
        // `Incomplete` (a subclass) reports truncated input.
        c("Error", Type::Any),
        c("Incomplete", Type::Any),
    ],
};

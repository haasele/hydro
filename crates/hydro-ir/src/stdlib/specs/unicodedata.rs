//! `unicodedata` stdlib module spec.

use super::super::prelude::*;

/// `unicodedata`: Unicode 16.0.0 character database and normalization.
pub static UNICODEDATA: ModuleSpec = ModuleSpec {
    name: "unicodedata",
    functions: &[
        f("category", 1, 1, Type::Str),
        f("combining", 1, 1, Type::Int),
        f("east_asian_width", 1, 1, Type::Str),
        f("bidirectional", 1, 1, Type::Str),
        f("decomposition", 1, 1, Type::Str),
        f("mirrored", 1, 1, Type::Int),
        f("normalize", 2, 2, Type::Str),
        f("is_normalized", 2, 2, Type::Bool),
        f("name", 1, 2, Type::Str),
        f("lookup", 1, 1, Type::Str),
        f("numeric", 1, 2, Type::Float),
        f("digit", 1, 2, Type::Int),
        f("decimal", 1, 2, Type::Int),
        // Native method bodies of the frozen `ucd_3_2_0` database; the
        // receiver is the first argument.
        f("_ucd32_category", 2, 2, Type::Str),
        f("_ucd32_bidirectional", 2, 2, Type::Str),
        f("_ucd32_combining", 2, 2, Type::Int),
        f("_ucd32_decomposition", 2, 2, Type::Str),
        f("_ucd32_east_asian_width", 2, 2, Type::Str),
        f("_ucd32_mirrored", 2, 2, Type::Int),
        f("_ucd32_name", 2, 3, Type::Str),
        f("_ucd32_lookup", 2, 2, Type::Str),
        f("_ucd32_normalize", 3, 3, Type::Str),
        f("_ucd32_is_normalized", 3, 3, Type::Bool),
        f("_ucd32_numeric", 2, 3, Type::Float),
        f("_ucd32_digit", 2, 3, Type::Int),
        f("_ucd32_decimal", 2, 3, Type::Int),
    ],
    constants: &[
        c("unidata_version", Type::Str),
        // `ucd_3_2_0`: the frozen Unicode 3.2 database used by the `idna`
        // codec.
        c("ucd_3_2_0", Type::Any),
        // `UCD`: the database-class type `ucd_3_2_0` is an instance of.
        c("UCD", Type::Any),
    ],
};


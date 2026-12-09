//! `_string` stdlib module spec.

use super::super::prelude::*;

/// `_string`: the format-string parser used by `string.Formatter`.
pub static _STRING: ModuleSpec = ModuleSpec {
    name: "_string",
    functions: &[
        f("formatter_parser", 1, 1, Type::Any),
        f("formatter_field_name_split", 1, 1, Type::Tuple),
    ],
    constants: &[],
};

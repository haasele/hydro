//! `_struct` stdlib module spec.

use super::super::prelude::*;

/// Shared function table of `_struct` and `struct`.
pub(crate) static _STRUCT_FUNCTIONS_TABLE: [FunctionSpec; 8] = [
    f("calcsize", 1, 1, Type::Int),
    f("pack", 1, usize::MAX, Type::Bytes),
    f("pack_into", 3, usize::MAX, Type::None),
    f("unpack", 2, 2, Type::Tuple),
    f("unpack_from", 2, 3, Type::Tuple),
    f("iter_unpack", 2, 2, Type::Any),
    f("_clearcache", 0, 0, Type::None),
    f("Struct", 1, 1, Type::Any),
];

/// Shared function table of `_struct` and `struct` (public reference to the array above).
pub static _STRUCT_FUNCTIONS: &[FunctionSpec] = &_STRUCT_FUNCTIONS_TABLE;

pub static _STRUCT: ModuleSpec = ModuleSpec {
    name: "_struct",
    functions: &_STRUCT_FUNCTIONS_TABLE,
    constants: &[c("error", Type::Any)],
};

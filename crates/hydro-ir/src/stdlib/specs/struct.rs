//! `struct` stdlib module spec.

use super::super::prelude::*;
use super::_struct::_STRUCT_FUNCTIONS_TABLE;

pub static STRUCT: ModuleSpec = ModuleSpec {
    name: "struct",
    functions: &_STRUCT_FUNCTIONS_TABLE,
    constants: &[c("error", Type::Any)],
};

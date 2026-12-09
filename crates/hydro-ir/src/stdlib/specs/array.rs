//! `array` stdlib module spec.

use super::super::prelude::*;

/// `array`: the compact homogeneous array type. The constructor is keyword
/// dynamic (`array(typecode[, initializer])`), and `typecodes` is the module's
/// supported type-code string.
pub static ARRAY: ModuleSpec = ModuleSpec {
    name: "array",
    functions: &[
        kw_dynamic("array", 1, 2, Type::Any, &[]),
        // `_array_reconstructor(arraytype, typecode, mformat_code, items)`:
        // `array.__reduce_ex__`'s unpickling entry point.
        f("_array_reconstructor", 4, 4, Type::Any),
    ],
    constants: &[c("ArrayType", Type::Any), c("typecodes", Type::Str)],
};

//! `__future__` stdlib module spec.

use super::super::prelude::*;

/// `__future__`: the compile-time feature flags as booleans. The parser handles
/// the actual feature semantics; the values only serve direct lookups.
pub static FUTURE: ModuleSpec = ModuleSpec {
    name: "__future__",
    functions: &[],
    constants: &[
        // The ordered list of every feature name, in CPython 3.14 order.
        c("all_feature_names", Type::List),
        c("__all__", Type::List),
        // The feature records are `_Feature` instances (not plain booleans).
        c("annotations", Type::Any),
        c("barry_as_FLUFL", Type::Any),
        c("division", Type::Any),
        c("absolute_import", Type::Any),
        c("print_function", Type::Any),
        c("generator_stop", Type::Any),
        c("unicode_literals", Type::Any),
        // Legacy features retained for `__future__` compatibility.
        c("nested_scopes", Type::Any),
        c("generators", Type::Any),
        c("with_statement", Type::Any),
        // The compiler flag constants `compile(..., flags=...)` reads.
        c("CO_NESTED", Type::Int),
        c("CO_GENERATOR_ALLOWED", Type::Int),
        c("CO_FUTURE_DIVISION", Type::Int),
        c("CO_FUTURE_ABSOLUTE_IMPORT", Type::Int),
        c("CO_FUTURE_WITH_STATEMENT", Type::Int),
        c("CO_FUTURE_PRINT_FUNCTION", Type::Int),
        c("CO_FUTURE_UNICODE_LITERALS", Type::Int),
        c("CO_FUTURE_BARRY_AS_BDFL", Type::Int),
        c("CO_FUTURE_GENERATOR_STOP", Type::Int),
        c("CO_FUTURE_ANNOTATIONS", Type::Int),
        // The release-record class `pydoc` uses as an `isinstance` target.
        c("_Feature", Type::Any),
    ],
};

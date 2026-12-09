//! `warnings` stdlib module spec.

use super::super::prelude::*;

/// `warnings`: the stable module spellings. `filters` is a snapshot list of
/// the currently installed filter tuples (see the runtime module docs).
pub static WARNINGS: ModuleSpec = ModuleSpec {
    name: "warnings",
    functions: &WARNING_FUNCTIONS,
    // `warnings.deprecated` is a class (usable in type aliases and as a
    // decorator), exposed as a dynamic constant so calls take the runtime
    // class path with keyword arguments. `_DEPRECATED_MSG` is the format
    // string its implementation builds deprecation messages from, and
    // `EncodingWarning` is re-exported here by CPython's module.
    constants: &[
        c("filters", Type::List),
        c("deprecated", Type::Any),
        c("_DEPRECATED_MSG", Type::Str),
        c("EncodingWarning", Type::Any),
        c("WarningMessage", Type::Any),
    ],
};


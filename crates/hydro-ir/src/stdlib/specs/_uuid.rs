//! `_uuid` stdlib module spec.

use super::super::prelude::*;

/// `_uuid`: the native UUID time generator and its capability flags.
pub static _UUID: ModuleSpec = ModuleSpec {
    name: "_uuid",
    functions: &[f("generate_time_safe", 0, 0, Type::Tuple)],
    constants: &[
        c("has_uuid_generate_time_safe", Type::Bool),
        c("has_stable_extractable_node", Type::Bool),
        // The RFC 4122 namespace UUIDs, rendered as canonical strings.
        c("NAMESPACE_DNS", Type::Str),
        c("NAMESPACE_URL", Type::Str),
        c("NAMESPACE_OID", Type::Str),
        c("NAMESPACE_X500", Type::Str),
    ],
};

//! `pyexpat` stdlib module spec.

use super::super::prelude::*;

/// `pyexpat`: libexpat's XML parser. `ParserCreate` builds an `XMLParserType`
/// instance; the `_pyexpat_*` entries are the native method/property bodies
/// installed on that class (the receiver is included in each arity).
pub static PYEXPAT: ModuleSpec = ModuleSpec {
    name: "pyexpat",
    functions: &[
        kw(
            "ParserCreate",
            0,
            3,
            Type::Any,
            &["encoding", "namespace_separator", "intern"],
        ),
        f("ErrorString", 1, 1, Type::Str),
        f("_pyexpat_init", 1, 4, Type::None),
        f("_pyexpat_parse", 2, 3, Type::Int),
        f("_pyexpat_parse_file", 2, 2, Type::Int),
        f("_pyexpat_set_base", 2, 2, Type::None),
        f("_pyexpat_get_base", 1, 1, Type::Any),
        f("_pyexpat_external_entity_parser_create", 2, 3, Type::Any),
        f("_pyexpat_set_param_entity_parsing", 2, 2, Type::Bool),
        f("_pyexpat_use_foreign_dtd", 1, 2, Type::None),
        f("_pyexpat_get_reparse_deferral", 1, 1, Type::Bool),
        f("_pyexpat_set_reparse_deferral", 2, 2, Type::None),
        f("_pyexpat_get_buffer_text", 1, 1, Type::Bool),
        f("_pyexpat_set_buffer_text", 2, 2, Type::None),
        f("_pyexpat_get_buffer_size", 1, 1, Type::Int),
        f("_pyexpat_set_buffer_size", 2, 2, Type::None),
        f("_pyexpat_get_buffer_used", 1, 1, Type::Int),
        f("_pyexpat_get_namespace_prefixes", 1, 1, Type::Bool),
        f("_pyexpat_set_namespace_prefixes", 2, 2, Type::None),
        f("_pyexpat_get_ordered_attributes", 1, 1, Type::Bool),
        f("_pyexpat_set_ordered_attributes", 2, 2, Type::None),
        f("_pyexpat_get_specified_attributes", 1, 1, Type::Bool),
        f("_pyexpat_set_specified_attributes", 2, 2, Type::None),
        f("_pyexpat_get_error_code", 1, 1, Type::Int),
        f("_pyexpat_get_current_line", 1, 1, Type::Int),
        f("_pyexpat_get_current_column", 1, 1, Type::Int),
        f("_pyexpat_get_current_byte", 1, 1, Type::Int),
    ],
    constants: &[
        c("ExpatError", Type::Any),
        c("error", Type::Any),
        c("XMLParserType", Type::Any),
        c("errors", Type::Any),
        c("model", Type::Any),
        c("EXPAT_VERSION", Type::Str),
        c("version_info", Type::Tuple),
        c("native_encoding", Type::Str),
        c("features", Type::List),
        c("XML_PARAM_ENTITY_PARSING_NEVER", Type::Int),
        c("XML_PARAM_ENTITY_PARSING_UNLESS_STANDALONE", Type::Int),
        c("XML_PARAM_ENTITY_PARSING_ALWAYS", Type::Int),
    ],
};

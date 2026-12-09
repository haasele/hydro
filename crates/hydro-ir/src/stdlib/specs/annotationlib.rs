//! `annotationlib` stdlib module spec.

use super::super::prelude::*;

/// `annotationlib`: CPython 3.14 annotation introspection.
pub static ANNOTATIONLIB: ModuleSpec = ModuleSpec {
    name: "annotationlib",
    functions: &[
        kw_dynamic("get_annotations", 1, 1, Type::Dict, &["obj"]),
        kw_dynamic(
            "call_annotate_function",
            2,
            2,
            Type::Dict,
            &["annotate", "format"],
        ),
        kw_dynamic(
            "call_evaluate_function",
            2,
            2,
            Type::Dict,
            &["evaluate", "format"],
        ),
        f("get_annotate_from_class_namespace", 1, 1, Type::Any),
        f("type_repr", 1, 1, Type::Str),
        f("annotations_to_string", 1, 1, Type::Dict),
    ],
    constants: &[
        c("Format", Type::Any),
        c("VALUE", Type::Int),
        c("VALUE_WITH_FAKE_GLOBALS", Type::Int),
        c("FORWARDREF", Type::Int),
        c("STRING", Type::Int),
        c("ForwardRef", Type::Any),
        c("__all__", Type::List),
    ],
};

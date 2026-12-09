//! `html.entities` stdlib module spec.

use super::super::prelude::*;

/// `html.entities`: the HTML character-reference tables.
pub static HTML_ENTITIES: ModuleSpec = ModuleSpec {
    name: "html.entities",
    functions: &[],
    constants: &[
        // `html5`: entity name (with trailing `;`) -> replacement string.
        c("html5", Type::Dict),
        // `name2codepoint`: HTML4 entity name -> code point.
        c("name2codepoint", Type::Dict),
        c("codepoint2name", Type::Dict),
        c("entitydefs", Type::Dict),
        c("__all__", Type::List),
    ],
};

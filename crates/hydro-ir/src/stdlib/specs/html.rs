//! `html` stdlib module spec.

use super::super::prelude::*;

/// The two `html` helpers used by HTML exporters. `quote=False` is accepted
/// and disables quote escaping; the four entity escapes match CPython.
pub static HTML: ModuleSpec = ModuleSpec {
    name: "html",
    functions: &[
        kw("escape", 1, 2, Type::Str, &["s", "quote"]),
        f("unescape", 1, 1, Type::Str),
    ],
    constants: &[
        // Nested native submodules (`html.parser`, `html.entities`).
        c("parser", Type::Any),
        c("entities", Type::Any),
    ],
};

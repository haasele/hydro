//! `fnmatch` stdlib module spec.

use super::super::prelude::*;

/// `fnmatch`: Unix shell-style wildcard matching (case-sensitive on Linux).
pub static FNMATCH: ModuleSpec = ModuleSpec {
    name: "fnmatch",
    functions: &[
        f("fnmatch", 2, 2, Type::Bool),
        f("fnmatchcase", 2, 2, Type::Bool),
        f("filter", 2, 2, Type::List),
        f("filterfalse", 2, 2, Type::List),
        f("translate", 1, 1, Type::Str),
        // `_translate(pat, star, question_mark)`: the two-wildcard translator
        // `glob` uses; returns `(fragments, star_indices)`.
        f("_translate", 3, 3, Type::Tuple),
    ],
    constants: &[],
};

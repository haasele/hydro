//! `_suggestions` stdlib module spec.

use super::super::prelude::*;

/// `_suggestions`: the typo-suggestion helper `traceback`/`name_error` use to
/// propose the closest matching name.
pub static _SUGGESTIONS: ModuleSpec = ModuleSpec {
    name: "_suggestions",
    functions: &[f("_generate_suggestions", 2, 2, Type::Any)],
    constants: &[],
};

//! `_warnings` stdlib module spec.

use super::super::prelude::*;

/// `_warnings`: the accelerator alias. The same registry and filters are
/// shared with [`WARNINGS`].
pub static _WARNINGS: ModuleSpec = ModuleSpec {
    name: "_warnings",
    functions: &WARNING_FUNCTIONS,
    constants: &[c("filters", Type::List)],
};

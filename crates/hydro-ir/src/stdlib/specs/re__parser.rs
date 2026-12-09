//! `re._parser` stdlib module spec.

use super::super::prelude::*;

/// `re._parser`: the SRE parser facade. Hydro hands patterns straight to its
/// regex engine and builds no SRE parse tree, so the module exposes the shared
/// constants only.
pub static RE_PARSER: ModuleSpec = ModuleSpec {
    name: "re._parser",
    functions: &[],
    constants: &RE_CONSTANTS,
};

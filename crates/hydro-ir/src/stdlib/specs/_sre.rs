//! `_sre` stdlib module spec.

use super::super::prelude::*;

use super::re::RE;

/// `_sre`: the C implementation behind `re`. The expression-building
/// functions and the compiled-pattern surface are shared with `re`.
pub static _SRE: ModuleSpec = ModuleSpec {
    name: "_sre",
    functions: RE.functions,
    constants: RE.constants,
};

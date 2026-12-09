//! `_frozen_importlib_external` stdlib module spec.

use super::super::prelude::*;
use super::importlib_machinery::IMPORTLIB_MACHINERY;

/// `_frozen_importlib_external`: the frozen `importlib._bootstrap_external`
/// module, whose public surface is `importlib.machinery`.
pub static _FROZEN_IMPORTLIB_EXTERNAL: ModuleSpec = ModuleSpec {
    name: "_frozen_importlib_external",
    functions: IMPORTLIB_MACHINERY.functions,
    constants: IMPORTLIB_MACHINERY.constants,
};

//! `_frozen_importlib` stdlib module spec.

use super::super::prelude::*;
use super::importlib::IMPORTLIB;

/// `_frozen_importlib`: the frozen `importlib` bootstrap module.
pub static _FROZEN_IMPORTLIB: ModuleSpec = ModuleSpec {
    name: "_frozen_importlib",
    functions: IMPORTLIB.functions,
    constants: IMPORTLIB.constants,
};

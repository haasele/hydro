//! `importlib._bootstrap_external` stdlib module spec.

use super::super::prelude::*;

use super::importlib_machinery::IMPORTLIB_MACHINERY;

/// `importlib._bootstrap_external`: the Python spelling of the frozen external
/// bootstrap module. Literal imports of this name must compile, so it shares
/// the `importlib.machinery` surface like `_frozen_importlib_external`.
pub static IMPORTLIB_BOOTSTRAP_EXTERNAL: ModuleSpec = ModuleSpec {
    name: "importlib._bootstrap_external",
    functions: IMPORTLIB_MACHINERY.functions,
    constants: IMPORTLIB_MACHINERY.constants,
};

//! `importlib` supplemental call specs.
//!
//! `_frozen_importlib._gcd_import(name, package=None, level=0)` is the
//! bootstrap primitive behind `importlib.import_module`; the central spec
//! table does not declare it because the name is only reachable through the
//! frozen bootstrap spelling.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] =
    &[("_gcd_import", native_member("_gcd_import", 1, 3))];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

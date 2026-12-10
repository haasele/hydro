//! `importlib.machinery` supplemental call specs.
//!
//! `_classify_pyc(data, name, exc_details)` is the pyc header validator
//! `modulefinder` calls; the central spec table does not declare it.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] =
    &[("_classify_pyc", native_member("_classify_pyc", 3, 3))];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

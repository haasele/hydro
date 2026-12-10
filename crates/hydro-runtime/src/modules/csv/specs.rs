//! `csv` supplemental call specs.
//!
//! `csv.Sniffer.sniff(sample, delimiters=None)` is the class method value
//! installed on the cached `Sniffer` class; `csv_call` dispatches it. The
//! receiver is the first argument, like every native class method.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[(
    "Sniffer.sniff",
    native_dynamic_member("Sniffer.sniff", 2, 3, &["self", "sample", "delimiters"]),
)];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

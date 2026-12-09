//! `_ssl` stdlib module spec.

use super::super::prelude::*;

use super::ssl::SSL;

/// `_ssl`: the C module `ssl` wraps. Hydro implements TLS natively and has no
/// separate C layer, so the alias reuses `ssl`'s tables (the class/constant
/// values must stay identical and calls must reach one implementation).
pub static _SSL: ModuleSpec = ModuleSpec {
    name: "_ssl",
    functions: SSL.functions,
    constants: SSL.constants,
};

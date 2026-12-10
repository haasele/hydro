//! Supplemental `FunctionSpec` entries owned by `hashlib`.
//!
//! The hash/HMAC instance method bodies carry these bare native names; the
//! receiver's hidden state selects HASH vs HMAC inside
//! `hashlib::bare_method_dispatch`.

use hydro_ir::stdlib;

use crate::modules::native_member;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    ("update", native_member("update", 2, 2)),
    ("digest", native_member("digest", 1, 2)),
    ("hexdigest", native_member("hexdigest", 1, 2)),
    ("copy", native_member("copy", 1, 1)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

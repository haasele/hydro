//! Supplemental `FunctionSpec` entries owned by `functools`.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "_singledispatchmethod_get.__init__",
        native_member("_singledispatchmethod_get.__init__", 4, usize::MAX),
    ),
    (
        "_singledispatchmethod_get.__repr__",
        native_member("_singledispatchmethod_get.__repr__", 1, 1),
    ),
    (
        "_cmp_key_call",
        native_member("_cmp_key_call", 2, 2),
    ),
    ("_cmp_key_lt", native_member("_cmp_key_lt", 2, 2)),
    ("_cmp_key_gt", native_member("_cmp_key_gt", 2, 2)),
    ("_cmp_key_le", native_member("_cmp_key_le", 2, 2)),
    ("_cmp_key_ge", native_member("_cmp_key_ge", 2, 2)),
    ("_cmp_key_eq", native_member("_cmp_key_eq", 2, 2)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

//! `atexit` stdlib module spec.

use super::super::prelude::*;

/// `atexit`: LIFO shutdown callbacks.
pub static ATEXIT: ModuleSpec = ModuleSpec {
    name: "atexit",
    functions: &[
        kw_dynamic("register", 1, usize::MAX, Type::Any, &["func"]),
        f("unregister", 1, 1, Type::None),
        f("_run_exitfuncs", 0, 0, Type::None),
        f("_clear", 0, 0, Type::None),
        // `_ncallbacks()`: the number of registered callbacks.
        f("_ncallbacks", 0, 0, Type::Int),
    ],
    constants: &[],
};

//! `runpy` stdlib module spec.

use super::super::prelude::*;

/// `runpy`: the module runner. Hydro has no module execution ABI, so
/// `run_module` is the only declared entry point; the runtime raises an
/// explicit error when it cannot execute the target.
pub static RUNPY: ModuleSpec = ModuleSpec {
    name: "runpy",
    functions: &[
        kw(
            "run_module",
            1,
            4,
            Type::Any,
            &["mod_name", "init_globals", "run_name", "alter_sys"],
        ),
        // `_get_module_details(mod_name)`: the internal helper that resolves
        // the module metadata `run_module` executes.
        f("_get_module_details", 1, 1, Type::Any),
        // `_get_main_module_details(error=ImportError)`: resolves `__main__`
        // the same way, converting the "cannot find `__main__`" failure into
        // the caller-selected exception class (3.14 signature).
        kw("_get_main_module_details", 0, 1, Type::Tuple, &["error"]),
    ],
    constants: &[],
};

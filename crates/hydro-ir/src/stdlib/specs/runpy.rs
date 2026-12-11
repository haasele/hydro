//! `runpy` stdlib module spec.

use super::super::prelude::*;

/// `runpy`: the module runner. Hydro has no module execution ABI, so
/// `run_module` reports it cannot execute a precompiled module, while
/// `run_path` uses the runtime source compiler to execute a file.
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
        // `run_path(path_name, init_globals=None, run_name=None)`: executes a
        // source file in a fresh namespace and returns the resulting globals.
        kw(
            "run_path",
            1,
            3,
            Type::Dict,
            &["path_name", "init_globals", "run_name"],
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

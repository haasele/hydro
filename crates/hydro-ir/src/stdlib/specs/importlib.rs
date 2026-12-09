//! `importlib` stdlib module spec.

use super::super::prelude::*;

/// `importlib`: dynamic imports of native modules and the Unicode-table shim.
///
/// The dotted submodules are native Hydro modules, so `importlib.util` and
/// friends never fall through to CPython's package files. They are also
/// exposed as module attributes (`importlib.util`) for code that imports the
/// top-level package and then reaches a submodule.
pub(crate) static IMPORTLIB_FUNCTIONS: [FunctionSpec; 7] = [
        kw("import_module", 1, 2, Type::Any, &["name", "package"]),
        kw("reload", 1, 1, Type::Any, &["module"]),
        f("invalidate_caches", 0, 0, Type::None),
        // `_gcd_import(name, package=None, level=0)`: the bootstrap primitive
        // behind `import_module` (also reachable as
        // `_frozen_importlib._gcd_import`).
        f("_gcd_import", 1, 3, Type::Any),
        // Internal frozen-bootstrap hooks `importlib/__init__.py` and `pydoc`
        // reach through `_frozen_importlib`.
        f("_find_spec", 2, 3, Type::Any),
        f("_exec", 2, 2, Type::None),
        f("_setup", 2, 2, Type::None),
];

pub(crate) static IMPORTLIB_CONSTANTS: [ConstantSpec; 7] = [
        c("util", Type::Any),
        c("machinery", Type::Any),
        c("metadata", Type::Any),
        c("resources", Type::Any),
        // `importlib.abc`: the abstract loader/finder classes.
        c("abc", Type::Any),
        // `importlib._bootstrap`: the frozen bootstrap module `pkgutil` reads
        // (`_bootstrap._find_spec`); the runtime serves the module value.
        c("_bootstrap", Type::Any),
        // `importlib._bootstrap_external`: the frozen external bootstrap
        // module, whose public surface is `importlib.machinery`.
        c("_bootstrap_external", Type::Any),
];

pub static IMPORTLIB: ModuleSpec = ModuleSpec {
    name: "importlib",
    functions: &IMPORTLIB_FUNCTIONS,
    constants: &IMPORTLIB_CONSTANTS,
};

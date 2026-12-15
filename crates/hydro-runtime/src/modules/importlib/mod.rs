//! `importlib`: dynamic imports, reload and cache invalidation.
//!
//! Hydro resolves ordinary imports statically. `import_module` exists for code
//! that selects a module name at runtime: the runtime registry (`sys.modules`)
//! knows every native module from `hydro_ir::stdlib`, every compiled user
//! module discovered in the globals store, and every module materialised here.
//! Importing a registered name returns that exact module value so identity
//! matches `sys.modules[name]`.
//!
//! A name that is not registered is resolved the way CPython's importer does:
//! the parent package is imported first, then `sys.meta_path` is walked in
//! order (`BuiltinImporter`, `FrozenImporter`, `PathFinder` and program-defined
//! finders at their exact positions). Any pure-Python module or package found
//! on the search roots — including nested packages and the vendored
//! `__hello__` / `__phello__` source modules — is materialised: a real module
//! object with the discovered spec's metadata is published in `sys.modules`
//! and, for a source module, its body is executed through the runtime
//! `compile`/`exec` evaluator so its bindings are real. A source module
//! compiled into the program keeps its ahead-of-time body; its loader reports
//! the already-run module instead of executing it twice.
//!
//! The dotted submodules live in their own native modules
//! ([`importlib_util`](crate::modules::importlib_util),
//! [`importlib_machinery`](crate::modules::importlib_machinery),
//! [`importlib_metadata`](crate::modules::importlib_metadata) and
//! [`importlib_resources`](crate::modules::importlib_resources)), so importing
//! `importlib.metadata` never compiles the vendored package sources.
//!
//! `reload` re-imports native modules (the built-in loader's documented
//! no-op) and reports a precise `ImportError` for compiled Python modules,
//! which have no runtime execution engine. The only remaining placeholder is
//! the generated Unicode width tables (`rich._unicode_data.unicodeX`): their
//! synthesized `cell_table` reports a single default-width range for every
//! codepoint instead of failing the import. The real per-width tables are not
//! bundled.

use crate::exc::{self, IMPORT_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::value;
use crate::value::NONE;

use super::ModuleDef;
use super::*;
use crate::modules::importlib_machinery as machinery;
use crate::modules::importlib_util;

mod specs;

pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

/// Placeholder modules that are still synthesized on demand.
const UNICODE_TABLE_PREFIX: &str = "rich._unicode_data";

/// Handles the bootstrap primitives of the `importlib` spelling before the
/// public `importlib` surface.
fn call_module(_module: &str, function: &str, args: &[i64]) -> i64 {
    match function {
        // `_frozen_importlib` aliases `importlib`, and both spellings reach
        // the bootstrap import primitive through this arm.
        "_gcd_import" => importlib_gcd_import(args),
        "_find_spec" => crate::modules::importlib_util::call(
            "find_spec",
            &args[..args.len().min(1)],
        ),
        "_exec" => exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "importlib._bootstrap._exec() is not implemented: Hydro links modules statically",
        ),
        "_setup" => NONE,
        _ => call(function, args),
    }
}

/// Exposes the nested `importlib` submodules as their registered module
/// values so attribute identity holds.
fn constant_module(_module: &str, name: &str) -> Option<i64> {
    match name {
        "util" | "machinery" | "metadata" | "resources" => Some(
            crate::modules::registry_lookup(&format!("importlib.{name}"))
                .unwrap_or_else(|| value::module_value(format!("importlib.{name}"))),
        ),
        _ => None,
    }
}

/// Materialises the frozen bootstrap modules and the `_gcd_import` function
/// value.
fn getattr_module(_module: &str, name: &str) -> Option<i64> {
    match name {
        "_bootstrap" => Some(importlib_bootstrap_module()),
        "_bootstrap_external" => Some(machinery::importlib_bootstrap_external_module()),
        "_gcd_import" => Some(value::native_function_new("importlib", "_gcd_import", 3)),
        _ => None,
    }
}

/// Dispatches a native `importlib` function. Arity is enforced by the central
/// spec before this point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "import_module" => import_module(
            args.first().copied().unwrap_or(value::NONE),
            args.get(1).copied().unwrap_or(value::NONE),
        ),
        "reload" => reload(args.first().copied().unwrap_or(value::NONE)),
        "invalidate_caches" => {
            invalidate_caches();
            value::NONE
        }
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'importlib' has no attribute '{function}'"),
        ),
    }
}

/// `importlib.reload(module)`.
///
/// CPython asks the module's loader to execute the module body again. Hydro
/// compiles module bodies ahead of time, so a pure-Python module cannot be
/// re-executed at runtime: re-running it would either be a silent no-op or a
/// partially reinitialized module, both worse than failing. Native modules are
/// the exception — their loader is the built-in importer, whose reload is a
/// documented no-op returning the same module.
fn reload(module_arg: i64) -> i64 {
    let Some(module) = value::as_module(module_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "reload() argument must be a module, not '{}'",
                value::type_name(module_arg)
            ),
        );
    };
    let name = module.name().to_string();
    if crate::modules::registry_lookup(&name) != Some(module_arg) {
        return exc::raise_with_message(IMPORT_ERROR, &format!("module {name} not in sys.modules"));
    }
    if hydro_ir::stdlib::module(&name).is_some() {
        // Built-in loader: `exec_module` is a no-op, so reload returns the
        // same module object.
        return module_arg;
    }
    if name == UNICODE_TABLE_PREFIX || name.starts_with("rich._unicode_data.") {
        return unicode_table_placeholder();
    }
    exc::raise_with_message(
        IMPORT_ERROR,
        &format!(
            "cannot reload '{name}': Hydro compiles Python modules ahead of time \
             and has no runtime execution engine for module bodies"
        ),
    )
}

/// `importlib.invalidate_caches()`.
///
/// CPython calls the `invalidate_caches()` hook of every finder on
/// `sys.meta_path`; the discovered-distribution cache is cleared as well
/// because `importlib.metadata`'s finder is not installed on the default meta
/// path. A finder without the hook is skipped, exactly like CPython.
fn invalidate_caches() {
    crate::modules::importlib_metadata::invalidate_caches();
    let meta_path = crate::modules::module_get_by_name("sys", "meta_path");
    if exc::pending() {
        exc::clear();
        return;
    }
    let Some(finders) = value::as_list(meta_path) else {
        return;
    };
    let roots = crate::heap::root_values(&[meta_path]);
    for finder in finders {
        let hook = crate::core::methods::getattr(
            *finder,
            "invalidate_caches".as_ptr(),
            "invalidate_caches".len(),
        );
        if exc::pending() {
            // A finder without the optional hook is not an error.
            exc::clear();
            continue;
        }
        crate::builtins::call(hook, 0, std::ptr::null());
        if exc::pending() {
            exc::clear();
        }
    }
    crate::heap::release_roots(roots);
}

/// `importlib.import_module(name, package=None)`.
///
/// A relative name (`".sub"`, `"..sibling"`) is resolved against `package`
/// first, exactly like CPython. The absolute name is then imported with
/// CPython's order: `sys.modules` first, the parent package next (so a
/// compiled package's initializer runs and a source package on the search
/// roots becomes a real module namespace carrying its `__path__`), then the
/// compiled-body registry, then `sys.meta_path` in order and finally the
/// extension loader.
///
/// A name nobody can satisfy raises `ModuleNotFoundError` with the exact
/// requested name, so callers' fallback/probe logic still runs. A pure-Python
/// module discovered on the search roots is *materialised* — a real module
/// object with the found spec's metadata, published in `sys.modules` — but its
/// body is not executed: Hydro has no runtime Python compiler for a module
/// that was not compiled into the program (see `SourceFileLoader`).
pub(crate) fn import_module(name_arg: i64, package_arg: i64) -> i64 {
    let Some(name) = value::as_str(name_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "import_module() argument must be str, not {}",
                value::type_name(name_arg)
            ),
        );
    };
    if name.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "Empty module name");
    }
    let name = match resolve_relative(name, package_arg) {
        Ok(name) => name,
        Err(raised) => return raised,
    };
    if name.split('.').any(|part| part.is_empty()) {
        return crate::builtins::module_not_found(&name);
    }
    if let Some(module) = crate::modules::registry_lookup(&name) {
        if module != NONE {
            return module;
        }
        // CPython refuses to import over an explicit `None` entry.
        return importlib_util::raise_module_not_found(
            &format!("import of {name} halted; None in sys.modules"),
            &name,
        );
    }
    // CPython always has `sys.modules["__main__"]`: the entry program. Hydro
    // compiles the entry module under that exact name, so expose its module
    // value even when the program has not bound any global yet.
    if name == "__main__" {
        return crate::modules::module_value_by_name("__main__");
    }
    if name == UNICODE_TABLE_PREFIX || name.starts_with("rich._unicode_data.") {
        return unicode_table_placeholder();
    }
    // The parent package comes first, exactly like `_find_and_load`: its
    // initializer may publish `__path__` the child resolution depends on.
    ensure_parent(&name);
    if exc::pending() {
        return NONE;
    }
    // A compiled unit whose body has not run yet: a C extension can import a
    // unit before the startup loop reaches it.
    crate::module_init::initialize(&name);
    if exc::pending() {
        return NONE;
    }
    if let Some(module) = crate::modules::registry_lookup(&name) {
        if module != NONE {
            return module;
        }
    }
    // `sys.meta_path` in order: native finder, frozen finder, the path finder
    // (implicit when `_install` has not run) and program-defined finders at
    // their exact position.
    let path = importlib_util::parent_finder_path(&name);
    let mut imported = importlib_util::meta_path_import(&name, path.as_deref());
    // Hydro resolves a dotted name per search root (`docs/STDLIB.md`): when
    // the parent package's own `__path__` does not hold the leaf, another
    // root can, so retry without the parent finder path. PathFinder itself
    // keeps CPython's strict `path` semantics.
    if imported.is_none() && path.is_some() && !exc::pending() {
        imported = importlib_util::meta_path_import(&name, None);
    }
    if let Some(module) = imported {
        if module != NONE {
            bind_child(&name, module);
        }
        return module;
    }
    if exc::pending() {
        return NONE;
    }
    // A compiled extension module reachable only through the extension roots
    // (`HYDRO_EXTENSION_PATH`, site-packages, ...).
    if let Some(module) = crate::modules::extension::import_module(&name) {
        if module != NONE {
            bind_child(&name, module);
        }
        return module;
    }
    crate::builtins::module_not_found(&name)
}

/// Publishes a freshly imported child module as `<parent>.<child>`, CPython's
/// final `_find_and_load_unlocked` step.
///
/// A module value owns the assignment directly; a namespace created by
/// `module_from_spec` (a pure-Python package discovered on the search roots)
/// stores the pair in its namespace mapping. A read-only parent is reported as
/// CPython's `ImportWarning` instead of failing the import.
pub(crate) fn bind_child(name: &str, module: i64) {
    let Some((parent, child)) = name.rsplit_once('.') else {
        return;
    };
    if child.is_empty() {
        return;
    }
    let Some(parent_module) = crate::modules::registry_lookup(parent) else {
        return;
    };
    if parent_module == NONE {
        return;
    }
    if let Some(mut pairs) = value::namespace_pairs_mut(parent_module) {
        let replaced = pairs
            .pairs
            .iter_mut()
            .find(|(key, _)| key.as_str() == child);
        match replaced {
            Some((_, slot)) => *slot = module,
            None => pairs.pairs.push((child.to_string(), module)),
        }
        drop(pairs);
        crate::heap::write_barrier_edge(parent_module, module);
        return;
    }
    crate::core::methods::setattr(parent_module, child.as_ptr(), child.len(), module);
    if exc::pending() && exc::pending_tag() == i64::from(exc::ATTRIBUTE_ERROR) {
        exc::clear();
        crate::modules::warnings::warn_category(
            &format!("Cannot set an attribute on '{parent}' for child module '{child}'"),
            exc::IMPORT_WARNING,
        );
    }
}

/// Materialises the parent package of `name`, CPython's first import step.
///
/// The parent is imported in full (its own ancestors first) exactly like
/// `_find_and_load_unlocked`'s `import_(parent)`: a compiled package's
/// initializer runs, a package found on the search roots becomes a real module
/// namespace, and a native package is published. Afterwards the parent must
/// expose `__path__`; a missing parent propagates its own `ModuleNotFoundError`
/// while a loaded non-package reports CPython's "is not a package" error.
fn ensure_parent(name: &str) {
    let Some((parent, _)) = name.rsplit_once('.') else {
        return;
    };
    if parent.is_empty() {
        return;
    }
    // A package the loader scheduled after its submodules has not run yet.
    // The submodule's body is executing while the package is still pending,
    // exactly the partially initialized parent CPython already has in
    // `sys.modules`; materialise that namespace instead of running the body
    // out of order (which would re-enter the still-running submodule).
    let mut scheduled = false;
    if crate::modules::registry_lookup(parent).is_none() {
        if crate::module_init::is_initializing() && crate::module_init::is_scheduled(parent) {
            crate::modules::module_value_by_name(parent);
            scheduled = true;
        } else {
            let parent_value = value::str_alloc(parent.to_string());
            let roots = crate::heap::root_values(&[parent_value]);
            let imported = import_module(parent_value, NONE);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return;
            }
            if imported == NONE {
                return;
            }
        }
    }
    let Some(module) = crate::modules::registry_lookup(parent) else {
        return;
    };
    if module == NONE || (!scheduled && !importlib_util::module_is_package(module)) {
        importlib_util::raise_module_not_found(
            &format!("No module named '{name}'; '{parent}' is not a package"),
            name,
        );
    }
}

/// Loads `spec` through its loader and publishes the result.
///
/// `module_from_spec` asks the loader for the module object and falls back to
/// a fresh module namespace; the loader's `exec_module` then runs, exactly the
/// two steps CPython's `_load(spec)` performs. This is the program-defined
/// finder path: Hydro's own finders materialise through
/// [`importlib_util::materialize_found`] instead, so a source module that is
/// not part of the program is never executed here.
pub(crate) fn load_spec(name: &str, spec: i64) -> i64 {
    let module = crate::modules::importlib_util::module_from_spec_value(spec);
    if exc::pending() {
        return module;
    }
    let loader = value::instance_attr(spec, "loader").unwrap_or(NONE);
    let roots = crate::heap::root_values(&[module]);
    crate::modules::publish_module(name, module);
    if loader != NONE {
        let exec = crate::core::methods::getattr(loader, "exec_module".as_ptr(), 11);
        if !exc::pending() {
            crate::builtins::call(exec, 1, &module as *const i64);
        } else {
            exc::clear();
        }
    }
    crate::heap::release_roots(roots);
    module
}

/// Resolves a relative module name against `package`.
///
/// One leading dot names the package itself, two dots its parent, and so on;
/// the remainder is appended as a dotted suffix. Absolute names pass through
/// unchanged. A relative name without a package raises `TypeError`, and
/// escaping the top-level package raises `ImportError`, matching CPython.
pub(crate) fn resolve_relative(name: &str, package_arg: i64) -> Result<String, i64> {
    if !name.starts_with('.') {
        return Ok(name.to_string());
    }
    let package = match value::as_str(package_arg) {
        Some(package) if !package.is_empty() => package,
        None if package_arg != NONE => {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "__package__ not set to a string",
            ));
        }
        _ => {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "the 'package' argument is required to perform a relative import for '{name}'"
                ),
            ));
        }
    };
    let dots = name.bytes().take_while(|byte| *byte == b'.').count();
    let rest = &name[dots..];
    let mut parts: Vec<&str> = package.split('.').filter(|part| !part.is_empty()).collect();
    let up = dots - 1;
    // `_resolve_name` removes `level - 1` components from the package; the
    // base package itself must survive.
    if up >= parts.len() {
        return Err(exc::raise_with_message(
            IMPORT_ERROR,
            "attempted relative import beyond top-level package",
        ));
    }
    parts.truncate(parts.len() - up);
    if !rest.is_empty() {
        parts.push(rest);
    }
    if parts.is_empty() {
        return Err(exc::raise_with_message(VALUE_ERROR, "Empty module name"));
    }
    Ok(parts.join("."))
}

/// Placeholder for the generated Unicode width tables.
///
/// The table exposes the `CellTable` fields as a namespace; one full-width
/// range keeps the binary search in `rich.cells` valid and reports width 1
/// for every codepoint.
fn unicode_table_placeholder() -> i64 {
    let range = value::tuple_new(vec![
        crate::ops::int_result(0),
        crate::ops::int_result(0x10FFFF),
        crate::ops::int_result(1),
    ]);
    let cell_table = value::namespace_new(vec![
        (
            "unicode_version".to_string(),
            value::str_alloc("0.0.0".to_string()),
        ),
        ("widths".to_string(), value::list_new(vec![range])),
        ("narrow_to_wide".to_string(), value::set_new(Vec::new())),
    ]);
    value::namespace_new(vec![("cell_table".to_string(), cell_table)])
}

/// Dispatch for the native `runpy` surface.
///
/// The runtime module table declares `runpy.run_module`; the entry point lives
/// here because it is defined in terms of `importlib`'s registry and spec
/// machinery. `mod.rs` forwards `runpy` calls to this function.
pub(crate) fn runpy_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "run_module" => run_module(args),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'runpy' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch for the native `runpy` surface.
pub(crate) fn runpy_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function != "run_module" {
        return exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'runpy' has no attribute '{function}'"),
        );
    }
    const PARAMETERS: [&str; 4] = ["mod_name", "init_globals", "run_name", "alter_sys"];
    let mut bound = args.to_vec();
    if bound.len() < PARAMETERS.len() {
        bound.resize(PARAMETERS.len(), value::NONE);
    }
    for (name, value) in keywords {
        let Some(slot) = PARAMETERS
            .iter()
            .position(|parameter| *parameter == name.as_str())
        else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("run_module() got an unexpected keyword argument '{name}'"),
            );
        };
        if slot < args.len() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("run_module() got multiple values for argument '{name}'"),
            );
        }
        bound[slot] = *value;
    }
    run_module(&bound)
}

/// `runpy.run_module(mod_name, init_globals=None, run_name=None,
/// alter_sys=False)`.
///
/// Hydro compiles module bodies ahead of time, so a module that is part of the
/// program has already executed. `run_module` returns the documented result: a
/// fresh dict holding that module's namespace (side effects are not repeated)
/// with `__name__` set to `run_name`, the module's spec/loader/file metadata,
/// and `init_globals` merged in first. Native modules have no code object, so
/// they raise CPython's `ImportError: No code object available for <name>`;
/// names outside the program fail with `No module named <name>`, and an
/// installed source file that was not compiled into the program reports that
/// Hydro has no runtime Python compiler rather than pretending to run it.
///
/// Package names follow CPython and execute the package's `__main__` submodule;
/// `alter_sys` is accepted but has no observable effect because the module is
/// never inserted into `sys.modules`.
pub(crate) fn run_module(args: &[i64]) -> i64 {
    let module_arg = args.first().copied().unwrap_or(value::NONE);
    let Some(mod_name) = value::as_str(module_arg).map(str::to_string) else {
        // CPython's `_get_module_details` probes `mod_name.startswith`, so the
        // error for a non-string is the attribute error, not a `TypeError`.
        return exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!(
                "'{}' object has no attribute 'startswith'",
                value::type_name(module_arg)
            ),
        );
    };
    if mod_name.starts_with('.') {
        return exc::raise_with_message(IMPORT_ERROR, "Relative module names not supported");
    }
    let init_globals = args.get(1).copied().unwrap_or(value::NONE);
    // The entry program always exists as `sys.modules["__main__"]`.
    if mod_name == "__main__" {
        crate::modules::module_value_by_name("__main__");
    }
    let mod_name = match redirect_package(mod_name) {
        Ok(name) => name,
        Err(raised) => return raised,
    };
    let run_name = match args.get(2).copied() {
        Some(name) if name != value::NONE => name,
        _ => value::str_alloc(mod_name.clone()),
    };
    if hydro_ir::stdlib::module(&mod_name).is_some() {
        // Built-in/frozen modules have no Python source to run, exactly like
        // CPython's `BuiltinImporter`.
        return exc::raise_with_message(
            IMPORT_ERROR,
            &format!("No code object available for {mod_name}"),
        );
    }
    if crate::modules::registry_lookup(&mod_name).is_none() {
        if importlib_util::resolve_module(&mod_name).is_some() {
            return exc::raise_with_message(
                IMPORT_ERROR,
                &format!(
                    "cannot execute module '{mod_name}': Hydro has no runtime Python \
                     compiler; Python modules are compiled into the program ahead of time"
                ),
            );
        }
        return exc::raise_with_message(IMPORT_ERROR, &format!("No module named {mod_name}"));
    }
    // CPython merges `init_globals` only after the module's code is found, so
    // an invalid mapping surfaces only for an executable module.
    let init_pairs: Option<&'static [(i64, i64)]> = if init_globals == value::NONE {
        None
    } else if let Some(pairs) = value::as_dict(init_globals) {
        Some(pairs)
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object is not iterable",
                value::type_name(init_globals)
            ),
        );
    };
    module_globals_dict(&mod_name, run_name, init_pairs)
}

/// Resolves CPython's package rule for `run_module`: running a package name
/// executes `<package>.__main__` and fails if that submodule does not exist.
fn redirect_package(mod_name: String) -> Result<String, i64> {
    let Some(found) = importlib_util::resolve_module(&mod_name) else {
        return Ok(mod_name);
    };
    // A package is known by its search locations; a compiled package whose
    // `__file__` was never materialised still marks itself through
    // `__path__`/`__package__`.
    let is_package = found.search_locations.is_some()
        || crate::core::globals::lookup(&mod_name, "__path__").is_some()
        || crate::core::globals::lookup(&mod_name, "__package__").and_then(value::as_str)
            == Some(mod_name.as_str());
    if !is_package {
        return Ok(mod_name);
    }
    let inner = format!("{mod_name}.__main__");
    if crate::modules::registry_lookup(&inner).is_some()
        || hydro_ir::stdlib::module(&inner).is_some()
        || importlib_util::resolve_module(&inner).is_some()
    {
        Ok(inner)
    } else {
        Err(exc::raise_with_message(
            IMPORT_ERROR,
            &format!(
                "No module named {inner}; '{mod_name}' is a package and cannot be \
                 directly executed"
            ),
        ))
    }
}

/// The result dict of `run_module`: the module's namespace snapshot plus the
/// metadata CPython's `_run_code`/`_init_module_attrs` would set.
fn module_globals_dict(
    mod_name: &str,
    run_name: i64,
    init_globals: Option<&'static [(i64, i64)]>,
) -> i64 {
    let spec = crate::core::globals::lookup(mod_name, "__spec__")
        .filter(|value| machinery::is_spec(*value))
        .unwrap_or_else(|| match importlib_util::resolve_module(mod_name) {
            Some(found) => importlib_util::spec_instance(&found),
            None => machinery::new_spec(mod_name, value::NONE, None, None, false),
        });
    let loader = value::instance_attr(spec, "loader").unwrap_or(value::NONE);
    let parent = value::instance_attr(spec, "parent").unwrap_or(value::NONE);
    let origin = value::instance_attr(spec, "origin").unwrap_or(value::NONE);
    let cached = value::instance_attr(spec, "cached").unwrap_or(value::NONE);
    let roots = crate::heap::root_values(&[spec, loader, parent, origin, cached, run_name]);

    let mut pairs: Vec<(i64, i64)> = Vec::new();
    for (name, item) in crate::core::globals::entries(mod_name) {
        // The metadata attributes are overwritten below; CPython never derives
        // them from the body for `run_module`'s result.
        if matches!(
            name.as_str(),
            "__name__" | "__spec__" | "__loader__" | "__package__" | "__file__" | "__cached__"
        ) {
            continue;
        }
        pairs.push((value::str_alloc(name), item));
    }
    if let Some(init) = init_globals {
        pairs.extend_from_slice(init);
    }
    pairs.push((value::str_alloc("__name__".to_string()), run_name));
    pairs.push((value::str_alloc("__spec__".to_string()), spec));
    pairs.push((value::str_alloc("__loader__".to_string()), loader));
    pairs.push((value::str_alloc("__package__".to_string()), parent));
    if origin != value::NONE {
        pairs.push((value::str_alloc("__file__".to_string()), origin));
    }
    if cached != value::NONE {
        pairs.push((value::str_alloc("__cached__".to_string()), cached));
    }
    let result = value::dict_new(pairs);
    crate::heap::release_roots(roots);
    result
}

fn importlib_bootstrap_module() -> i64 {
    const KEY: &str = "importlib._bootstrap.module";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let module = value::module_value("importlib._bootstrap".to_string());
    globals::registry_set(KEY, module);
    module
}

fn importlib_gcd_import(args: &[i64]) -> i64 {
    let name_arg = args.first().copied().unwrap_or(NONE);
    let Some(name) = value::as_str(name_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "module name must be str, not {}",
                value::type_name(name_arg)
            ),
        );
    };
    let level = match args.get(2).copied() {
        None | Some(NONE) => 0,
        Some(level) => match value::as_integer(level) {
            Some(level) => level,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("level must be an integer, not {}", value::type_name(level)),
                )
            }
        },
    };
    if level < 0 {
        return exc::raise_with_message(VALUE_ERROR, "level must be >= 0");
    }
    let package_arg = args.get(1).copied().unwrap_or(NONE);
    if level > 0 {
        let Some(package) = value::as_str(package_arg) else {
            return exc::raise_with_message(TYPE_ERROR, "__package__ not set to a string");
        };
        if package.is_empty() {
            return exc::raise_with_message(
                IMPORT_ERROR,
                "attempted relative import with no known parent package",
            );
        }
        // `_resolve_name`: `package.rsplit('.', level - 1)` keeps the
        // leftmost piece as the anchor. `rsplitn(level, ...)` yields the same
        // pieces right-to-left, without materialising `level` dots first.
        let Ok(level_width) = usize::try_from(level) else {
            return exc::raise_with_message(
                IMPORT_ERROR,
                "attempted relative import beyond top-level package",
            );
        };
        let mut bits: Vec<&str> = package.rsplitn(level_width, '.').collect();
        if bits.len() < level_width {
            return exc::raise_with_message(
                IMPORT_ERROR,
                "attempted relative import beyond top-level package",
            );
        }
        let Some(base) = bits.pop() else {
            return exc::raise_with_message(
                IMPORT_ERROR,
                "attempted relative import beyond top-level package",
            );
        };
        let resolved = if name.is_empty() {
            base.to_string()
        } else {
            format!("{base}.{name}")
        };
        let resolved = value::str_alloc(resolved);
        let roots = heap::root_values(&[resolved]);
        let result = call("import_module", &[resolved, NONE]);
        heap::release_roots(roots);
        return result;
    }
    if name.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "Empty module name");
    }
    call("import_module", &[name_arg, package_arg])
}

#[cfg(test)]
mod tests;

//! `runpy`: locate module code objects and run modules by name.
//!
//! Hydro compiles whole programs and has no bytecode objects, so the private
//! `_get_module_details` helpers diagnose the importing metadata truthfully
//! (relative names, missing modules and packages) and report the missing code
//! object instead of fabricating one. `run_module` itself is implemented by
//! the `importlib` machinery, which the call adapters below delegate to when
//! no detail helper matches.

use super::ModuleDef;

use crate::exc::{self, IMPORT_ERROR, TYPE_ERROR};
use crate::heap;
use crate::modules::{
    importlib_util, insert_namespace_entry, registry_lookup, remove_namespace_entry, sys_modules,
    sys_path,
};
use crate::value::{self, NONE, TRUE};
mod specs;
use specs::function_spec;

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(runpy_call_adapter),
    call_kw: Some(runpy_call_kw_adapter),
    getattr: Some(runpy_getattr),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// Positional `runpy` dispatch: the detail helpers, then `run_path`, then the
/// `importlib`-backed `run_module`.
fn runpy_call_adapter(function: &str, args: &[i64]) -> i64 {
    match runpy_details_call(function, args) {
        Some(result) => result,
        None if function == "run_path" => runpy_run_path(args),
        None => crate::modules::importlib::runpy_call(function, args),
    }
}

/// Keyword-aware `runpy` dispatch. `_get_main_module_details(error=...)` keeps
/// its keyword-only selector here; `run_module`'s binder has already moved its
/// declared names into positional slots.
fn runpy_call_kw_adapter(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function == "_get_main_module_details" {
        runpy_get_main_module_details_kw(args, keywords)
    } else if function == "run_path" {
        runpy_run_path_kw(args, keywords)
    } else {
        crate::modules::importlib::runpy_call_kw(function, args, keywords)
    }
}

/// Materialises the native function values for `runpy`'s callable surface.
fn runpy_getattr(name: &str) -> Option<i64> {
    match name {
        "run_module" => Some(value::native_function_new("runpy", "run_module", 4)),
        "run_path" => Some(value::native_function_new("runpy", "run_path", 3)),
        "_get_module_details" => Some(value::native_function_new(
            "runpy",
            "_get_module_details",
            2,
        )),
        "_get_main_module_details" => Some(value::native_function_new(
            "runpy",
            "_get_main_module_details",
            1,
        )),
        _ => None,
    }
}

fn runpy_details_call(function: &str, args: &[i64]) -> Option<i64> {
    match function {
        "_get_module_details" => Some(runpy_get_module_details(args)),
        "_get_main_module_details" => Some(runpy_get_main_module_details(args)),
        _ => None,
    }
}

/// `runpy.run_path(path_name, init_globals=None, run_name=None)`.
///
/// CPython opens the file, compiles it and runs the body in a fresh module
/// namespace. Hydro has a runtime source compiler
/// (`crate::core::compile_runtime`) for exactly this shape, so the file is compiled with
/// `compile(source, path_name, 'exec')` and executed through `exec()` against
/// a new dict seeded with CPython's `_run_code` metadata. The dict is returned
/// after the body runs; a missing path raises `FileNotFoundError`.
fn runpy_run_path(args: &[i64]) -> i64 {
    let path_arg = args.first().copied().unwrap_or(NONE);
    let path = if let Some(text) = value::as_path_like(path_arg) {
        text.to_string()
    } else if let Some(bytes) = value::as_bytes(path_arg) {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected str, bytes or os.PathLike object, not {}",
                value::type_name(path_arg)
            ),
        );
    };
    let init_globals = args.get(1).copied().unwrap_or(NONE);
    let init_pairs = if init_globals == NONE {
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
    let run_name = args
        .get(2)
        .copied()
        .filter(|name| *name != NONE)
        .unwrap_or_else(|| value::str_alloc("<run_path>".to_string()));
    let Some(run_name_text) = value::as_str(run_name) else {
        // CPython computes `run_name.rpartition(".")` before touching the
        // filesystem, so a non-str `run_name` is an attribute error.
        return exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!(
                "'{}' object has no attribute 'rpartition'",
                value::type_name(run_name)
            ),
        );
    };
    // `run_name.rpartition(".")[0]`: no dot means the empty package name.
    let package = run_name_text
        .rsplit_once('.')
        .map(|(package, _)| package)
        .unwrap_or("");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return exc::raise_with_message(
                exc::FILE_NOT_FOUND_ERROR,
                &format!(
                    "[Errno 2] No such file or directory: {}",
                    value::repr(path_arg)
                ),
            )
        }
        Err(error) => {
            return exc::raise_with_message(
                exc::OS_ERROR,
                &format!("{error}: {}", value::repr(path_arg)),
            )
        }
    };
    let source = value::bytes_new(bytes);
    let filename = value::str_alloc(path);
    // Root the values that must survive the allocations below: the source
    // bytes, the filename, and a freshly allocated default run name.
    let roots = heap::root_values(&[source, filename, run_name]);
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    if let Some(init) = init_pairs {
        pairs.extend_from_slice(init);
    }
    // The metadata `_run_code` writes after merging `init_globals`, so it
    // wins over same-named entries the caller supplied.
    pairs.push((value::str_alloc("__name__".to_string()), run_name));
    pairs.push((value::str_alloc("__file__".to_string()), filename));
    pairs.push((value::str_alloc("__cached__".to_string()), NONE));
    pairs.push((value::str_alloc("__doc__".to_string()), NONE));
    pairs.push((value::str_alloc("__loader__".to_string()), NONE));
    pairs.push((
        value::str_alloc("__package__".to_string()),
        value::str_alloc(package.to_string()),
    ));
    pairs.push((value::str_alloc("__spec__".to_string()), NONE));
    let namespace = value::dict_new(pairs);
    // The namespace is about to face compile/exec allocations, so root it
    // before allocating the mode string.
    let namespace_roots = heap::root_values(&[namespace]);
    let mode = value::str_alloc("exec".to_string());
    let mode_roots = heap::root_values(&[mode]);
    let code = crate::core::compile_runtime::builtin_compile(&[source, filename, mode]);
    if exc::pending() {
        heap::release_roots(mode_roots);
        heap::release_roots(namespace_roots);
        heap::release_roots(roots);
        return NONE;
    }
    let code_roots = heap::root_values(&[code]);
    let result = crate::core::compile_runtime::builtin_exec(&[code, namespace]);
    heap::release_roots(code_roots);
    heap::release_roots(mode_roots);
    heap::release_roots(namespace_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    let _ = result;
    namespace
}

/// Keyword entry point for `runpy.run_path(...)`.
///
/// The shared binder already moved declared parameter names into their
/// positional slots; any name left here is either unexpected or duplicates a
/// positional value.
fn runpy_run_path_kw(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    const PARAMETERS: [&str; 3] = ["path_name", "init_globals", "run_name"];
    let mut bound = args.to_vec();
    if bound.len() < PARAMETERS.len() {
        bound.resize(PARAMETERS.len(), NONE);
    }
    for (name, item) in keywords {
        let Some(slot) = PARAMETERS.iter().position(|parameter| *parameter == name) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("run_path() got an unexpected keyword argument '{name}'"),
            );
        };
        if slot < args.len() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("run_path() got multiple values for argument '{name}'"),
            );
        }
        bound[slot] = *item;
    }
    runpy_run_path(&bound)
}

fn runpy_get_module_details(args: &[i64]) -> i64 {
    let Some(name) = args.first().and_then(|arg| value::as_str(*arg)) else {
        return exc::raise_with_message(TYPE_ERROR, "_get_module_details() requires a str name");
    };
    if name.starts_with('.') {
        return exc::raise_with_message(IMPORT_ERROR, "Relative module names not supported");
    }
    let name_value = value::str_alloc(name.to_string());
    let roots = heap::root_values(&[name_value]);
    let spec = importlib_util::call("find_spec", &[name_value]);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    if spec == NONE {
        return exc::raise_with_message(IMPORT_ERROR, &format!("No module named {name}"));
    }
    let locations = value::instance_attr(spec, "submodule_search_locations").unwrap_or(NONE);
    if locations != NONE {
        return exc::raise_with_message(
            IMPORT_ERROR,
            &format!("{name} is a package and cannot be directly executed"),
        );
    }
    exc::raise_with_message(
        IMPORT_ERROR,
        &format!("No code object available for {name}"),
    )
}

/// `runpy._get_main_module_details(error=ImportError)`.
///
/// CPython's helper temporarily removes `__main__` from `sys.modules`, asks
/// `_get_module_details("__main__")` to locate a replacement and restores the
/// saved entry, converting a failure that names `__main__` into the caller's
/// `error` class (`can't find '__main__' module in <sys.path[0]>`, with
/// `name="__main__"` when `error` is an `ImportError` subclass).
///
/// Hydro compiles the entry program ahead of time and has no runtime source
/// compiler, so a replacement module can never be produced: the helper
/// performs the same lookup and restoration, then raises the same
/// `ImportError`-shaped failure. `_get_module_details` reports "No module
/// named __main__" (or "No code object available for __main__"), both of
/// which name `__main__`, so the conversion is the one CPython applies.
fn runpy_get_main_module_details(args: &[i64]) -> i64 {
    let import_error = exc::exception_class(IMPORT_ERROR);
    let error = match args.first().copied() {
        None | Some(NONE) => import_error,
        Some(class) => class,
    };
    // `issubclass(error, ImportError)` selects the `name` argument CPython
    // passes; a non-class `error` raises the same TypeError here.
    let is_import_error = crate::builtins::issubclass(error, import_error);
    if exc::pending() {
        return NONE;
    }
    let name_value = value::str_alloc("__main__".to_string());
    let roots = heap::root_values(&[name_value]);
    let modules = sys_modules();
    let saved = registry_lookup("__main__");
    // Keep the removed module reachable while the lookup allocates.
    let saved_roots = saved.map(|module| heap::root_values(&[module]));
    remove_namespace_entry(modules, "__main__");
    let result = runpy_get_module_details(&[name_value]);
    if let (Some(saved), Some(saved_roots)) = (saved, saved_roots) {
        insert_namespace_entry(modules, "__main__", saved);
        heap::release_roots(saved_roots);
    }
    heap::release_roots(roots);
    if !exc::pending() {
        return result;
    }
    let message = value::to_string(exc::pending_value());
    if !message.contains("__main__") {
        // Any other ImportError is re-raised unchanged, like CPython.
        return NONE;
    }
    exc::clear();
    let path = value::as_list(sys_path())
        .and_then(|entries| entries.first().copied())
        .unwrap_or(NONE);
    let rendered_path = if path == NONE {
        String::new()
    } else {
        value::repr(path)
    };
    let message_value =
        value::str_alloc(format!("can't find '__main__' module in {rendered_path}"));
    let roots = heap::root_values(&[message_value, error]);
    let mut argv = [message_value];
    let instance = crate::builtins::call(error, 1, argv.as_mut_ptr());
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    if is_import_error == TRUE {
        // CPython passes `name="__main__"` to an ImportError-shaped `error`.
        let name = value::str_alloc("__main__".to_string());
        let roots = heap::root_values(&[name, instance]);
        value::instance_setattr(instance, "name".to_string(), name);
        heap::release_roots(roots);
    }
    exc::raise_value(instance)
}

/// Keyword entry point for `runpy._get_main_module_details(error=...)`.
fn runpy_get_main_module_details_kw(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut bound = args.to_vec();
    for (name, item) in keywords {
        if name != "error" {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("_get_main_module_details() got an unexpected keyword argument '{name}'"),
            );
        }
        if !bound.is_empty() {
            return exc::raise_with_message(
                TYPE_ERROR,
                "_get_main_module_details() got multiple values for argument 'error'",
            );
        }
        bound.push(*item);
    }
    runpy_get_main_module_details(&bound)
}

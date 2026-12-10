//! `pathlib`: the native `Path` constructor and the pure-path classes.

use super::ModuleDef;
use super::*;

/// Names of the pure-path class family pydantic 2.14 looks up by identity.
///
/// `Path` is deliberately absent: it stays the module-level constructor
/// function. The five names below are cached class values (see
/// [`pathlib_class_value`]).
const PATHLIB_CLASSES: [&str; 5] = [
    "PurePath",
    "PosixPath",
    "WindowsPath",
    "PurePosixPath",
    "PureWindowsPath",
];

/// Returns the cached class value for a `pathlib` name, if it is one.
///
/// The class objects carry no Python-level methods: instantiating them is
/// routed back to [`pathlib_construct`], whose result is the same native
/// `pathlib.Path` value the `Path` constructor returns. That keeps path
/// arithmetic, `str()`/`os.fspath()` and the existing filesystem helpers
/// working while pydantic's class-identity comparisons hold.
pub(crate) fn pathlib_class_value(name: &str) -> Option<i64> {
    if !PATHLIB_CLASSES.contains(&name) {
        return None;
    }
    let key = format!("pathlib.{name}");
    if let Some(class) = globals::registry_get(&key) {
        return Some(class);
    }
    let class = value::class_new(name.to_string(), NONE, Vec::new());
    globals::registry_set(&key, class);
    Some(class)
}

/// Instantiates one of the cached pure-path classes, if `class` is one.
///
/// Called from the core class-call paths before generic instantiation. The
/// constructor accepts at most one positional path segment (the same shape
/// `pathlib.Path` supports) and no keywords. On a POSIX host `WindowsPath`
/// raises `NotImplementedError`, matching CPython; `PosixPath` does the same
/// on Windows. The `Pure*` classes are platform-independent, but they store
/// the raw text without Windows-specific parsing or normalisation.
pub(crate) fn pathlib_instantiate(
    class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> Option<i64> {
    let name = value::class_display_name(class)?;
    if !PATHLIB_CLASSES.contains(&name) {
        return None;
    }
    // Only the cached class value may take this path: a user class that
    // happens to be named `PurePath` keeps the generic constructor rules.
    if globals::registry_get(&format!("pathlib.{name}")) != Some(class) {
        return None;
    }
    if !keywords.is_empty() {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() takes no keyword arguments"),
        ));
    }
    // CPython checks the concrete filesystem flavour before touching the
    // arguments: a WindowsPath on POSIX is never constructible.
    if name == "WindowsPath" && !cfg!(windows) {
        return Some(exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "cannot instantiate 'WindowsPath' on your system",
        ));
    }
    if name == "PosixPath" && cfg!(windows) {
        return Some(exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "cannot instantiate 'PosixPath' on your system",
        ));
    }
    if args.len() > 1 {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() expected at most 1 argument, got {}", args.len()),
        ));
    }
    Some(pathlib_construct(name, args))
}

/// `pathlib.Path(path=None)`, `pathlib.cwd()` and `pathlib.home()`.
///
/// A keyword call arrives with `None` in every omitted slot (the frontend
/// fills the gaps), so `None` selects the documented default.
fn pathlib_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "Path" => pathlib_construct("Path", args),
        "cwd" => match std::env::current_dir() {
            Ok(path) => value::path_new(path.to_string_lossy().into_owned()),
            Err(error) => exc::raise_with_message(OS_ERROR, &format!("cwd: {error}")),
        },
        // `HOME` may be unset in minimal environments; CPython raises
        // `RuntimeError`, but the documented fallback here is `"."`.
        "home" => {
            let home = std::env::var_os("HOME")
                .map(|path| path.to_string_lossy().into_owned())
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| ".".to_string());
            value::path_new(home)
        }
        _ => missing_attribute("pathlib", function),
    }
}

/// Shared path value construction for `Path` and the pure-path classes.
fn pathlib_construct(constructor: &str, args: &[i64]) -> i64 {
    let arg = args.first().copied().unwrap_or(NONE);
    if arg == NONE {
        return value::path_new(".".to_string());
    }
    if let Some(text) = value::as_str(arg) {
        return value::path_new(text.to_string());
    }
    if let Some(state) = value::as_path(arg) {
        return value::path_new(state.path().to_string());
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{constructor}() argument must be str, not {}",
            value::type_name(arg)
        ),
    )
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(pathlib_call),
    constant: Some(|name| pathlib_class_value(name)),
    ..ModuleDef::EMPTY
};

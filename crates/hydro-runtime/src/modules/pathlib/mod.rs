//! `pathlib`: the native `Path` constructor and the pure-path classes.

use hydro_ir::{MethodKind, ParamKind};

use super::ModuleDef;
use super::*;

/// Python-visible names and registry keys of the pure-path class family
/// pydantic 2.14 looks up by identity.
///
/// `Path` is deliberately absent: it stays the module-level constructor
/// function. The five classes below are cached class values (see
/// [`pathlib_class_value`]).
const PATHLIB_CLASSES: [(&str, &str); 5] = [
    ("PurePath", "pathlib.PurePath"),
    ("PosixPath", "pathlib.PosixPath"),
    ("WindowsPath", "pathlib.WindowsPath"),
    ("PurePosixPath", "pathlib.PurePosixPath"),
    ("PureWindowsPath", "pathlib.PureWindowsPath"),
];

/// Returns the cached class value for a `pathlib` name, if it is one.
///
/// The class objects carry no Python-level methods: instantiating them is
/// routed back to [`pathlib_construct`], whose result is the same native
/// `pathlib.Path` value the `Path` constructor returns. That keeps path
/// arithmetic, `str()`/`os.fspath()` and the existing filesystem helpers
/// working while pydantic's class-identity comparisons hold.
pub(crate) fn pathlib_class_value(name: &str) -> Option<i64> {
    let (name, key) = PATHLIB_CLASSES
        .iter()
        .find_map(|&(candidate, key)| (candidate == name).then_some((candidate, key)))?;
    if let Some(class) = globals::registry_get(key) {
        return Some(class);
    }
    // A user subclass (`class PackagePath(PurePosixPath)`) is an ordinary
    // attribute bag whose native payload is a `Path` value. The inherited
    // `__init__` builds that payload from the variadic path segments.
    let init = value::native_function_new("pathlib", "PurePath.__init__", 2);
    let roots = crate::heap::root_values(std::slice::from_ref(&init));
    value::function_set_signature(
        init,
        vec![
            value::ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "pathsegments".to_string(),
                kind: ParamKind::VarArg,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, pathlib_init_entry as *const () as usize);
    let class = value::class_new_full(
        name.to_string(),
        NONE,
        vec![("__init__".to_string(), init, MethodKind::Normal)],
        vec![(value::NATIVE_PATHLIB_CLASS_MARKER.to_string(), value::TRUE)],
    );
    globals::registry_set(key, class);
    crate::heap::release_roots(roots);
    Some(class)
}

/// `PurePath.__init__(self, *pathsegments)` for a user subclass instance:
/// build the native `Path` payload the inherited path surface operates on.
pub(crate) extern "C" fn pathlib_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `(self, variadic_segments_list)`.
    let (instance, segments) = unsafe { (*argv, *argv.add(1)) };
    let args = value::as_list(segments).map(<[i64]>::to_vec).unwrap_or_default();
    let roots = crate::heap::root_values(&[instance, segments]);
    let path = pathlib_construct("Path", &args);
    if !exc::pending() {
        value::instance_setattr(instance, value::PATH_PAYLOAD_ATTR.to_string(), path);
    }
    crate::heap::release_roots(roots);
    NONE
}

/// Instantiates one of the cached pure-path classes, if `class` is one.
///
/// Called from the core class-call paths before generic instantiation. The
/// constructor is variadic like CPython's `PurePath(*pathsegments)` and takes
/// no keywords. On a POSIX host `WindowsPath` raises `NotImplementedError`,
/// matching CPython; `PosixPath` does the same on Windows. The `Pure*` classes
/// are platform-independent, but they store the raw text without
/// Windows-specific parsing or normalisation.
pub(crate) fn pathlib_instantiate(
    class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> Option<i64> {
    // Key on the registry class object: a user class that happens to be named
    // `PurePath` (or a cached sibling class is never one of these entries)
    // keeps the generic constructor rules.
    let name = PATHLIB_CLASSES
        .iter()
        .find_map(|&(name, key)| (globals::registry_get(key) == Some(class)).then_some(name))?;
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
///
/// CPython's constructors are variadic: every segment is appended with
/// `PathBuf::push` rules, so an absolute later segment resets the result
/// (`Path('/a', '/b') == '/b'`). An omitted keyword slot arrives as `None` and
/// is skipped; an empty segment list is `Path('.')`.
fn pathlib_construct(constructor: &str, args: &[i64]) -> i64 {
    let mut segments: Vec<String> = Vec::with_capacity(args.len());
    for arg in args {
        if *arg == NONE {
            continue;
        }
        if let Some(text) = value::as_str(*arg) {
            segments.push(text.to_string());
            continue;
        }
        if let Some(state) = value::as_path(*arg) {
            segments.push(state.path().to_string());
            continue;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{constructor}() argument must be str, not {}", value::type_name(*arg)),
        );
    }
    if segments.is_empty() {
        return value::path_new(".".to_string());
    }
    let mut joined = std::path::PathBuf::new();
    for segment in &segments {
        let part = std::path::Path::new(segment);
        if part.is_absolute() {
            joined = part.to_path_buf();
        } else {
            joined.push(part);
        }
    }
    if joined.as_os_str().is_empty() {
        joined.push(".");
    }
    value::path_new(joined.to_string_lossy().into_owned())
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(pathlib_call),
    constant: Some(pathlib_class_value),
    ..ModuleDef::EMPTY
};

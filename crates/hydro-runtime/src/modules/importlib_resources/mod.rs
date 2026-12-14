//! `importlib.resources`: resource access through a filesystem `Traversable`.
//!
//! `files(package)` resolves the package exactly like `importlib.util`
//! (`sys.path` discovery plus the runtime module registry) and returns a
//! native object whose methods operate on the real directory: `joinpath`,
//! `read_text`, `read_bytes`, `iterdir`, `is_file`, `is_dir`, `name`,
//! `__fspath__` and `open`.
//!
//! This is a filesystem-backed implementation. Zip archives and other
//! importers are not supported by Hydro's loader, so `files()` reports the
//! package location it actually found instead of fabricating a container.

use std::path::{Path, PathBuf};

use hydro_ir::MethodKind;

use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, LOOKUP_ERROR, OS_ERROR, TYPE_ERROR, UNICODE_DECODE_ERROR, VALUE_ERROR,
};
use crate::value::{self, NONE};

use super::ModuleDef;

use crate::modules::importlib_util as util;

const MODULE: &str = "importlib.resources";

const TRAVERSABLE_INIT: &str = "_traversable_init";
const TRAVERSABLE_JOINPATH: &str = "_traversable_joinpath";
const TRAVERSABLE_READ_TEXT: &str = "_traversable_read_text";
const TRAVERSABLE_READ_BYTES: &str = "_traversable_read_bytes";
const TRAVERSABLE_ITERDIR: &str = "_traversable_iterdir";
const TRAVERSABLE_IS_FILE: &str = "_traversable_is_file";
const TRAVERSABLE_IS_DIR: &str = "_traversable_is_dir";
const TRAVERSABLE_NAME: &str = "_traversable_name";
const TRAVERSABLE_FSPATH: &str = "_traversable_fspath";
const TRAVERSABLE_OPEN: &str = "_traversable_open";
const TRAVERSABLE_ENTER: &str = "_traversable_enter";
const TRAVERSABLE_EXIT: &str = "_traversable_exit";

/// Dispatches a native `importlib.resources` function. Arity is enforced by
/// the central spec before this point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "files" => files(args),
        "as_file" => as_file(args),
        "path" => legacy_path(args),
        "read_text" => legacy_read_text(args),
        "read_binary" => legacy_read_binary(args),
        "open_text" => legacy_open_text(args),
        "open_binary" => legacy_open_binary(args),
        "is_resource" => legacy_is_resource(args),
        TRAVERSABLE_INIT => traversable_init(args),
        TRAVERSABLE_ENTER => traversable_enter(args),
        TRAVERSABLE_EXIT => NONE,
        TRAVERSABLE_JOINPATH => joinpath(args),
        TRAVERSABLE_READ_TEXT => read_text(args),
        TRAVERSABLE_READ_BYTES => read_bytes(args),
        TRAVERSABLE_ITERDIR => iterdir(args),
        TRAVERSABLE_IS_FILE => is_file(args),
        TRAVERSABLE_IS_DIR => is_dir(args),
        TRAVERSABLE_NAME => name(args),
        TRAVERSABLE_FSPATH => fspath(args),
        TRAVERSABLE_OPEN => open(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{MODULE}' has no attribute '{function}'"),
        ),
    }
}

/// Materialises a `importlib.resources` module constant.
///
/// `ResourceReader` and `TraversableResources` are the `importlib.resources.abc`
/// interfaces CPython 3.14 re-exports/keeps; the class values are shared with
/// `importlib.abc` so `isinstance` checks work across both spellings.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "Traversable" => traversable_class(),
        "ResourceReader" => crate::modules::importlib_machinery::resource_reader_class(),
        "TraversableResources" => crate::modules::importlib_machinery::traversable_resources_class(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{MODULE}' has no attribute '{name}'"),
        ),
    }
}

fn traversable_class() -> i64 {
    const KEY: &str = "importlib.resources.Traversable";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let methods = vec![
        (
            "__init__".to_string(),
            native(TRAVERSABLE_INIT, 2),
            MethodKind::Normal,
        ),
        (
            "joinpath".to_string(),
            native(TRAVERSABLE_JOINPATH, usize::MAX),
            MethodKind::Normal,
        ),
        // `Traversable.__truediv__` is `joinpath(child)` (importlib.resources.abc),
        // used as `resources.files(pkg) / "data.txt"`.
        (
            "__truediv__".to_string(),
            native(TRAVERSABLE_JOINPATH, 2),
            MethodKind::Normal,
        ),
        (
            "read_text".to_string(),
            native(TRAVERSABLE_READ_TEXT, 3),
            MethodKind::Normal,
        ),
        (
            "read_bytes".to_string(),
            native(TRAVERSABLE_READ_BYTES, 1),
            MethodKind::Normal,
        ),
        (
            "iterdir".to_string(),
            native(TRAVERSABLE_ITERDIR, 1),
            MethodKind::Normal,
        ),
        (
            "is_file".to_string(),
            native(TRAVERSABLE_IS_FILE, 1),
            MethodKind::Normal,
        ),
        (
            "is_dir".to_string(),
            native(TRAVERSABLE_IS_DIR, 1),
            MethodKind::Normal,
        ),
        (
            "__fspath__".to_string(),
            native(TRAVERSABLE_FSPATH, 1),
            MethodKind::Normal,
        ),
        (
            "open".to_string(),
            native(TRAVERSABLE_OPEN, 5),
            MethodKind::Normal,
        ),
        // `as_file` yields the Traversable itself as a context manager; entering
        // it yields the filesystem path (the shared, no-tempfile case).
        (
            "__enter__".to_string(),
            native(TRAVERSABLE_ENTER, 1),
            MethodKind::Normal,
        ),
        (
            "__exit__".to_string(),
            native(TRAVERSABLE_EXIT, 4),
            MethodKind::Normal,
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, value, _)| *value).collect();
    let method_roots = crate::heap::root_values(&method_values);
    // `name` is a property, like CPython's `Traversable.name` (reading it
    // yields the final path component; it is not a callable).
    let attrs = vec![(
        "name".to_string(),
        value::property_new(native(TRAVERSABLE_NAME, 1), NONE, NONE),
    )];
    let attr_roots =
        crate::heap::root_values(&attrs.iter().map(|(_, value)| *value).collect::<Vec<_>>());
    let class = value::class_new_full("Traversable".to_string(), NONE, methods, attrs);
    let class_roots = crate::heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(attr_roots);
    crate::heap::release_roots(method_roots);
    class
}

fn native(function: &'static str, arity: usize) -> i64 {
    value::native_function_new(MODULE, function, arity)
}

fn traversable(path: PathBuf) -> i64 {
    let instance = value::instance_new(traversable_class());
    value::instance_setattr(
        instance,
        "_path".to_string(),
        value::str_alloc(path.to_string_lossy().into_owned()),
    );
    instance
}

fn path_of(receiver: i64) -> Result<PathBuf, i64> {
    match value::instance_attr(receiver, "_path").and_then(value::as_str) {
        Some(path) => Ok(PathBuf::from(path)),
        None => Err(exc::raise_with_message(
            VALUE_ERROR,
            "Traversable instance is not bound to a path",
        )),
    }
}

/// `files(package)`.
fn files(args: &[i64]) -> i64 {
    let package = args[0];
    let name = if let Some(text) = value::as_str(package) {
        text.to_string()
    } else if let Some(module) = value::as_module(package) {
        module.name().to_string()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "files() argument must be a module or str, not '{}'",
                value::type_name(package)
            ),
        );
    };
    if name.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "Empty module name");
    }
    if util::resolve_module(&name).is_none() {
        return crate::builtins::module_not_found(&name);
    }
    let Some(location) = util::package_location(&name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{name}' is not a package with a filesystem location"),
        );
    };
    traversable(location)
}

/// `as_file(path)`: return a context manager for the resource path.
///
/// Hydro's loader only serves filesystem resources, so no temporary copy is
/// needed: a Traversable is already its own context manager and a path-like
/// value is wrapped in one.
fn as_file(args: &[i64]) -> i64 {
    let value = args[0];
    if crate::value::instance_attr(value, "_path").is_some() {
        return value;
    }
    let Some(path) = crate::value::as_path_like(value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "as_file() argument must be a Traversable or path-like, not '{}'",
                crate::value::type_name(value)
            ),
        );
    };
    traversable(PathBuf::from(path.to_string()))
}

/// Resolves the deprecated `(anchor, *path_names)` resource form.
fn legacy_target(args: &[i64]) -> Result<PathBuf, i64> {
    let anchor = args.first().copied().unwrap_or(NONE);
    let name = if let Some(text) = value::as_str(anchor) {
        text.to_string()
    } else if let Some(module) = value::as_module(anchor) {
        module.name().to_string()
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "resource access argument must be a module or str, not '{}'",
                value::type_name(anchor)
            ),
        ));
    };
    if name.is_empty() {
        return Err(exc::raise_with_message(VALUE_ERROR, "Empty module name"));
    }
    let Some(location) = util::package_location(&name) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{name}' is not a package with a filesystem location"),
        ));
    };
    let mut path = location;
    for argument in &args[1..] {
        let Some(part) = value::as_path_like(*argument) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "resource path argument must be str or os.PathLike, not '{}'",
                    value::type_name(*argument)
                ),
            ));
        };
        path = PathBuf::from(value::join_paths(&path.to_string_lossy(), part));
    }
    Ok(path)
}

/// `path(anchor, *path_names)`: a context manager yielding the resource path.
fn legacy_path(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => traversable(path),
        Err(raised) => raised,
    }
}

fn legacy_read_text(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => read_resource_text(&path, None, None),
        Err(raised) => raised,
    }
}

fn legacy_read_binary(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => match std::fs::read(&path) {
            Ok(bytes) => value::bytes_new(bytes),
            Err(error) => read_error(&path, &error),
        },
        Err(raised) => raised,
    }
}

fn legacy_open_text(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => {
            let text = read_resource_text(&path, None, None);
            if exc::pending() {
                return text;
            }
            let Some(text) = value::as_str(text) else {
                return text;
            };
            value::file_new_read(path.to_string_lossy().into_owned(), text.to_string())
        }
        Err(raised) => raised,
    }
}

fn legacy_open_binary(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => match std::fs::read(&path) {
            Ok(bytes) => value::file_new_read_bytes(path.to_string_lossy().into_owned(), bytes),
            Err(error) => read_error(&path, &error),
        },
        Err(raised) => raised,
    }
}

fn legacy_is_resource(args: &[i64]) -> i64 {
    match legacy_target(args) {
        Ok(path) => value::bool_value(path.is_file()),
        Err(raised) => raised,
    }
}

/// Reads a resource as text with the deprecated helpers' `encoding`/`errors`
/// keywords.
fn read_resource_text(path: &Path, encoding: Option<i64>, errors: Option<i64>) -> i64 {
    let ascii = match check_encoding(encoding) {
        Ok(ascii) => ascii,
        Err(raised) => return raised,
    };
    let errors = match errors {
        Some(value) if value != NONE => match value::as_str(value) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "read_text() argument 'errors' must be str, not '{}'",
                        value::type_name(value)
                    ),
                )
            }
        },
        _ => "strict".to_string(),
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return read_error(path, &error),
    };
    if ascii && bytes.iter().any(|byte| *byte >= 0x80) {
        return exc::raise_with_message(
            UNICODE_DECODE_ERROR,
            &format!("'ascii' codec can't decode byte in '{}'", path.to_string_lossy()),
        );
    }
    match errors.as_str() {
        "strict" => match String::from_utf8(bytes) {
            Ok(text) => value::str_alloc(text),
            Err(error) => exc::raise_with_message(
                UNICODE_DECODE_ERROR,
                &format!(
                    "'utf-8' codec can't decode byte 0x{:02x} in '{}'",
                    error.as_bytes().first().copied().unwrap_or(0),
                    path.to_string_lossy()
                ),
            ),
        },
        "replace" => value::str_alloc(String::from_utf8_lossy(&bytes).into_owned()),
        "ignore" => value::str_alloc(
            String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|ch| *ch != '\u{FFFD}')
                .collect(),
        ),
        other => exc::raise_with_message(LOOKUP_ERROR, &format!("unknown error handler name '{other}'")),
    }
}

/// Keyword-aware dispatch for the deprecated resource helpers. The generic
/// binder consumes `anchor`; `encoding`/`errors` reach this arm.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function != "read_text" && function != "open_text" {
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}() got an unexpected keyword argument '{name}'"),
            );
        }
        return call(function, args);
    }
    let mut encoding = None;
    let mut errors = None;
    for (name, value) in keywords {
        match name.as_str() {
            "encoding" => encoding = Some(*value),
            "errors" => errors = Some(*value),
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{function}() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    let path = match legacy_target(args) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let text = read_resource_text(&path, encoding, errors);
    if function == "read_text" || exc::pending() {
        return text;
    }
    let Some(text) = value::as_str(text) else {
        return text;
    };
    value::file_new_read(path.to_string_lossy().into_owned(), text.to_string())
}

fn traversable_enter(args: &[i64]) -> i64 {
    // `as_file`/`path` yield the Traversable itself (CPython yields a
    // `pathlib.Path` here); it is path-like through `__fspath__` and keeps
    // the `name`/`read_*` surface callers use.
    args[0]
}

fn traversable_init(args: &[i64]) -> i64 {
    let receiver = args[0];
    let Some(path) = value::as_path_like(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Traversable() argument must be str or os.PathLike, not '{}'",
                value::type_name(args[1])
            ),
        );
    };
    value::instance_setattr(
        receiver,
        "_path".to_string(),
        value::str_alloc(path.to_string()),
    );
    NONE
}

/// `joinpath(*descendants)`.
fn joinpath(args: &[i64]) -> i64 {
    let mut path = match path_of(args[0]) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(raised) => return raised,
    };
    for argument in &args[1..] {
        let Some(part) = value::as_path_like(*argument) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "joinpath() argument must be str or os.PathLike, not '{}'",
                    value::type_name(*argument)
                ),
            );
        };
        path = value::join_paths(&path, part);
    }
    traversable(PathBuf::from(path))
}

/// Accepts the UTF-8 spellings Hydro's decoder understands; anything else is a
/// genuine `LookupError`, not a silently wrong decode.
fn check_encoding(encoding: Option<i64>) -> Result<bool, i64> {
    let Some(encoding) = encoding else {
        return Ok(false);
    };
    if encoding == NONE {
        return Ok(false);
    }
    let Some(text) = value::as_str(encoding) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "read_text() argument 'encoding' must be str, not '{}'",
                value::type_name(encoding)
            ),
        ));
    };
    match text.to_ascii_lowercase().replace('_', "-").as_str() {
        "" | "utf-8" | "utf8" => Ok(false),
        "ascii" | "us-ascii" => Ok(true),
        other => Err(exc::raise_with_message(
            LOOKUP_ERROR,
            &format!("unknown encoding: {other}"),
        )),
    }
}

/// `read_text(encoding=None, errors=None)`.
fn read_text(args: &[i64]) -> i64 {
    let path = match path_of(args[0]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let ascii = match check_encoding(args.get(1).copied()) {
        Ok(ascii) => ascii,
        Err(raised) => return raised,
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return read_error(&path, &error),
    };
    if ascii && bytes.iter().any(|byte| *byte >= 0x80) {
        return exc::raise_with_message(
            UNICODE_DECODE_ERROR,
            &format!(
                "'ascii' codec can't decode byte in '{}'",
                path.to_string_lossy()
            ),
        );
    }
    match String::from_utf8(bytes) {
        Ok(text) => value::str_alloc(text),
        Err(error) => exc::raise_with_message(
            UNICODE_DECODE_ERROR,
            &format!(
                "'utf-8' codec can't decode byte 0x{:02x} in '{}'",
                error.as_bytes().first().copied().unwrap_or(0),
                path.to_string_lossy()
            ),
        ),
    }
}

fn read_error(path: &Path, error: &std::io::Error) -> i64 {
    let tag = match error.kind() {
        std::io::ErrorKind::NotFound => exc::FILE_NOT_FOUND_ERROR,
        std::io::ErrorKind::PermissionDenied => exc::PERMISSION_ERROR,
        std::io::ErrorKind::IsADirectory => exc::IS_A_DIRECTORY_ERROR,
        _ => OS_ERROR,
    };
    exc::raise_with_message(tag, &format!("{}: '{}'", error, path.to_string_lossy()))
}

fn read_bytes(args: &[i64]) -> i64 {
    let path = match path_of(args[0]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    match std::fs::read(&path) {
        Ok(bytes) => value::bytes_new(bytes),
        Err(error) => read_error(&path, &error),
    }
}

/// `iterdir()` yields a list of `Traversable` values. A list is iterable in
/// Hydro, so `for child in package.iterdir()` works; CPython returns a lazy
/// iterator, which has no separate representation here.
fn iterdir(args: &[i64]) -> i64 {
    let path = match path_of(args[0]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return read_error(&path, &error),
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    children.sort();
    value::list_new(children.into_iter().map(traversable).collect())
}

fn is_file(args: &[i64]) -> i64 {
    match path_of(args[0]) {
        Ok(path) => value::bool_value(path.is_file()),
        Err(raised) => raised,
    }
}

fn is_dir(args: &[i64]) -> i64 {
    match path_of(args[0]) {
        Ok(path) => value::bool_value(path.is_dir()),
        Err(raised) => raised,
    }
}

fn name(args: &[i64]) -> i64 {
    match path_of(args[0]) {
        Ok(path) => value::str_alloc(
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        Err(raised) => raised,
    }
}

fn fspath(args: &[i64]) -> i64 {
    match path_of(args[0]) {
        Ok(path) => value::str_alloc(path.to_string_lossy().into_owned()),
        Err(raised) => raised,
    }
}

/// `open(mode='r', encoding=None, errors=None, newline=None)`.
///
/// Keyword arguments are bound by the positional slots the frontend fills;
/// the receiver is implicit. The native file object comes from the same
/// `io.open` implementation as `open()`.
fn open(args: &[i64]) -> i64 {
    let path = match path_of(args[0]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let mut io_args = Vec::with_capacity(args.len());
    io_args.push(value::str_alloc(path.to_string_lossy().into_owned()));
    io_args.extend_from_slice(&args[1..]);
    crate::modules::io_open(&io_args)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant: Some(|name| Some(constant(name))),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

//! `os.fspath` implementation shared by the os and io modules.

use super::super::*;

/// `os.fspath(path)`: `str` and `bytes` pass through unchanged; any other
/// value must be path-like, and its `__fspath__()` result (str or bytes) is
/// returned. `pathlib.Path` carries its text in a native payload rather than a
/// `__fspath__` method value, so it is answered directly.
pub(crate) fn os_fspath(path: i64) -> i64 {
    if value::as_str(path).is_some() || value::as_bytes(path).is_some() {
        return path;
    }
    if let Some(state) = value::as_path(path) {
        return value::str_alloc(state.path().to_string());
    }
    if let Some(instance) = value::as_instance(path) {
        if let Some(value::ClassEntry::Method(kind, function)) =
            value::class_lookup(instance.class, "__fspath__")
        {
            // Special methods go through the normal descriptor protocol: an
            // ordinary or `@property` method binds the instance, a
            // `@classmethod` binds the class, and a `@staticmethod` binds
            // nothing.
            let argv: Vec<i64> = match kind {
                hydro_ir::MethodKind::Normal | hydro_ir::MethodKind::Property => vec![path],
                hydro_ir::MethodKind::Classmethod => vec![instance.class],
                hydro_ir::MethodKind::Staticmethod => Vec::new(),
            };
            let result = crate::core::builtins::call(function, argv.len(), argv.as_ptr());
            if exc::pending() {
                return NONE;
            }
            if value::as_str(result).is_some() || value::as_bytes(result).is_some() {
                return result;
            }
            let ty = value::type_name_of(result);
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("expected __fspath__() to return str or bytes, not {ty}"),
            );
        }
    }
    let ty = value::type_name_of(path);
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("expected str, bytes or os.PathLike object, not {ty}"),
    )
}

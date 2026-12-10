//! OSError formatting shared by the os and importlib.machinery modules.

use super::super::*;

/// Raises `OSError` in CPython's `[Errno N] message[: 'path']` form and
/// returns the `None` dummy value.
pub(crate) fn os_error_from_io(function: &str, error: std::io::Error, path: Option<&str>) -> i64 {
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    let suffix = match path {
        Some(path) => format!(": '{path}'"),
        None => String::new(),
    };
    match error.raw_os_error() {
        Some(code) => exc::raise_with_message(
            OS_ERROR,
            &format!("{function}: [Errno {code}] {detail}{suffix}"),
        ),
        None => exc::raise_with_message(OS_ERROR, &format!("{function}: {detail}{suffix}")),
    }
}

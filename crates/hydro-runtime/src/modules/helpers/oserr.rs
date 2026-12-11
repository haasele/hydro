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
        Some(code) => {
            let message = format!("{function}: [Errno {code}] {detail}{suffix}");
            exc::raise_os_error_with_members(&message, i64::from(code), detail, path)
        }
        None => exc::raise_with_message(OS_ERROR, &format!("{function}: {detail}{suffix}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epipe_raises_broken_pipe_error_with_original_message() {
        exc::init();
        assert_eq!(
            os_error_from_io(
                "write",
                std::io::Error::from_raw_os_error(libc::EPIPE),
                None
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), i64::from(exc::BROKEN_PIPE_ERROR));
        let message = value::to_string(exc::pending_value());
        assert!(
            message.starts_with("write: [Errno 32]"),
            "unexpected message: {message}"
        );
    }

    #[test]
    fn enoent_raises_file_not_found_error_with_filename_member() {
        exc::init();
        assert_eq!(
            os_error_from_io(
                "open",
                std::io::Error::from_raw_os_error(libc::ENOENT),
                Some("/x"),
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), i64::from(exc::FILE_NOT_FOUND_ERROR));
        let exception = exc::pending_value();
        assert_eq!(
            value::as_str(exc::exception_attr(exception, "filename").expect("filename")),
            Some("/x")
        );
    }
}

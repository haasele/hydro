//! `_posixshmem`: POSIX shared-memory helpers (Unix only).
//!
//! `multiprocessing.shared_memory` and `multiprocessing.resource_tracker`
//! import this module on POSIX. `shm_open` wraps `shm_open(3)` and
//! `shm_unlink` wraps `shm_unlink(3)`, with CPython's argument shape: the
//! name must be a string beginning with `/`, `flags` carries the `os.O_*`
//! bits, and `mode` (default `0o777`) is the creation permission. `dir_fd` is
//! accepted for signature compatibility; POSIX shared-memory names are
//! global, so it has no effect.
//!
//! Failures raise `OSError` (the errno-derived subclass, so `FileExistsError`
//! works when `O_CREAT|O_EXCL` collides), and the returned descriptor is a
//! plain integer like CPython's. Non-Unix platforms raise `RuntimeError`.

use super::ModuleDef;

use crate::exc::{self, TYPE_ERROR, VALUE_ERROR};
#[cfg(unix)]
use crate::{modules::os_error_from_io, value};

#[cfg(unix)]
fn int_argument(function: &str, args: &[i64], index: usize, name: &str) -> Option<i64> {
    match args.get(index).copied().and_then(value::as_integer) {
        Some(number) => Some(number),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}(): argument '{name}' must be an integer"),
            );
            None
        }
    }
}

#[cfg(unix)]
fn name_argument(function: &str, args: &[i64], index: usize) -> Option<String> {
    match args.get(index).copied().and_then(value::as_str) {
        Some(name) => Some(name.to_string()),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}(): argument 'path' must be str"),
            );
            None
        }
    }
}

#[cfg(unix)]
fn check_name(function: &str, name: &str) -> Option<std::ffi::CString> {
    if !name.starts_with('/') {
        exc::raise_with_message(
            VALUE_ERROR,
            &format!("{function}(): path must begin with '/'"),
        );
        return None;
    }
    match std::ffi::CString::new(name) {
        Ok(path) => Some(path),
        Err(_) => {
            exc::raise_with_message(VALUE_ERROR, &format!("{function}(): embedded null byte"));
            None
        }
    }
}

#[cfg(unix)]
fn shm_open(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(name) = name_argument("shm_open", args, 0) else {
        return value::NONE;
    };
    let Some(flags) = int_argument("shm_open", args, 1, "flags") else {
        return value::NONE;
    };
    let mode = match keywords.iter().find(|(key, _)| key == "mode") {
        Some((_, raw)) => match value::as_integer(*raw) {
            Some(mode) => mode,
            None => {
                exc::raise_with_message(TYPE_ERROR, "shm_open(): argument 'mode' must be an integer");
                return value::NONE;
            }
        },
        None => args
            .get(2)
            .copied()
            .and_then(value::as_integer)
            .unwrap_or(0o777),
    };
    let Some(path) = check_name("shm_open", &name) else {
        return value::NONE;
    };
    // SAFETY: `path` is a valid NUL-terminated C string and the flags/mode are
    // plain integers; `shm_open` only reads them and reports failure with -1.
    let fd = unsafe {
        libc::shm_open(
            path.as_ptr(),
            flags as libc::c_int,
            mode as libc::mode_t,
        )
    };
    if fd < 0 {
        return os_error_from_io("shm_open", std::io::Error::last_os_error(), Some(&name));
    }
    value::encode_int(i64::from(fd)).unwrap_or(value::NONE)
}

#[cfg(unix)]
fn shm_unlink(args: &[i64]) -> i64 {
    let Some(name) = name_argument("shm_unlink", args, 0) else {
        return value::NONE;
    };
    let Some(path) = check_name("shm_unlink", &name) else {
        return value::NONE;
    };
    // SAFETY: `path` is a valid NUL-terminated C string; `shm_unlink` only
    // reads it and reports failure with -1.
    let result = unsafe { libc::shm_unlink(path.as_ptr()) };
    if result != 0 {
        return os_error_from_io("shm_unlink", std::io::Error::last_os_error(), Some(&name));
    }
    value::NONE
}

#[cfg(not(unix))]
fn unsupported(function: &str) -> i64 {
    exc::raise_with_message(
        crate::exc::RUNTIME_ERROR,
        &format!("{function} is only available on POSIX platforms"),
    )
}

/// Dispatches a native `_posixshmem` function.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    call_kw(function, args, &[])
}

/// Keyword-aware dispatch (`mode=`/`dir_fd=`).
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    #[cfg(not(unix))]
    let _ = (args, keywords);
    match function {
        #[cfg(unix)]
        "shm_open" => shm_open(args, keywords),
        #[cfg(unix)]
        "shm_unlink" => shm_unlink(args),
        #[cfg(not(unix))]
        "shm_open" | "shm_unlink" => unsupported(function),
        _ => exc::raise_with_message(
            crate::exc::ATTRIBUTE_ERROR,
            &format!("module '_posixshmem' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    ..ModuleDef::EMPTY
};

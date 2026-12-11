//! `fcntl`: file descriptor locking and control (Unix only).
//!
//! `fcntl(fd, cmd[, arg])` and `ioctl(fd, request[, arg[, mutate_flag]])`
//! accept CPython's two argument forms:
//!
//! * an integer, passed as the C `int` argument (the return value of the call
//!   is returned as the Python result);
//! * a bytes-like object (`bytes`, `bytearray`, `memoryview`, and — as a
//!   convenience — `str`, encoded as UTF-8), copied into a mutable buffer
//!   whose address is passed to the C call and whose contents are returned as
//!   `bytes`.
//!
//! `flock` locks a whole file; `lockf` applies a POSIX record lock. Failures
//! raise `OSError` (syscall), `TypeError` (argument type), `ValueError` (a
//! negative file descriptor or an invalid `whence`) or `OverflowError`
//! (integer out of range); no user input can panic. On non-Unix platforms
//! every function raises `RuntimeError`.

use super::ModuleDef;

#[cfg(unix)]
use crate::core::methods;
use crate::exc::{self, ATTRIBUTE_ERROR, OS_ERROR, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR};
#[cfg(unix)]
use crate::value::{self, NONE};

/// A type error raised from an argument check.
fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// Raises `OSError` for the current errno, without a `Hydro`-specific prefix
/// beyond the function name.
#[cfg(unix)]
fn raise_last_os_error(function: &str) -> i64 {
    let error = std::io::Error::last_os_error();
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    match error.raw_os_error() {
        Some(code) => {
            exc::raise_with_message(OS_ERROR, &format!("{function}: [Errno {code}] {detail}"))
        }
        None => exc::raise_with_message(OS_ERROR, &format!("{function}: {detail}")),
    }
}

/// Parses a required `int` argument that must fit in a C `int`.
#[cfg(unix)]
fn int32_arg(function: &str, args: &[i64], index: usize, name: &str) -> Option<libc::c_int> {
    let Some(&argument) = args.get(index) else {
        type_error(&format!(
            "{function}() missing required argument '{name}' (pos {})",
            index + 1
        ));
        return None;
    };
    match value::as_integer(argument) {
        Some(number) => match libc::c_int::try_from(number) {
            Ok(number) => Some(number),
            Err(_) => {
                exc::raise_with_message(
                    OVERFLOW_ERROR,
                    &format!("{function}(): argument '{name}' is out of range"),
                );
                None
            }
        },
        None if value::as_bigint(argument).is_some() => {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                &format!("{function}(): argument '{name}' is out of range"),
            );
            None
        }
        None => {
            type_error(&format!(
                "{function}() argument '{name}' must be an integer, not {}",
                value::type_name(argument)
            ));
            None
        }
    }
}

/// Parses a descriptor argument: an integer or an object with `fileno()`.
#[cfg(unix)]
fn descriptor_arg(function: &str, args: &[i64], index: usize, name: &str) -> Option<libc::c_int> {
    let Some(&argument) = args.get(index) else {
        type_error(&format!(
            "{function}() missing required argument '{name}' (pos {})",
            index + 1
        ));
        return None;
    };
    let number = if let Some(number) = value::as_integer(argument) {
        number
    } else {
        if value::as_bigint(argument).is_some() {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                &format!("{function}(): argument '{name}' is out of range"),
            );
            return None;
        }
        let method = methods::getattr(argument, b"fileno".as_ptr(), b"fileno".len());
        if exc::pending() {
            exc::clear();
            type_error(&format!(
                "{function}() argument '{name}' must be an integer or an object with a fileno() method, not {}",
                value::type_name(argument)
            ));
            return None;
        }
        let result = crate::builtins::call(method, 0, std::ptr::null());
        if exc::pending() {
            return None;
        }
        let Some(number) = value::as_integer(result) else {
            type_error(&format!(
                "{function}() fileno() must return an integer, not {}",
                value::type_name(result)
            ));
            return None;
        };
        number
    };
    if number < 0 {
        // CPython 3.14's `PyObject_AsFileDescriptor` rejects negative values
        // before the syscall; a closed-but-positive descriptor still reports
        // `OSError` from the call itself.
        exc::raise_with_message(
            VALUE_ERROR,
            &format!("file descriptor cannot be a negative integer ({number})"),
        );
        return None;
    }
    match libc::c_int::try_from(number) {
        Ok(number) => Some(number),
        Err(_) => {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                &format!("{function}(): argument '{name}' is out of range"),
            );
            None
        }
    }
}

/// Copies a bytes-like value (or `str`) into an owned byte buffer.
#[cfg(unix)]
fn buffer_value(argument: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(argument) {
        return Some(text.as_bytes().to_vec());
    }
    if let Some(bytes) = value::as_bytes(argument) {
        return Some(bytes.to_vec());
    }
    if let Some(bytes) = value::as_bytearray(argument) {
        return Some(bytes.clone());
    }
    let state = value::as_memoryview(argument)?;
    value::memoryview_bytes(state).ok()
}

/// Returns the `bytes` a buffer-form call produces, or raises a `TypeError`
/// describing the offending argument.
#[cfg(unix)]
fn buffer_or_type_error(function: &str, argument: i64) -> Option<Vec<u8>> {
    match buffer_value(argument) {
        Some(buffer) => Some(buffer),
        None => {
            type_error(&format!(
                "{function}() argument must be int or a bytes-like object, not {}",
                value::type_name(argument)
            ));
            None
        }
    }
}

/// `fcntl.fcntl(fd, cmd[, arg])`.
#[cfg(unix)]
fn fcntl_call(args: &[i64]) -> i64 {
    if args.len() < 2 {
        return type_error("fcntl() missing required arguments 'fd' and 'cmd'");
    }
    if args.len() > 3 {
        return type_error(&format!(
            "fcntl() takes at most 3 arguments ({} given)",
            args.len()
        ));
    }
    let Some(fd) = descriptor_arg("fcntl", args, 0, "fd") else {
        return NONE;
    };
    let Some(cmd) = int32_arg("fcntl", args, 1, "cmd") else {
        return NONE;
    };
    let Some(&argument) = args.get(2) else {
        // SAFETY: `fcntl` with two arguments is the variadic "no argument"
        // form, valid for commands such as `F_GETFD`.
        let result = unsafe { libc::fcntl(fd, cmd) };
        return if result < 0 {
            raise_last_os_error("fcntl")
        } else {
            value::encode_int(i64::from(result)).unwrap_or(NONE)
        };
    };
    if let Some(number) = value::as_integer(argument) {
        let Ok(raw) = libc::c_int::try_from(number) else {
            return exc::raise_with_message(OVERFLOW_ERROR, "fcntl(): argument 3 is out of range");
        };
        // SAFETY: a variadic call with one `int` argument.
        let result = unsafe { libc::fcntl(fd, cmd, raw) };
        return if result < 0 {
            raise_last_os_error("fcntl")
        } else {
            value::encode_int(i64::from(result)).unwrap_or(NONE)
        };
    }
    if value::as_bigint(argument).is_some() {
        return exc::raise_with_message(OVERFLOW_ERROR, "fcntl(): argument 3 is out of range");
    }
    let Some(mut buffer) = buffer_or_type_error("fcntl", argument) else {
        return NONE;
    };
    let length = buffer.len();
    if buffer.is_empty() {
        buffer.push(0);
    }
    // SAFETY: `buffer` is a mutable allocation of at least one byte and the
    // kernel writes no more than the command's own structure (the caller
    // sized the buffer for it, exactly as CPython documents).
    let result = unsafe { libc::fcntl(fd, cmd, buffer.as_mut_ptr() as *mut libc::c_void) };
    if result < 0 {
        return raise_last_os_error("fcntl");
    }
    value::bytes_new(buffer[..length].to_vec())
}

/// `fcntl.ioctl(fd, request[, arg[, mutate_flag]])`.
#[cfg(unix)]
fn ioctl_call(args: &[i64]) -> i64 {
    if args.len() < 2 {
        return type_error("ioctl() missing required arguments 'fd' and 'request'");
    }
    if args.len() > 4 {
        return type_error(&format!(
            "ioctl() takes at most 4 arguments ({} given)",
            args.len()
        ));
    }
    let Some(fd) = descriptor_arg("ioctl", args, 0, "fd") else {
        return NONE;
    };
    let Some(&request_value) = args.get(1) else {
        return type_error("ioctl() missing required argument 'request' (pos 2)");
    };
    let Some(request) = value::as_integer(request_value) else {
        return type_error(&format!(
            "ioctl() argument 'request' must be an integer, not {}",
            value::type_name(request_value)
        ));
    };
    // CPython passes the request through its unsigned 32-bit form, so the
    // low 32 bits are kept regardless of the Python integer's sign.
    let request32 = request as u32;
    let Some(&argument) = args.get(2) else {
        // SAFETY: the no-argument form passes the null pointer CPython uses
        // for the variadic slot.
        let result =
            unsafe { libc::ioctl(fd, request32 as _, std::ptr::null_mut::<libc::c_void>()) };
        return ioctl_int_result(result);
    };
    if let Some(number) = value::as_integer(argument) {
        // SAFETY: the C call receives the integer widened to `c_int`.
        let result = unsafe { libc::ioctl(fd, request32 as _, number as libc::c_int) };
        return ioctl_int_result(result);
    }
    if value::as_bigint(argument).is_some() {
        return exc::raise_with_message(OVERFLOW_ERROR, "ioctl(): argument 3 is out of range");
    }
    let Some(mut buffer) = buffer_or_type_error("ioctl", argument) else {
        return NONE;
    };
    let length = buffer.len();
    if buffer.is_empty() {
        buffer.push(0);
    }
    // SAFETY: `buffer` is a mutable allocation of at least one byte; the
    // request's structure lives inside the caller-provided length.
    let result =
        unsafe { libc::ioctl(fd, request32 as _, buffer.as_mut_ptr() as *mut libc::c_void) };
    if result < 0 {
        return raise_last_os_error("ioctl");
    }
    value::bytes_new(buffer[..length].to_vec())
}

/// Shared result handling for the integer forms of `ioctl`.
#[cfg(unix)]
fn ioctl_int_result(result: libc::c_int) -> i64 {
    if result < 0 {
        raise_last_os_error("ioctl")
    } else {
        value::encode_int(i64::from(result)).unwrap_or(NONE)
    }
}

/// `fcntl.flock(fd, operation)`.
#[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
fn flock_call(args: &[i64]) -> i64 {
    if args.len() < 2 {
        return type_error("flock() missing required arguments 'fd' and 'operation'");
    }
    if args.len() > 2 {
        return type_error(&format!(
            "flock() takes exactly 2 arguments ({} given)",
            args.len()
        ));
    }
    let Some(fd) = descriptor_arg("flock", args, 0, "fd") else {
        return NONE;
    };
    let Some(operation) = int32_arg("flock", args, 1, "operation") else {
        return NONE;
    };
    // SAFETY: `flock` only reads the descriptor and the operation bits.
    let result = unsafe { libc::flock(fd, operation) };
    if result < 0 {
        return raise_last_os_error("flock");
    }
    NONE
}

/// Solaris has no `flock(2)`.
#[cfg(any(target_os = "solaris", target_os = "illumos"))]
fn flock_call(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        exc::RUNTIME_ERROR,
        "flock() is not supported on this platform",
    )
}

/// `fcntl.lockf(fd, cmd, len=0, start=0, whence=0)`.
///
/// CPython does not call `lockf(3)`; it translates the `LOCK_*` command into a
/// `struct flock` and issues `F_SETLK` (non-blocking) or `F_SETLKW`. Passing
/// the raw `LOCK_EX | LOCK_NB` value to `lockf(3)` would be an invalid command
/// (`EINVAL`), which broke `mailbox`'s locking tests.
#[cfg(unix)]
fn lockf_call(args: &[i64]) -> i64 {
    if args.len() < 2 {
        return type_error("lockf() missing required arguments 'fd' and 'cmd'");
    }
    if args.len() > 5 {
        return type_error(&format!(
            "lockf() takes at most 5 arguments ({} given)",
            args.len()
        ));
    }
    let Some(fd) = descriptor_arg("lockf", args, 0, "fd") else {
        return NONE;
    };
    let Some(cmd) = int32_arg("lockf", args, 1, "cmd") else {
        return NONE;
    };
    // `len` and `start` are `off_t` values; a negative length is a legal
    // reversed range, exactly as in CPython, so they are not range-checked
    // beyond not fitting `off_t`.
    let length = match signed_off_arg("lockf", args, 2, "len") {
        Ok(value) => value,
        Err(error) => return error,
    };
    let start = match signed_off_arg("lockf", args, 3, "start") {
        Ok(value) => value,
        Err(error) => return error,
    };
    let whence = match args.get(4).copied() {
        None => 0i32,
        Some(_) => match int32_arg("lockf", args, 4, "whence") {
            Some(whence) => whence,
            None => return NONE,
        },
    };
    let lock_type = if cmd == libc::LOCK_UN {
        libc::F_UNLCK
    } else if cmd & libc::LOCK_SH != 0 {
        libc::F_RDLCK
    } else if cmd & libc::LOCK_EX != 0 {
        libc::F_WRLCK
    } else {
        return exc::raise_with_message(VALUE_ERROR, "unrecognized lockf argument");
    };
    // SAFETY: `flock` is a plain C struct; zeroing it before assigning every
    // field is valid.
    let mut request: libc::flock = unsafe { std::mem::zeroed() };
    request.l_type = lock_type as libc::c_short;
    request.l_whence = whence as libc::c_short;
    request.l_start = start;
    request.l_len = length;
    let operation = if cmd & libc::LOCK_NB != 0 {
        libc::F_SETLK
    } else {
        libc::F_SETLKW
    };
    // SAFETY: the descriptor and the fully initialized `flock` are valid for
    // the duration of the call.
    let result = unsafe { libc::fcntl(fd, operation, &mut request) };
    if result < 0 {
        return raise_last_os_error("lockf");
    }
    NONE
}

/// Parses an optional signed `off_t` argument (`len`/`start`).
#[cfg(unix)]
fn signed_off_arg(
    function: &str,
    args: &[i64],
    index: usize,
    name: &str,
) -> Result<libc::off_t, i64> {
    let Some(&argument) = args.get(index) else {
        return Ok(0);
    };
    match value::as_integer(argument) {
        Some(number) => libc::off_t::try_from(number).map_err(|_| {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                &format!("{function}(): argument '{name}' is out of range"),
            )
        }),
        None if value::as_bigint(argument).is_some() => Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            &format!("{function}(): argument '{name}' is out of range"),
        )),
        None => Err(type_error(&format!(
            "{function}() argument '{name}' must be an integer"
        ))),
    }
}

#[cfg(unix)]
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "fcntl" => fcntl_call(args),
        "ioctl" => ioctl_call(args),
        "flock" => flock_call(args),
        "lockf" => lockf_call(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'fcntl' has no attribute '{function}'"),
        ),
    }
}

#[cfg(not(unix))]
pub(crate) fn call(function: &str, _args: &[i64]) -> i64 {
    exc::raise_with_message(
        exc::RUNTIME_ERROR,
        &format!("fcntl.{function} is not available on this platform"),
    )
}

/// Module integer constants: the `F_*` commands, `LOCK_*` operations,
/// `FD_CLOEXEC`, and the `I_*` STREAMS commands where the platform has them.
#[cfg(unix)]
pub(crate) fn constant(name: &str) -> Option<i64> {
    let raw: i64 = match name {
        "F_DUPFD" => libc::F_DUPFD as i64,
        "F_GETFD" => libc::F_GETFD as i64,
        "F_SETFD" => libc::F_SETFD as i64,
        "F_GETFL" => libc::F_GETFL as i64,
        "F_SETFL" => libc::F_SETFL as i64,
        "F_GETLK" => libc::F_GETLK as i64,
        "F_SETLK" => libc::F_SETLK as i64,
        "F_SETLKW" => libc::F_SETLKW as i64,
        // `struct flock` lock types used by `fcntl.lockf`/`F_SETLK`.
        "F_RDLCK" => libc::F_RDLCK as i64,
        "F_WRLCK" => libc::F_WRLCK as i64,
        "F_UNLCK" => libc::F_UNLCK as i64,
        "F_GETOWN" => libc::F_GETOWN as i64,
        "F_SETOWN" => libc::F_SETOWN as i64,
        // Linux-specific commands, whose values are stable in the kernel ABI.
        // libc does not declare all of them on every target.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_GETSIG" => 11,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_SETSIG" => 10,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_SETLEASE" => 1024,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_GETLEASE" => 1025,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_NOTIFY" => 1026,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_DUPFD_CLOEXEC" => 1030,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_SETPIPE_SZ" => 1031,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_GETPIPE_SZ" => 1032,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_ADD_SEALS" => 1033,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "F_GET_SEALS" => 1034,
        // `F_DUPFD_CLOEXEC` also exists on the BSDs and macOS.
        #[cfg(any(
            target_vendor = "apple",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        "F_DUPFD_CLOEXEC" => libc::F_DUPFD_CLOEXEC as i64,
        // STREAMS commands exist only in the Solaris-family libc, where `pty`
        // pushes the `ptem`/`ldterm` modules after opening a terminal by hand.
        // Linux has no STREAMS, so these names stay absent there exactly as in
        // CPython's `fcntl`; the runtime does not invent values for them.
        #[cfg(any(target_os = "solaris", target_os = "illumos"))]
        "I_PUSH" => libc::I_PUSH as i64,
        #[cfg(any(target_os = "solaris", target_os = "illumos"))]
        "I_POP" => libc::I_POP as i64,
        #[cfg(any(target_os = "solaris", target_os = "illumos"))]
        "I_LOOK" => libc::I_LOOK as i64,
        #[cfg(any(target_os = "solaris", target_os = "illumos"))]
        "I_FLUSH" => libc::I_FLUSH as i64,
        // Portable values: `fdflag` and `flock(2)` operation bits.
        "FD_CLOEXEC" => 1,
        "LOCK_SH" => 1,
        "LOCK_EX" => 2,
        "LOCK_NB" => 4,
        "LOCK_UN" => 8,
        _ => return None,
    };
    Some(value::encode_int(raw).unwrap_or_else(|| value::bigint_new(raw.into())))
}

#[cfg(not(unix))]
pub(crate) fn constant(_name: &str) -> Option<i64> {
    None
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

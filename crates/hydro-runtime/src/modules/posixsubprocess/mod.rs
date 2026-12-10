//! `_posixsubprocess`: the native `fork_exec` primitive behind `subprocess`.
//!
//! Hydro ships CPython's pure-Python `subprocess` module; it reaches the
//! operating system through this accelerator exactly like CPython. The single
//! function, [`fork_exec`], forks the child, prepares its descriptors,
//! environment, credentials and working directory, and then calls `execve`.
//!
//! # Fork safety
//!
//! Everything that can allocate, decode filesystem names, call `__fspath__`
//! or otherwise run Python happens in the parent *before* `fork()`. After the
//! fork only raw libc calls run in the child: `fcntl`, `close`, `dup`/`dup2`,
//! `chdir`, `umask`, `signal`, `setsid`, `setpgid`, `setgroups`,
//! `setregid`/`setreuid`, `execve`/`execv` and `write`. The child therefore
//! never takes a Rust allocator or runtime lock, never formats, and never
//! touches the tracing collector.
//!
//! `preexec_fn` is the one documented CPython-compatible exception: user code
//! cannot run before the runtime's fork bookkeeping is rebuilt. The child
//! calls [`crate::process::child_after_fork`] (which resets the collector and
//! thread registries) *before* invoking the callable; that call is the single
//! point between `fork` and `exec` where allocation is allowed, and nothing
//! allocates before it.
//!
//! # Tracing GC
//!
//! While the parent decodes arguments, sequence items are copied into Rust
//! vectors that the conservative collector cannot scan, so they are published
//! with [`crate::heap::root_values`] until all `__fspath__` calls finish. The
//! child only ever holds raw C strings and integers prepared by the parent.
//!
//! # Errors
//!
//! Parent-side argument validation raises `TypeError`, `ValueError`,
//! `OverflowError` or `OSError` exactly where CPython does. Errors that happen
//! in the child before `exec` are serialised to the error pipe as
//! `"OSError:<hex errno>:<message>"` (or `"SubprocessError:0:<message>"` for a
//! failing `preexec_fn`) and the child exits with status 255, never returning
//! through Rust.

use super::ModuleDef;

#[cfg(unix)]
use std::ffi::CString;

#[cfg(unix)]
use num_bigint::BigInt;
#[cfg(unix)]
use num_traits::ToPrimitive;

#[cfg(unix)]
use crate::exc::{self, OS_ERROR, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR};
#[cfg(unix)]
use crate::value::{self, NONE};

/// `_PySequence_BytesToCharpArray` equivalent: the C strings plus the
/// NULL-terminated pointer array handed to `exec`.
#[cfg(unix)]
struct CharpArray {
    /// Keeps every C string alive for the lifetime of the child spec. The
    /// `CString` heap buffers do not move when this vector moves.
    strings: Vec<CString>,
    pointers: Vec<*const libc::c_char>,
}

#[cfg(unix)]
impl CharpArray {
    fn new(strings: Vec<CString>) -> Self {
        let mut pointers = Vec::with_capacity(strings.len() + 1);
        for string in &strings {
            pointers.push(string.as_ptr());
        }
        pointers.push(std::ptr::null());
        Self { strings, pointers }
    }

    fn pointer(&self) -> *const *const libc::c_char {
        self.pointers.as_ptr()
    }
}

/// Everything the child needs, fully materialised before `fork`.
#[cfg(unix)]
struct ChildSpec {
    argv: Option<CharpArray>,
    envp: Option<CharpArray>,
    exec: Vec<CString>,
    cwd: Option<CString>,
    fds_to_keep: Vec<libc::c_int>,
    close_fds: bool,
    p2cread: libc::c_int,
    p2cwrite: libc::c_int,
    c2pread: libc::c_int,
    c2pwrite: libc::c_int,
    errread: libc::c_int,
    errwrite: libc::c_int,
    errpipe_read: libc::c_int,
    errpipe_write: libc::c_int,
    restore_signals: bool,
    call_setsid: bool,
    pgid_to_set: libc::c_int,
    gid: Option<libc::gid_t>,
    extra_groups: Option<Vec<libc::gid_t>>,
    uid: Option<libc::uid_t>,
    child_umask: libc::c_int,
    preexec_fn: i64,
}

#[cfg(unix)]
fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

#[cfg(unix)]
fn value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

#[cfg(unix)]
fn overflow_error(message: &str) -> i64 {
    exc::raise_with_message(OVERFLOW_ERROR, message)
}

/// Parses a C `int` argument with CPython's clinic diagnostics.
#[cfg(unix)]
fn int_argument(args: &[i64], index: usize) -> Result<libc::c_int, i64> {
    let Some(&argument) = args.get(index) else {
        return Err(type_error("an integer is required"));
    };
    match value::as_integer(argument) {
        Some(number) => match libc::c_int::try_from(number) {
            Ok(number) => Ok(number),
            Err(_) => Err(overflow_error("Python int too large to convert to C int")),
        },
        None if value::as_bigint(argument).is_some() => {
            Err(overflow_error("Python int too large to convert to C int"))
        }
        None => Err(type_error("an integer is required")),
    }
}

/// The `pass_fds` / `fds_to_keep` sanity check from
/// `_sanity_check_python_fd_sequence`: non-negative, strictly ascending
/// integers that fit a C `int`.
#[cfg(unix)]
fn fd_sequence_is_valid(items: &[i64]) -> bool {
    let mut previous: i64 = -1;
    for &item in items {
        let Some(fd) = value::as_integer(item) else {
            return false;
        };
        if fd < 0 || fd <= previous || fd > i64::from(libc::c_int::MAX) {
            return false;
        }
        previous = fd;
    }
    true
}

/// Copies a sequence argument (list or tuple) so later `__fspath__` calls
/// cannot invalidate the borrow while the collector may run.
#[cfg(unix)]
fn sequence_items(argument: i64, what: &str) -> Result<Vec<i64>, i64> {
    match value::as_list(argument).or_else(|| value::as_tuple(argument)) {
        Some(items) => Ok(items.to_vec()),
        None => Err(type_error(&format!("{what} must be a sequence"))),
    }
}

/// Encodes one filesystem name as a NUL-terminated C string.
///
/// `os.fspath` runs once here (in the parent); `str` is encoded with the
/// filesystem encoding (UTF-8), `bytes` passes through unchanged, and an
/// embedded NUL is rejected like CPython's `FSConverter`.
#[cfg(unix)]
fn filesystem_cstring(argument: i64) -> Result<CString, i64> {
    let path = crate::modules::os_fspath(argument);
    if exc::pending() {
        return Err(NONE);
    }
    let data = if let Some(bytes) = value::as_bytes(path) {
        bytes.to_vec()
    } else if let Some(text) = value::as_str(path) {
        crate::modules::codecs::fsencode(text)
    } else {
        return Err(type_error("expected str, bytes or os.PathLike object"));
    };
    cstring_from_bytes(data)
}

/// Builds a NUL-terminated C string, rejecting an embedded NUL.
#[cfg(unix)]
fn cstring_from_bytes(data: Vec<u8>) -> Result<CString, i64> {
    if data.contains(&0) {
        return Err(value_error("embedded null character"));
    }
    CString::new(data).map_err(|_| value_error("embedded null character"))
}

/// Converts a sequence of path-like objects into C strings, rooting the
/// sequence items across the possible `__fspath__` calls.
#[cfg(unix)]
fn filesystem_cstrings(items: &[i64]) -> Result<Vec<CString>, i64> {
    let roots = crate::heap::root_values(items);
    let mut converted = Vec::with_capacity(items.len());
    let mut failure = None;
    for &item in items {
        match filesystem_cstring(item) {
            Ok(string) => converted.push(string),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    crate::heap::release_roots(roots);
    match failure {
        Some(error) => Err(error),
        None => Ok(converted),
    }
}

/// Converts the `env` list (already `b"NAME=VALUE"` lines) into C strings.
#[cfg(unix)]
fn environment_cstrings(items: &[i64]) -> Result<Vec<CString>, i64> {
    let roots = crate::heap::root_values(items);
    let mut converted = Vec::with_capacity(items.len());
    let mut failure = None;
    for &item in items {
        let Some(bytes) = value::as_bytes(item) else {
            failure = Some(type_error("env_list must be a sequence of bytes"));
            break;
        };
        match cstring_from_bytes(bytes.to_vec()) {
            Ok(string) => converted.push(string),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    crate::heap::release_roots(roots);
    match failure {
        Some(error) => Err(error),
        None => Ok(converted),
    }
}

/// How an integral id argument classifies against CPython's `uid_t`/`gid_t`
/// converters, which accept `-1` as "unset".
#[cfg(unix)]
enum IdValue {
    Unset,
    Value(u64),
    Negative,
    TooLarge,
    NotInteger,
}

#[cfg(unix)]
fn classify_id(argument: i64) -> IdValue {
    if let Some(number) = value::as_integer(argument) {
        return if number == -1 {
            IdValue::Unset
        } else if number < 0 {
            IdValue::Negative
        } else {
            IdValue::Value(number as u64)
        };
    }
    if let Some(number) = value::as_bigint(argument) {
        if number.sign() == num_bigint::Sign::Minus {
            return if *number == BigInt::from(-1) {
                IdValue::Unset
            } else {
                IdValue::Negative
            };
        }
        return match number.to_u64() {
            Some(number) => IdValue::Value(number),
            None => IdValue::TooLarge,
        };
    }
    IdValue::NotInteger
}

/// CPython's `_Py_Uid_Converter` / `_Py_Gid_Converter` result for `gid`/`uid`.
#[cfg(unix)]
fn id_argument(argument: i64, what: &str, maximum: u64) -> Result<Option<u64>, i64> {
    match classify_id(argument) {
        IdValue::Unset => Ok(None),
        IdValue::Value(number) if number > maximum => Err(overflow_error(&format!(
            "{what} is greater than maximum"
        ))),
        IdValue::Value(number) => Ok(Some(number)),
        IdValue::Negative => Err(overflow_error(&format!("{what} is less than minimum"))),
        IdValue::TooLarge => Err(overflow_error(&format!("{what} is greater than maximum"))),
        IdValue::NotInteger => Err(type_error(&format!(
            "{what} should be integer, not {}",
            value::type_name(argument)
        ))),
    }
}

/// Builds the `extra_groups` array, enforcing CPython's list/integer/range
/// checks. `-1` is a legitimate `gid_t` value here.
#[cfg(unix)]
fn extra_groups_argument(argument: i64) -> Result<Option<Vec<libc::gid_t>>, i64> {
    if argument == NONE {
        return Ok(None);
    }
    let Some(items) = value::as_list(argument) else {
        return Err(type_error("setgroups argument must be a list"));
    };
    if items.len() > maximum_groups() {
        return Err(value_error("too many extra_groups"));
    }
    let maximum = libc::gid_t::MAX as u64;
    let mut groups = Vec::with_capacity(items.len());
    for &item in items {
        match classify_id(item) {
            IdValue::Unset => groups.push(libc::gid_t::MAX),
            IdValue::Value(number) if number <= maximum => groups.push(number as libc::gid_t),
            _ => return Err(value_error("invalid group id")),
        }
    }
    Ok(Some(groups))
}

/// Linux does not bind `_SC_OPEN_MAX` in the `libc` crate; glibc and musl
/// both use 4. Other Unix targets take the constant from `libc`.
#[cfg(all(unix, target_os = "linux"))]
const SC_OPEN_MAX: libc::c_int = 4;
#[cfg(all(unix, not(target_os = "linux")))]
const SC_OPEN_MAX: libc::c_int = libc::_SC_OPEN_MAX;

/// Linux's `_SC_NGROUPS_MAX` (3); other Unix targets bind the constant.
#[cfg(all(unix, target_os = "linux"))]
const SC_NGROUPS_MAX: libc::c_int = 3;
#[cfg(all(unix, not(target_os = "linux")))]
const SC_NGROUPS_MAX: libc::c_int = libc::_SC_NGROUPS_MAX;

/// `NGROUPS_MAX` as reported by the C library (CPython falls back to 64 when
/// the query fails; Linux always reports 65536).
#[cfg(unix)]
fn maximum_groups() -> usize {
    // SAFETY: `sysconf` with a valid name is a pure query.
    let value = unsafe { libc::sysconf(SC_NGROUPS_MAX) };
    if value > 0 {
        value as usize
    } else {
        64
    }
}

/// The largest fd the child brute-force close loop considers.
#[cfg(unix)]
unsafe fn maximum_fd() -> libc::c_int {
    // SAFETY: `sysconf` with a valid name is a pure query and is
    // async-signal-safe; the caller is the post-fork child.
    let value = libc::sysconf(SC_OPEN_MAX);
    if value > 0 && value <= i64::from(libc::c_int::MAX) {
        value as libc::c_int
    } else {
        256
    }
}

/// `fork_exec` with CPython's argument list and parent-side semantics.
#[cfg(unix)]
fn fork_exec(args: &[i64]) -> i64 {
    if args.len() != 22 {
        return type_error(&format!(
            "fork_exec() takes exactly 22 arguments ({} given)",
            args.len()
        ));
    }

    let close_fds = value::truthy(args[2]);
    if value::as_tuple(args[3]).is_none() {
        return type_error(&format!(
            "fork_exec() argument 4 must be tuple, not {}",
            value::type_name(args[3])
        ));
    }
    let keep_items = value::as_tuple(args[3]).unwrap_or(&[]);

    let p2cread = match int_argument(args, 6) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let p2cwrite = match int_argument(args, 7) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let c2pread = match int_argument(args, 8) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let c2pwrite = match int_argument(args, 9) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let errread = match int_argument(args, 10) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let errwrite = match int_argument(args, 11) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let errpipe_read = match int_argument(args, 12) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let errpipe_write = match int_argument(args, 13) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let restore_signals = value::truthy(args[14]);
    let call_setsid = value::truthy(args[15]);
    let pgid_to_set = match int_argument(args, 16) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let child_umask = match int_argument(args, 20) {
        Ok(value) => value,
        Err(error) => return error,
    };

    if close_fds && errpipe_write < 3 {
        return value_error("errpipe_write must be >= 3");
    }
    if !fd_sequence_is_valid(keep_items) {
        return value_error("bad value(s) in fds_to_keep");
    }
    let fds_to_keep: Vec<libc::c_int> = keep_items
        .iter()
        .filter_map(|&item| value::as_integer(item))
        .map(|fd| fd as libc::c_int)
        .collect();

    let process_args = if args[0] == NONE {
        None
    } else {
        let items = match sequence_items(args[0], "argv") {
            Ok(items) => items,
            Err(error) => return error,
        };
        match filesystem_cstrings(&items) {
            Ok(strings) => Some(CharpArray::new(strings)),
            Err(error) => return error,
        }
    };
    let executable = {
        let items = match sequence_items(args[1], "executable_list") {
            Ok(items) => items,
            Err(error) => return error,
        };
        match filesystem_cstrings(&items) {
            Ok(strings) => strings,
            Err(error) => return error,
        }
    };
    let envp = if args[5] == NONE {
        None
    } else {
        let items = match sequence_items(args[5], "env_list") {
            Ok(items) => items,
            Err(error) => return error,
        };
        match environment_cstrings(&items) {
            Ok(strings) => Some(CharpArray::new(strings)),
            Err(error) => return error,
        }
    };
    let cwd = if args[4] == NONE {
        None
    } else {
        match filesystem_cstring(args[4]) {
            Ok(path) => Some(path),
            Err(error) => return error,
        }
    };

    let extra_groups = match extra_groups_argument(args[18]) {
        Ok(groups) => groups,
        Err(error) => return error,
    };
    let gid = if args[17] == NONE {
        None
    } else {
        match id_argument(args[17], "gid", libc::gid_t::MAX as u64) {
            Ok(value) => value.map(|gid| gid as libc::gid_t),
            Err(error) => return error,
        }
    };
    let uid = if args[19] == NONE {
        None
    } else {
        match id_argument(args[19], "uid", libc::uid_t::MAX as u64) {
            Ok(value) => value.map(|uid| uid as libc::uid_t),
            Err(error) => return error,
        }
    };

    let spec = ChildSpec {
        argv: process_args,
        envp,
        exec: executable,
        cwd,
        fds_to_keep,
        close_fds,
        p2cread,
        p2cwrite,
        c2pread,
        c2pwrite,
        errread,
        errwrite,
        errpipe_read,
        errpipe_write,
        restore_signals,
        call_setsid,
        pgid_to_set,
        gid,
        extra_groups,
        uid,
        child_umask,
        preexec_fn: args[21],
    };

    // SAFETY: `fork` has no memory-safety preconditions. Only libc calls run
    // in the child until `execve` (or the documented `preexec_fn` reset).
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let error = std::io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or(0);
        let detail = error
            .to_string()
            .split(" (os error")
            .next()
            .unwrap_or("")
            .to_string();
        return exc::raise_with_message(OS_ERROR, &format!("[Errno {code}] {detail}"));
    }
    if pid > 0 {
        return value::encode_int(i64::from(pid)).unwrap_or(NONE);
    }

    // SAFETY: post-fork child; the function never returns.
    unsafe { child_exec(&spec) }
}

/// Reads `errno` without allocating. Linux exposes the thread-local errno
/// directly; other Unix targets fall back to `std`'s allocation-free wrapper.
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn child_errno() -> libc::c_int {
    // SAFETY: `__errno_location` returns this thread's errno slot.
    unsafe { *libc::__errno_location() }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn child_errno() -> libc::c_int {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Reports the child-side failure on `errpipe_write` and exits 255.
#[cfg(unix)]
unsafe fn child_failure(errpipe_write: libc::c_int, error: libc::c_int, message: &[u8]) -> ! {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if error != 0 {
        write_all(errpipe_write, b"OSError:");
        let mut digits = [0u8; 16];
        let mut start = digits.len();
        let mut remaining = error as u32;
        loop {
            start -= 1;
            digits[start] = HEX[(remaining & 0xf) as usize];
            remaining >>= 4;
            if remaining == 0 {
                break;
            }
        }
        write_all(errpipe_write, &digits[start..]);
        write_all(errpipe_write, b":");
    } else {
        // Only the preexec_fn path reaches here with errno == 0.
        write_all(errpipe_write, b"SubprocessError:0:");
    }
    write_all(errpipe_write, message);
    libc::_exit(255)
}

/// Writes the whole buffer, retrying `EINTR`, and ignoring all other errors
/// (there is no way to report them from the child).
#[cfg(unix)]
unsafe fn write_all(fd: libc::c_int, mut data: &[u8]) {
    while !data.is_empty() {
        let written = libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
        if written < 0 {
            if child_errno() == libc::EINTR {
                continue;
            }
            return;
        }
        if written == 0 {
            return;
        }
        data = &data[written as usize..];
    }
}

/// Clears `FD_CLOEXEC` on `fd`, like `_Py_set_inheritable_async_safe(fd, 1)`.
#[cfg(unix)]
unsafe fn make_inheritable(fd: libc::c_int) -> libc::c_int {
    let flags = libc::fcntl(fd, libc::F_GETFD);
    if flags < 0 {
        return -1;
    }
    libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC)
}

/// Sets `FD_CLOEXEC` on `fd`.
#[cfg(unix)]
unsafe fn set_cloexec(fd: libc::c_int) -> libc::c_int {
    let flags = libc::fcntl(fd, libc::F_GETFD);
    if flags < 0 {
        return -1;
    }
    libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC)
}

/// Whether `fd` is in the sorted keep array (binary search, no allocation).
#[cfg(unix)]
fn fd_is_kept(fd: libc::c_int, kept: &[libc::c_int]) -> bool {
    kept.binary_search(&fd).is_ok()
}

/// Closes every descriptor >= 3 except `fds_to_keep`; async-signal-safe.
#[cfg(unix)]
unsafe fn close_open_fds(kept: &[libc::c_int]) {
    let maximum = maximum_fd();
    let mut fd: libc::c_int = 3;
    while fd < maximum {
        if !fd_is_kept(fd, kept) {
            libc::close(fd);
        }
        fd += 1;
    }
}

/// The child half of `fork_exec`: async-signal-safe descriptor setup, then
/// `execve`. Never returns.
#[cfg(unix)]
unsafe fn child_exec(spec: &ChildSpec) -> ! {
    let mut error: libc::c_int = 0;
    let mut message: &'static [u8] = b"noexec";

    for &fd in &spec.fds_to_keep {
        // errpipe_write is part of fds_to_keep but must stay CLOEXEC so the
        // parent observes exec() as a close.
        if fd == spec.errpipe_write {
            continue;
        }
        if make_inheritable(fd) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }

    if spec.p2cwrite != -1 && libc::close(spec.p2cwrite) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }
    if spec.c2pread != -1 && libc::close(spec.c2pread) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }
    if spec.errread != -1 && libc::close(spec.errread) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }
    if libc::close(spec.errpipe_read) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    // A descriptor that lands on 0/1 must be moved out of the way first so a
    // later dup2 cannot overwrite it (#12607).
    let mut c2pwrite = spec.c2pwrite;
    if c2pwrite == 0 {
        c2pwrite = libc::dup(c2pwrite);
        if c2pwrite < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
        if set_cloexec(c2pwrite) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }
    let mut errwrite = spec.errwrite;
    while errwrite == 0 || errwrite == 1 {
        errwrite = libc::dup(errwrite);
        if errwrite < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
        if set_cloexec(errwrite) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }

    // dup2() clears CLOEXEC, but doing it ourselves also covers the no-op
    // case where the descriptor already is the target (#10806).
    if spec.p2cread == 0 {
        if make_inheritable(spec.p2cread) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    } else if spec.p2cread != -1 && libc::dup2(spec.p2cread, 0) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    if c2pwrite == 1 {
        if make_inheritable(c2pwrite) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    } else if c2pwrite != -1 && libc::dup2(c2pwrite, 1) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    if errwrite == 2 {
        if make_inheritable(errwrite) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    } else if errwrite != -1 && libc::dup2(errwrite, 2) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    if let Some(cwd) = spec.cwd.as_ref() {
        if libc::chdir(cwd.as_ptr()) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, b"noexec:chdir");
        }
    }

    if spec.child_umask >= 0 {
        // `umask` always succeeds.
        libc::umask(spec.child_umask as libc::mode_t);
    }

    if spec.restore_signals {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::signal(libc::SIGXFSZ, libc::SIG_DFL);
    }

    if spec.call_setsid && libc::setsid() < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    if spec.pgid_to_set >= 0 && libc::setpgid(0, spec.pgid_to_set) < 0 {
        error = child_errno();
        child_failure(spec.errpipe_write, error, message);
    }

    if let Some(groups) = spec.extra_groups.as_ref() {
        let pointer = if groups.is_empty() {
            std::ptr::null()
        } else {
            groups.as_ptr()
        };
        if libc::setgroups(groups.len(), pointer) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }

    if let Some(gid) = spec.gid {
        if libc::setregid(gid, gid) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }

    if let Some(uid) = spec.uid {
        if libc::setreuid(uid, uid) < 0 {
            error = child_errno();
            child_failure(spec.errpipe_write, error, message);
        }
    }

    // From here on an exec failure is reported with an empty message;
    // `subprocess.py` infers the failing executable from that.
    message = b"";

    if spec.preexec_fn != NONE {
        // The single documented exception between fork and exec: rebuild the
        // runtime's fork bookkeeping before calling back into Python. Nothing
        // above this point allocated.
        crate::process::child_after_fork();
        let _ = crate::heap::root_values(std::slice::from_ref(&spec.preexec_fn));
        let _ = crate::builtins::call(spec.preexec_fn, 0, std::ptr::null());
        if exc::pending() {
            child_failure(spec.errpipe_write, 0, b"Exception occurred in preexec_fn.");
        }
    }

    if spec.close_fds {
        close_open_fds(&spec.fds_to_keep);
    }

    let argv = match spec.argv.as_ref() {
        Some(array) => array.pointer(),
        None => std::ptr::null(),
    };
    let envp = match spec.envp.as_ref() {
        Some(array) => array.pointer(),
        None => std::ptr::null(),
    };

    let mut saved_error: libc::c_int = 0;
    let mut last_error: libc::c_int = 0;
    for executable in &spec.exec {
        if envp.is_null() {
            libc::execv(executable.as_ptr(), argv);
        } else {
            libc::execve(executable.as_ptr(), argv, envp);
        }
        last_error = child_errno();
        if last_error != libc::ENOENT && last_error != libc::ENOTDIR && saved_error == 0 {
            saved_error = last_error;
        }
    }
    // CPython reports the first non-ENOENT/ENOTDIR failure; when every
    // attempt was a missing path, errno still holds that last missing-path
    // error, which is what the parent turns into FileNotFoundError.
    if saved_error != 0 {
        error = saved_error;
    } else if last_error != 0 {
        error = last_error;
    }
    child_failure(spec.errpipe_write, error, message)
}

/// Dispatches the module's single function.
#[cfg(unix)]
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "fork_exec" => fork_exec(args),
        _ => exc::raise_with_message(
            crate::exc::ATTRIBUTE_ERROR,
            &format!("module '_posixsubprocess' has no attribute '{function}'"),
        ),
    }
}

/// On non-Unix platforms the accelerator has nothing to offer.
#[cfg(not(unix))]
pub(crate) fn call(_function: &str, _args: &[i64]) -> i64 {
    crate::exc::raise_with_message(
        crate::exc::RUNTIME_ERROR,
        "_posixsubprocess is only implemented on POSIX",
    )
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

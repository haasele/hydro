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
//! `chdir`, `umask`, `sigaction`, `setsid`, `setpgid`, `setgroups`,
//! `setregid`/`setreuid`, `execve`/`execv` and `write`, plus `close_range`
//! (falling back to a `/proc/self/fd` scan, then to a plain `close` loop) when
//! `close_fds` is set. The child therefore never takes a Rust allocator or
//! runtime lock, never formats, and never touches the tracing collector.
//!
//! Like CPython 3.14, [`fork_exec`] uses `vfork` when the child needs no
//! `preexec_fn`, uid, gid or extra groups: every signal is blocked in the
//! calling thread around the call, caught dispositions are reset in the child
//! before it unblocks (no handler may run while the child shares the parent's
//! memory), and the parent restores its mask afterwards. Requests that need
//! Python or libc's thread-list-aware credential wrappers take the plain
//! `fork` path.
//!
//! The child sequence follows `child_exec` in `Modules/_posixsubprocess.c`
//! exactly: make `fds_to_keep` inheritable, close the parent's pipe ends,
//! move descriptors that would be clobbered by the 0/1/2 `dup2` dance, `chdir`,
//! `umask`, restore `SIGPIPE`/`SIGXFSZ`, `setsid`, `setpgid`, `setgroups`,
//! `setregid`, `setreuid`, run `preexec_fn`, close the remaining descriptors,
//! then `exec`. Running `preexec_fn` before the final close is what lets it
//! redirect descriptors, and it runs after `chdir`/`umask` so it observes the
//! child's working directory and file mode mask.
//!
//! `preexec_fn` is the one documented CPython-compatible exception: user code
//! cannot run before the runtime's fork bookkeeping is rebuilt. The child
//! calls [`crate::process::child_after_fork`] (which resets the collector and
//! thread registries) *before* invoking the callable. Nothing before that
//! point allocates; the reset is followed by publishing the callable as a
//! collector root (the one GC interaction in the child), and after that only
//! the callback itself can allocate. The final descriptor sweep and `execve`
//! are raw libc calls again. A raised exception is reported as
//! `SubprocessError` exactly like CPython, without stringifying it in the
//! child.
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
use std::os::unix::ffi::OsStrExt;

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
        None => Err(type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(argument)
        ))),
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
    // `PyUnicode_FSConverter` words the embedded-NUL error per input shape:
    // "character" for `str` and "byte" for `bytes`.
    let (data, null_message) = if let Some(bytes) = value::as_bytes(path) {
        (bytes.to_vec(), "embedded null byte")
    } else if let Some(text) = value::as_str(path) {
        (crate::modules::codecs::fsencode(text), "embedded null character")
    } else {
        return Err(type_error("expected str, bytes or os.PathLike object"));
    };
    cstring_from_bytes(data, null_message)
}

/// Builds a NUL-terminated C string, rejecting an embedded NUL with the
/// message CPython's converter for that argument shape raises.
#[cfg(unix)]
fn cstring_from_bytes(data: Vec<u8>, null_message: &str) -> Result<CString, i64> {
    if data.contains(&0) {
        return Err(value_error(null_message));
    }
    CString::new(data).map_err(|_| value_error(null_message))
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

/// Rebuilds a CPython-style interpreter invocation of the running Hydro CLI
/// in the CLI's native form.
///
/// `sys.executable` is the `tea` launcher, whose own syntax is
/// `tea infuse <file>` / `tea -c <code>`. Code that re-executes
/// `sys.executable` the way CPython's own tests do (`[exe, "-E", script]`,
/// `[exe, "-W", "ignore", "-c", code]`, `[exe, script]`) must still run the
/// requested program. Only a re-execution of the running Tea launcher (a JIT
/// `run`/`infuse` invocation or a `tea -c` process) is translated, only
/// CPython interpreter options are consumed, and only an existing script file
/// turns a bare argument into `infuse`; native `tea` subcommands and every
/// other executable keep their exact argv.
#[cfg(unix)]
pub(crate) fn hydro_launcher_argv(exec: &[CString], argv: &[CString]) -> Option<Vec<CString>> {
    if exec.len() != 1 || argv.is_empty() {
        return None;
    }
    // An AOT binary has no JIT source and no compiler to re-enter; a
    // `tea -c` process has no JIT source but is still recognisably Tea.
    if !is_jit_launcher_process(
        crate::concurrency::process::jit_source().is_some(),
        crate::argv().first().map(String::as_str),
    ) {
        return None;
    }
    let current = std::env::current_exe().ok()?;
    if exec[0].as_bytes() != current.as_os_str().as_bytes() {
        return None;
    }
    translate_python_launcher_argv(argv)
}

/// Whether this process is a Tea launcher that can be re-entered through its
/// own CLI syntax (`infuse <script>` / `-c <code>`).
///
/// A `run`/`infuse` invocation registers its JIT source, but Tea's `-c` path
/// never does; it is recognisable by its program name instead, which Tea sets
/// to `-c`. AOT binaries and unrelated executables have neither marker.
#[cfg(unix)]
fn is_jit_launcher_process(jit_source: bool, program: Option<&str>) -> bool {
    jit_source || program == Some("-c")
}

/// The argv half of [`hydro_launcher_argv`], independent of the running
/// executable so it can be unit-tested without touching process state.
#[cfg(unix)]
fn translate_python_launcher_argv(argv: &[CString]) -> Option<Vec<CString>> {
    if argv.is_empty() {
        return None;
    }
    let argument = |index: usize| argv.get(index).map(|argument| argument.as_bytes());
    let mut index = 1;
    loop {
        let option = argument(index)?;
        if option == b"--" {
            index += 1;
            break;
        }
        if option == b"-c" {
            let code = argv.get(index + 1)?.clone();
            let mut translated = Vec::with_capacity(argv.len());
            translated.push(argv[0].clone());
            translated.push(CString::new(b"-c".to_vec()).ok()?);
            translated.push(code);
            translated.extend(argv[index + 2..].iter().cloned());
            return Some(translated);
        }
        // `python -m module`: Tea has no module execution mode, but the
        // module protocol is exactly `runpy.run_module(..., alter_sys=True)`.
        // Rebuild the invocation as `tea -c` with that bootstrap and keep the
        // program arguments, so `sys.argv[1:]` matches the CPython form.
        if option == b"-m" {
            let module = argv.get(index + 1)?;
            let name = std::str::from_utf8(module.as_bytes()).ok()?;
            if name.is_empty()
                || !name.is_ascii()
                || name
                    .bytes()
                    .any(|byte| matches!(byte, b'\'' | b'"' | b'\\' | b'\n' | b'\r'))
            {
                return None;
            }
            let code = format!(
                "import runpy\nrunpy.run_module({name:?}, run_name='__main__', alter_sys=True)\n"
            );
            let mut translated = Vec::with_capacity(argv.len());
            translated.push(argv[0].clone());
            translated.push(CString::new(b"-c".to_vec()).ok()?);
            translated.push(CString::new(code.into_bytes()).ok()?);
            translated.extend(argv[index + 2..].iter().cloned());
            return Some(translated);
        }
        // Tea has no stdin execution mode; let it report the native usage
        // error rather than pretending to support it.
        if option == b"-" {
            return None;
        }
        if matches!(
            option,
            b"-E"
                | b"-I"
                | b"-s"
                | b"-S"
                | b"-B"
                | b"-u"
                | b"-O"
                | b"-OO"
                | b"-b"
                | b"-bb"
                | b"-q"
                | b"-R"
                | b"-d"
                | b"-v"
                | b"-x"
                | b"-P"
        ) {
            index += 1;
            continue;
        }
        if matches!(option, b"-W" | b"-X" | b"--check-hash-based-pycs") {
            index += 2;
            continue;
        }
        if option.starts_with(b"-W")
            || option.starts_with(b"-X")
            || option.starts_with(b"--check-hash-based-pycs=")
        {
            index += 1;
            continue;
        }
        if option.starts_with(b"-") {
            return None;
        }
        break;
    }
    let script = argv.get(index)?;
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(script.as_bytes()));
    if !path.is_file() {
        return None;
    }
    let mut translated = Vec::with_capacity(argv.len() + 2);
    translated.push(argv[0].clone());
    translated.push(CString::new(b"infuse".to_vec()).ok()?);
    translated.push(CString::new(b"--color=never".to_vec()).ok()?);
    translated.extend(argv[index..].iter().cloned());
    Some(translated)
}

/// Whether a bare PATH command has no executable candidate at all.
///
/// `subprocess.py` turns a command without a directory component into the
/// `os.get_exec_path()` candidate list and leaves the final `execve` failure
/// to the child. When every candidate is `ENOENT` and no per-child setup can
/// change that, the parent can report the same `FileNotFoundError` without a
/// fork; the official suite's fd-leak check performs 1024 such calls.
#[cfg(unix)]
fn missing_bare_command(command: &CString, candidates: &[CString]) -> bool {
    if command.as_bytes().contains(&b'/') || candidates.is_empty() {
        return false;
    }
    for candidate in candidates {
        // SAFETY: `candidate` is a NUL-terminated path.
        if unsafe { libc::access(candidate.as_ptr(), libc::X_OK) } == 0 {
            return false;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
            return false;
        }
    }
    true
}

/// Raises the `FileNotFoundError` the child would have reported for a bare
/// command that no `PATH` candidate provides.
#[cfg(unix)]
fn raise_missing_bare_command(command: &CString) -> i64 {
    let name = String::from_utf8_lossy(command.as_bytes()).into_owned();
    let errno = value::encode_int(i64::from(libc::ENOENT)).unwrap_or(NONE);
    let text = value::str_alloc("No such file or directory".to_string());
    let filename = value::str_alloc(name);
    // The original objects stay reachable through the payload; root them
    // across the construction and the publish.
    let roots = crate::heap::root_values(&[errno, text, filename]);
    let error = exc::exception_value_from_os_call(OS_ERROR, &[errno, text, filename], &[]);
    let result = exc::raise_value(error);
    crate::heap::release_roots(roots);
    result
}

/// Builds the parent-side `OSError` for a failed `fork()`.
///
/// CPython constructs `OSError(errno, strerror)`, so the errno selects the
/// built-in subclass (`EAGAIN` → `BlockingIOError`) through the base class's
/// constructor and `.errno` reports the failing code. Returning the value
/// lets the caller raise it with [`exc::raise_value`].
#[cfg(unix)]
fn fork_failure_value(code: libc::c_int, detail: &str) -> i64 {
    let errno = value::encode_int(i64::from(code)).unwrap_or(NONE);
    let text = value::str_alloc(detail.to_string());
    // The original objects stay reachable through the payload; root them
    // across the construction.
    let roots = crate::heap::root_values(&[errno, text]);
    let error = exc::exception_value_from_os_call(OS_ERROR, &[errno, text], &[]);
    crate::heap::release_roots(roots);
    error
}

/// Converts the `env` list (already `b"NAME=VALUE"` lines) into C strings.
#[cfg(unix)]
fn environment_cstrings(items: &[i64]) -> Result<Vec<CString>, i64> {
    let roots = crate::heap::root_values(items);
    let mut converted = Vec::with_capacity(items.len());
    let mut failure = None;
    for &item in items {
        let Some(bytes) = value::as_bytes(item) else {
            failure = Some(type_error(&format!(
                "expected bytes, {} found",
                value::type_name(item)
            )));
            break;
        };
        match cstring_from_bytes(bytes.to_vec(), "embedded null byte") {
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

/// Failure modes of CPython's `_Py_Uid_Converter` / `_Py_Gid_Converter`.
#[cfg(unix)]
enum IdError {
    NotInteger,
    Underflow,
    Overflow,
}

/// CPython's `_Py_Uid_Converter` / `_Py_Gid_Converter`, including their
/// slightly surprising wording split: a positive value that truncates when
/// cast to the id type is an *underflow* because the converter's
/// `(long)value != result` check fails. `-1` is a valid id meaning "unset"
/// (the caller turns it into `(uid_t)-1` / `(gid_t)-1`).
#[cfg(unix)]
fn convert_id(argument: i64, maximum: u64) -> Result<Option<u64>, IdError> {
    let Some(number) = value::to_bigint(argument) else {
        return Err(IdError::NotInteger);
    };
    let id_bits = (u64::BITS - maximum.leading_zeros()) as usize;
    let id_mask = (1u128 << id_bits) - 1;
    let long_bits = std::mem::size_of::<libc::c_long>() * 8;
    let long_min = libc::c_long::MIN as i128;
    let long_max = libc::c_long::MAX as i128;

    if let Some(result) = number.to_i128() {
        if result >= long_min && result <= long_max {
            let value = (result as u128 & id_mask) as u64;
            if result == -1 {
                // The converter succeeds with `(id_t)-1`; `child_exec` then
                // skips the set*id call, so represent it as "unset".
                return Ok(None);
            }
            if result < 0 {
                return Err(IdError::Underflow);
            }
            // `sizeof(id_t) < sizeof(long) && (long)value != result`.
            if id_bits < long_bits && value as i128 != result {
                return Err(IdError::Underflow);
            }
            return Ok(Some(value));
        }
    }
    if number < BigInt::from(long_min) {
        return Err(IdError::Underflow);
    }
    // `PyLong_AsUnsignedLong` rejects anything above `ULONG_MAX`.
    let Some(unsigned) = number.to_u128() else {
        return Err(IdError::Overflow);
    };
    if unsigned > libc::c_ulong::MAX as u128 {
        return Err(IdError::Overflow);
    }
    let value = (unsigned & id_mask) as u64;
    if value == maximum {
        return Err(IdError::Overflow);
    }
    // `sizeof(id_t) < sizeof(long) && (unsigned long)value != uresult`.
    if id_bits < long_bits && value as u128 != unsigned {
        return Err(IdError::Overflow);
    }
    Ok(Some(value))
}

/// CPython's `_Py_Uid_Converter` / `_Py_Gid_Converter` result for `gid`/`uid`.
#[cfg(unix)]
fn id_argument(argument: i64, what: &str, maximum: u64) -> Result<Option<u64>, i64> {
    match convert_id(argument, maximum) {
        Ok(value) => Ok(value),
        Err(IdError::NotInteger) => Err(type_error(&format!(
            "{what} should be integer, not {}",
            value::type_name(argument)
        ))),
        Err(IdError::Underflow) => Err(overflow_error(&format!("{what} is less than minimum"))),
        Err(IdError::Overflow) => Err(overflow_error(&format!("{what} is greater than maximum"))),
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
        match convert_id(item, maximum) {
            Ok(value) => groups.push(value.unwrap_or(maximum) as libc::gid_t),
            // CPython checks `PyLong_Check` before the converter and reports
            // anything else (including index-like instances) as a TypeError.
            Err(IdError::NotInteger) => {
                return Err(type_error("extra_groups must be integers"))
            }
            Err(_) => return Err(value_error("invalid group id")),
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
///
/// CPython's `safe_get_max_fd` falls back to 256 when the query fails and
/// clamps the success path to `INT_MAX` (`Py_MIN(..., INT_MAX)`).
#[cfg(unix)]
unsafe fn maximum_fd() -> libc::c_int {
    // SAFETY: `sysconf` with a valid name is a pure query and is
    // async-signal-safe; the caller is the post-fork child.
    let value = libc::sysconf(SC_OPEN_MAX);
    if value > 0 {
        value.min(i64::from(libc::c_int::MAX)) as libc::c_int
    } else {
        256
    }
}

/// `fork_exec` with CPython's argument list and parent-side semantics.
#[cfg(unix)]
fn fork_exec(args: &[i64]) -> i64 {
    if args.len() != 22 {
        // `_PyArg_CheckPositional` wording; also keeps "takes exactly" out of
        // the message the way `test_subprocess.test_fork_exec` expects.
        return type_error(&format!(
            "fork_exec expected 22 arguments, got {}",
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

    // CPython builds the executable array before the argv array, so a bad
    // `executable_list` is reported even when `args` is also invalid.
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
    let process_args = if args[0] == NONE {
        None
    } else {
        let items = match sequence_items(args[0], "argv") {
            Ok(items) => items,
            Err(error) => return error,
        };
        match filesystem_cstrings(&items) {
            Ok(mut strings) => {
                if let Some(translated) = hydro_launcher_argv(&executable, &strings) {
                    strings = translated;
                }
                Some(CharpArray::new(strings))
            }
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
            // `child_exec` skips `setregid` when the converted value has the
            // bit pattern of `(gid_t)-1`. On 64-bit targets the converter
            // accepts the distinct integer spelling `gid_t::MAX` too; both
            // mean "leave the gid alone", so normalize it to `None` here.
            Ok(value) => value
                .map(|gid| gid as libc::gid_t)
                .filter(|&gid| gid != libc::gid_t::MAX),
            Err(error) => return error,
        }
    };
    let uid = if args[19] == NONE {
        None
    } else {
        match id_argument(args[19], "uid", libc::uid_t::MAX as u64) {
            // Same `(uid_t)-1` sentinel as `setregid` above.
            Ok(value) => value
                .map(|uid| uid as libc::uid_t)
                .filter(|&uid| uid != libc::uid_t::MAX),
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

    // SAFETY: `do_fork_exec` only runs libc calls in the child until `execve`
    // (or the documented `preexec_fn` reset). It saves the failure errno
    // before restoring the parent's signal mask.
    let pid = unsafe { do_fork_exec(&spec) };
    if pid < 0 {
        let error = std::io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or(0);
        let detail = error
            .to_string()
            .split(" (os error")
            .next()
            .unwrap_or("")
            .to_string();
        return exc::raise_value(fork_failure_value(code, &detail));
    }
    if pid > 0 {
        return value::encode_int(i64::from(pid)).unwrap_or(NONE);
    }

    // `do_fork_exec` only returns 0 after `child_exec`, which never returns.
    unreachable!("child_exec returned to the parent")
}

/// Largest signal number examined while resetting dispositions in a `vfork`
/// child. Linux's `_NSIG` is 65 and `libc` does not export it; 64 is its
/// `SIGRTMAX`. Other Unix targets never take the `vfork` path, so the value
/// only has to compile there.
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
const HIGHEST_SIGNAL: libc::c_int = 64;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const HIGHEST_SIGNAL: libc::c_int = 31;

/// Overwrites this thread's `errno`, publishing a `(v)fork` failure after the
/// parent's signal mask was restored. Linux exposes the thread-local slot
/// directly; only the `vfork` path needs this, and it is Linux-only.
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn set_thread_errno(code: libc::c_int) {
    // SAFETY: `__errno_location` returns this thread's errno slot.
    unsafe { *libc::__errno_location() = code };
}

/// Runs the `(v)fork` and, in the child, [`child_exec`] until `execve`.
///
/// This wrapper isolates the `vfork` call from both [`fork_exec`] and
/// [`child_exec`]: a `vfork` child runs on the parent's stack, so this frame
/// and the child's must not be folded into the caller's. Neither function is
/// inlined, matching CPython's `Py_NO_INLINE` on `do_fork_exec`.
///
/// `vfork` is only safe when the child does nothing but raw descriptor and
/// signal setup before `execve`: no `preexec_fn` (Python runs in the child)
/// and no uid/gid/groups changes (their libc wrappers signal other threads
/// and touch shared thread state, which a `vfork` child must not do). When
/// any of those is requested a plain `fork` is used.
#[cfg(unix)]
#[inline(never)]
unsafe fn do_fork_exec(spec: &ChildSpec) -> libc::pid_t {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let vfork_safe = spec.preexec_fn == NONE
            && spec.gid.is_none()
            && spec.uid.is_none()
            && spec.extra_groups.is_none();
        if vfork_safe {
            // CPython blocks every signal in the calling thread so no
            // handler can run in the child while it shares our address
            // space. `sigfillset` also names SIGKILL/SIGSTOP, which the
            // kernel silently ignores.
            let mut all_signals: libc::sigset_t = std::mem::zeroed();
            let mut old_mask: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all_signals);
            let blocked =
                libc::pthread_sigmask(libc::SIG_BLOCK, &all_signals, &mut old_mask) == 0;
            let mut pid;
            if blocked {
                // The calling thread stays blocked inside `vfork` until the
                // child execs or exits; mark it parked so a collection never
                // waits for it.
                crate::heap::blocking_enter();
                // `vfork` is deprecated in `libc` because it corrupts memory
                // when the child touches the shared address space. This child
                // only uses async-signal-safe libc calls and never returns
                // (it execs or `_exit`s), which is exactly the contract
                // CPython's `_posixsubprocess` relies on.
                #[allow(deprecated)]
                {
                    pid = libc::vfork();
                }
                if pid < 0 {
                    // `vfork` can be refused (seccomp, EINVAL, ...); fall
                    // back and keep the errno of the failed fork.
                    pid = libc::fork();
                }
            } else {
                // `pthread_sigmask` left the mask unchanged, so a plain
                // fork is still safe here.
                pid = libc::fork();
            }
            if pid != 0 {
                let saved_errno = if pid < 0 { child_errno() } else { 0 };
                if blocked {
                    // `vfork` guarantees the child has already exec'd or
                    // exited, so the stack is ours again. Reacquire the
                    // runtime (leave the parked state) while signals are
                    // still blocked, like CPython's `PyEval_RestoreThread`,
                    // and only then restore the mask `vfork` blocked.
                    crate::heap::blocking_leave();
                    // A failure to restore the mask has no good remedy and
                    // cannot happen with valid arguments (CPython ignores it
                    // too).
                    libc::pthread_sigmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut());
                }
                if pid < 0 {
                    set_thread_errno(saved_errno);
                }
                return pid;
            }
            // Child: reset caught dispositions while still sharing memory,
            // then restore the mask the parent blocked.
            child_exec(spec, if blocked { Some(&old_mask) } else { None })
        }
    }
    let pid = libc::fork();
    if pid == 0 {
        child_exec(spec, None)
    } else {
        pid
    }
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

/// Closes every descriptor >= 3 except `fds_to_keep` with `close_range`.
///
/// This mirrors CPython's `_close_range_except`: the keep list is sorted, so
/// one call closes each gap between kept descriptors and a final call closes
/// everything above the last one. `close_range` reaches descriptors past the
/// soft `RLIMIT_NOFILE` (issue21618), which a `sysconf` bounded loop cannot.
/// Returns `false` when the syscall is unavailable so the caller can fall
/// back to the `/proc/self/fd` enumeration.
#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn close_range_except(kept: &[libc::c_int]) -> bool {
    // `close_range(2)` flags: close the descriptors (not just set CLOEXEC).
    let flags: libc::c_uint = 0;
    let end = libc::c_int::MAX as libc::c_uint;
    let mut start: libc::c_uint = 3;
    for &fd in kept {
        if fd < 3 {
            continue;
        }
        let fd = fd as libc::c_uint;
        if fd < start {
            continue;
        }
        if fd > start && libc::syscall(libc::SYS_close_range, start, fd - 1, flags) != 0 {
            return false;
        }
        start = fd + 1;
    }
    start > end || libc::syscall(libc::SYS_close_range, start, end, flags) == 0
}

/// Byte offsets in a `linux_dirent64` record used by [`close_open_fds_via_proc`].
#[cfg(any(target_os = "linux", target_os = "android"))]
const DIRENT_RECLEN_OFFSET: usize = 16;
#[cfg(any(target_os = "linux", target_os = "android"))]
const DIRENT_NAME_OFFSET: usize = 19;

/// Parses the decimal descriptor number from a `d_name` field of at most
/// `length` bytes; `.` and `..` yield `None`.
#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn dirent_fd(name: *const u8, length: usize) -> Option<libc::c_int> {
    let mut fd: libc::c_int = 0;
    let mut digits = 0usize;
    while digits < length {
        let byte = *name.add(digits);
        if byte == 0 {
            break;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        fd = fd.checked_mul(10)?.checked_add(libc::c_int::from(byte - b'0'))?;
        digits += 1;
    }
    if digits == 0 {
        None
    } else {
        Some(fd)
    }
}

/// Fallback for kernels without `close_range`: enumerates `/proc/self/fd`
/// with `getdents64` and closes every listed descriptor that is not kept.
///
/// This is CPython's `_close_open_fds_safe` (Linux only); unlike a loop
/// bounded by `sysconf(_SC_OPEN_MAX)`, it also reaches descriptors opened
/// above a since-lowered `RLIMIT_NOFILE` (issue21618). Returns `false` when
/// `/proc/self/fd` cannot be opened, leaving the caller to brute-force the
/// `sysconf` range.
#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn close_open_fds_via_proc(kept: &[libc::c_int]) -> bool {
    let dir_fd = libc::open(
        c"/proc/self/fd".as_ptr(),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
    );
    if dir_fd < 0 {
        return false;
    }
    let mut buffer = [0u8; 1024];
    loop {
        let bytes = libc::syscall(
            libc::SYS_getdents64,
            dir_fd,
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len(),
        );
        if bytes < 0 {
            if child_errno() == libc::EINTR {
                continue;
            }
            libc::close(dir_fd);
            return false;
        }
        if bytes == 0 {
            break;
        }
        let length = bytes as usize;
        let mut offset = 0usize;
        while offset < length {
            let entry = buffer.as_ptr().add(offset);
            // SAFETY: `getdents64` only returns whole records within `length`,
            // and every record is at least 24 bytes, so the header's u16 at
            // offset 16 is readable. The buffer is byte-aligned, hence the
            // unaligned read.
            let record_header = entry.add(DIRENT_RECLEN_OFFSET).cast::<u16>();
            let record = std::ptr::read_unaligned(record_header) as usize;
            if record <= DIRENT_NAME_OFFSET || offset + record > length {
                break;
            }
            // SAFETY: the name field starts within the record, which ends
            // within `buffer`.
            let name = entry.add(DIRENT_NAME_OFFSET);
            if let Some(fd) = dirent_fd(name, record - DIRENT_NAME_OFFSET) {
                if fd != dir_fd && fd >= 3 && !fd_is_kept(fd, kept) {
                    libc::close(fd);
                }
            }
            offset += record;
        }
    }
    libc::close(dir_fd);
    true
}

/// Closes every descriptor >= 3 except `fds_to_keep`; async-signal-safe.
#[cfg(unix)]
unsafe fn close_open_fds(kept: &[libc::c_int]) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if close_range_except(kept) {
            return;
        }
        if close_open_fds_via_proc(kept) {
            return;
        }
    }
    // `_close_range_except` passes the last fd to `_brute_force_closer`
    // inclusively, so a descriptor opened above a since-lowered
    // `RLIMIT_NOFILE` at exactly `sysconf(_SC_OPEN_MAX)` is closed too.
    let maximum = maximum_fd();
    let mut fd: libc::c_int = 3;
    while fd <= maximum {
        if !fd_is_kept(fd, kept) {
            libc::close(fd);
        }
        if fd == maximum {
            break;
        }
        fd += 1;
    }
}

/// Restores one signal to its default disposition with `sigaction`.
///
/// `_Py_RestoreSignals` uses `PyOS_setsig`, which is `sigaction`; `signal()`
/// is not on the async-signal-safe list, so it must not run between `fork`
/// and `exec`.
#[cfg(unix)]
unsafe fn restore_default_signal(signal: libc::c_int) {
    let mut action: libc::sigaction = std::mem::zeroed();
    libc::sigemptyset(&mut action.sa_mask);
    action.sa_flags = 0;
    action.sa_sigaction = libc::SIG_DFL;
    libc::sigaction(signal, &action, std::ptr::null_mut());
}

/// CPython's `reset_signal_handlers`: reset every caught disposition to
/// `SIG_DFL` in a `vfork` child, before it unblocks signals.
///
/// Skips SIGKILL/SIGSTOP (unchangeable), signals that are ignored (the shell
/// convention, preserved across `execve`) and signals still blocked in the
/// parent's saved mask (the kernel resets dispositions at `execve` anyway).
/// Only async-signal-safe calls (`sigaction`, `sigismember`) are used.
#[cfg(unix)]
unsafe fn reset_signal_handlers(child_sigmask: &libc::sigset_t) {
    let mut default_action: libc::sigaction = std::mem::zeroed();
    default_action.sa_sigaction = libc::SIG_DFL;
    for signal in 1..=HIGHEST_SIGNAL {
        if signal == libc::SIGKILL || signal == libc::SIGSTOP {
            continue;
        }
        if libc::sigismember(child_sigmask, signal) == 1 {
            continue;
        }
        let mut current: libc::sigaction = std::mem::zeroed();
        // C libraries return EINVAL for signals they use internally, so a
        // failed query just skips the signal.
        if libc::sigaction(signal, std::ptr::null(), &mut current) == -1 {
            continue;
        }
        // `libc` models the `sa_handler`/`sa_sigaction` union as one
        // pointer-sized field on every Unix target, so comparing that field
        // covers both cases.
        if current.sa_sigaction == libc::SIG_IGN || current.sa_sigaction == libc::SIG_DFL {
            continue;
        }
        libc::sigaction(signal, &default_action, std::ptr::null_mut());
    }
}

/// The child half of `fork_exec`: async-signal-safe descriptor setup, then
/// `execve`. Never returns.
///
/// `vfork_child_sigmask` is `Some` only when the parent created this process
/// with `vfork` and blocked every signal around the call; it is the parent's
/// original mask, which the child restores after resetting dispositions. The
/// function must never be inlined: the child shares the parent's stack.
#[cfg(unix)]
#[inline(never)]
unsafe fn child_exec(spec: &ChildSpec, vfork_child_sigmask: Option<&libc::sigset_t>) -> ! {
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
        restore_default_signal(libc::SIGPIPE);
        restore_default_signal(libc::SIGXFSZ);
    }

    if let Some(child_sigmask) = vfork_child_sigmask {
        // A vfork child shares the parent's memory, so no Python-level (or
        // C-level) handler may run in it: reset caught dispositions, then
        // unblock the mask the parent set. This is CPython's order, between
        // `_Py_RestoreSignals` and `setsid`.
        reset_signal_handlers(child_sigmask);
        libc::pthread_sigmask(libc::SIG_SETMASK, child_sigmask, std::ptr::null_mut());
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

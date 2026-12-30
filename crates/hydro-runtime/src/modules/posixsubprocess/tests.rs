#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use super::*;
use crate::value::{bytes_new, encode_int, list_new, str_alloc, tuple_new, NONE};

fn int(number: i64) -> i64 {
    encode_int(number).expect("small integer")
}

fn text(item: &str) -> i64 {
    str_alloc(item.to_string())
}

fn text_list(items: &[&str]) -> i64 {
    list_new(items.iter().map(|item| text(item)).collect())
}

fn bytes_list(items: &[&[u8]]) -> i64 {
    list_new(items.iter().map(|item| bytes_new(item.to_vec())).collect())
}

fn int_tuple(items: &[libc::c_int]) -> i64 {
    tuple_new(items.iter().map(|&fd| int(fd as i64)).collect())
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

fn close_on_exec(fd: libc::c_int) {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    assert!(flags >= 0);
    assert!(unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } >= 0);
}

fn clear_close_on_exec(fd: libc::c_int) {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    assert!(flags >= 0);
    assert!(unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } >= 0);
}

/// A pipe whose descriptors are close-on-exec, like Python's `os.pipe()`.
struct Pipe {
    read: libc::c_int,
    write: libc::c_int,
}

impl Pipe {
    fn new() -> Self {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        close_on_exec(fds[0]);
        close_on_exec(fds[1]);
        Self {
            read: fds[0],
            write: fds[1],
        }
    }

    fn close_read(&self) {
        unsafe { libc::close(self.read) };
    }

    fn close_write(&self) {
        unsafe { libc::close(self.write) };
    }
}

fn write_bytes(fd: libc::c_int, mut data: &[u8]) {
    while !data.is_empty() {
        let written = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if written < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            panic!("write failed: {error}");
        }
        if written == 0 {
            break;
        }
        data = &data[written as usize..];
    }
}

/// A unique scratch path for tests that need a temporary file or directory.
fn scratch_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "hydro-posixsubprocess-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ))
}

fn read_all(fd: libc::c_int) -> Vec<u8> {
    let mut result = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            panic!("read failed: {error}");
        }
        if count == 0 {
            break;
        }
        result.extend_from_slice(&buffer[..count as usize]);
    }
    result
}

fn wait_child_status(pid: libc::pid_t) -> libc::c_int {
    let mut status = 0;
    loop {
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == pid {
            return status;
        }
        if reaped < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        panic!("waitpid({pid}) failed");
    }
}

fn wait_child(pid: libc::pid_t) -> libc::c_int {
    let status = wait_child_status(pid);
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        -1
    }
}

/// Ignores `signal` in the test process for its lifetime and restores the
/// previous disposition on drop; the child inherits the ignored state at
/// `fork`.
struct IgnoredSignal {
    signal: libc::c_int,
    previous: libc::sigaction,
}

impl IgnoredSignal {
    fn ignore(signal: libc::c_int) -> Self {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `action`/`previous` are owned, initialised `sigaction`
        // frames; `sa_mask` is filled by `sigemptyset`.
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_sigaction = libc::SIG_IGN;
            assert_eq!(
                libc::sigaction(signal, &action, &mut previous),
                0,
                "sigaction({signal}) failed"
            );
        }
        Self { signal, previous }
    }
}

impl Drop for IgnoredSignal {
    fn drop(&mut self) {
        // SAFETY: `previous` was filled by the successful `sigaction` call in
        // `ignore`.
        unsafe {
            libc::sigaction(self.signal, &self.previous, std::ptr::null_mut());
        }
    }
}

/// Builds CPython's 22-argument `fork_exec` call. `pass_fds` is merged with
/// `errpipe_write` and sorted, exactly as `subprocess.py` does.
fn spawn_args(
    argv: &[&str],
    executable: &[&str],
    cwd: i64,
    env: i64,
    c2pwrite: libc::c_int,
    errpipe: (libc::c_int, libc::c_int),
    pass_fds: &[libc::c_int],
) -> Vec<i64> {
    let mut keep = pass_fds.to_vec();
    keep.push(errpipe.1);
    keep.sort_unstable();
    keep.dedup();
    vec![
        text_list(argv),
        text_list(executable),
        value::TRUE,
        int_tuple(&keep),
        cwd,
        env,
        int(-1),
        int(-1),
        int(-1),
        int(c2pwrite as i64),
        int(-1),
        int(-1),
        int(errpipe.0 as i64),
        int(errpipe.1 as i64),
        value::TRUE,
        value::FALSE,
        int(-1),
        NONE,
        NONE,
        NONE,
        int(-1),
        NONE,
    ]
}

fn launch(args: &[i64]) -> libc::pid_t {
    exc::init();
    let pid = call("fork_exec", args);
    assert!(!exc::pending(), "fork_exec failed: {}", message());
    let pid = value::as_integer(pid).expect("pid");
    assert!(pid > 0);
    pid as libc::pid_t
}

/// Reads the calling thread's signal mask.
fn current_sigmask() -> libc::sigset_t {
    let mut mask: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: a null `set` only queries the mask into `mask`.
    let error = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) };
    assert_eq!(error, 0, "pthread_sigmask query failed");
    mask
}

/// Whether two signal masks block exactly the same signals.
fn same_sigmask(left: &libc::sigset_t, right: &libc::sigset_t) -> bool {
    (1..=HIGHEST_SIGNAL).all(|signal| {
        // SAFETY: `sigismember` only reads the set.
        unsafe { libc::sigismember(left, signal) == libc::sigismember(right, signal) }
    })
}

#[test]
fn captures_stdout_through_c2pwrite_and_reaps_the_child() {
    let output = Pipe::new();
    let errpipe = Pipe::new();
    let args = spawn_args(
        &["/bin/echo", "hello"],
        &["/bin/echo"],
        NONE,
        NONE,
        output.write,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    output.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();

    assert_eq!(wait_child(pid), 0);
    assert_eq!(captured, b"hello\n");
    assert!(child_error.is_empty(), "{child_error:?}");
}

#[test]
fn cwd_changes_the_child_directory() {
    let directory = std::env::temp_dir().join(format!(
        "hydro-posixsubprocess-cwd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("scratch directory");
    let canonical = std::fs::canonicalize(&directory).expect("canonical path");

    let output = Pipe::new();
    let errpipe = Pipe::new();
    let args = spawn_args(
        &["/bin/pwd"],
        &["/bin/pwd"],
        text(canonical.to_str().expect("utf-8 temp path")),
        NONE,
        output.write,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    output.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);
    let _ = std::fs::remove_dir_all(&directory);

    assert_eq!(status, 0);
    assert!(child_error.is_empty(), "{child_error:?}");
    assert_eq!(
        String::from_utf8_lossy(&captured).trim_end(),
        canonical.to_str().expect("utf-8 temp path")
    );
}

#[test]
fn env_replaces_the_child_environment() {
    let output = Pipe::new();
    let errpipe = Pipe::new();
    let environment = bytes_list(&[&b"FOO=bar"[..]]);
    let args = spawn_args(
        &["/bin/sh", "-c", "printf %s \"$FOO\""],
        &["/bin/sh"],
        NONE,
        environment,
        output.write,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    output.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();

    assert_eq!(wait_child(pid), 0);
    assert_eq!(captured, b"bar");
    assert!(child_error.is_empty(), "{child_error:?}");
}

#[test]
fn exec_failure_is_reported_through_the_error_pipe() {
    let errpipe = Pipe::new();
    let missing = "/nonexistent/hydro-posixsubprocess-missing";
    let args = spawn_args(
        &[missing],
        &[missing],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert!(child_error.starts_with(b"OSError:"), "{child_error:?}");
    // CPython clears err_msg before attempting exec, so the message is empty;
    // the parent looks up strerror() from the errno field.
    assert_eq!(
        child_error,
        format!("OSError:{:x}:", libc::ENOENT).into_bytes()
    );
    assert_eq!(status, 255);
}

/// With no `preexec_fn`, uid, gid or extra groups the spawn takes the `vfork`
/// path. A missing bare executable (no slash, so the child's `execv` also
/// searches `PATH`) must still be reported through the errpipe protocol
/// unchanged; `subprocess.py` turns `errno` + empty message into a
/// `FileNotFoundError` naming the bare executable.
#[test]
fn vfork_path_reports_a_missing_bare_executable_as_enoent() {
    let errpipe = Pipe::new();
    let missing = "hydro-posixsubprocess-vfork-missing";
    let args = spawn_args(
        &[missing],
        &[missing],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert_eq!(
        child_error,
        format!("OSError:{:x}:", libc::ENOENT).into_bytes()
    );
    assert_eq!(status, 255);
}

/// A simple successful spawn through the `vfork` path runs to completion and
/// leaves the calling thread's signal mask exactly as it found it (the parent
/// blocks every signal around `vfork` and must restore the old mask).
#[test]
fn vfork_path_spawns_a_command_and_restores_the_parent_signal_mask() {
    let errpipe = Pipe::new();
    let args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let before = current_sigmask();
    let pid = launch(&args);
    let after = current_sigmask();
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();

    assert_eq!(wait_child(pid), 0);
    assert!(child_error.is_empty(), "{child_error:?}");
    assert!(
        same_sigmask(&before, &after),
        "fork_exec must restore the calling thread's signal mask after vfork"
    );
}

/// The `vfork` child resets caught dispositions but leaves ignored ones
/// ignored, which `execve` preserves. If the ignored SIGUSR2 were reset the
/// exec'd shell would die from the self-signal instead of exiting 0.
#[test]
fn vfork_child_preserves_ignored_signals_across_exec() {
    let ignored = IgnoredSignal::ignore(libc::SIGUSR2);
    let errpipe = Pipe::new();
    let args = spawn_args(
        &["/bin/sh", "-c", "kill -s USR2 $$"],
        &["/bin/sh"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child_status(pid);
    drop(ignored);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert!(
        libc::WIFEXITED(status),
        "the ignored signal must stay ignored; status {status:#x}"
    );
    assert_eq!(libc::WEXITSTATUS(status), 0);
}

#[test]
fn chdir_failure_is_reported_as_noexec_chdir() {
    let errpipe = Pipe::new();
    let missing = "/nonexistent/hydro-posixsubprocess-cwd";
    let args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        text(missing),
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert!(child_error.starts_with(b"OSError:"), "{child_error:?}");
    assert!(
        child_error
            .windows(b":noexec:chdir".len())
            .any(|window| window == b":noexec:chdir"),
        "{child_error:?}"
    );
    assert_eq!(status, 255);
}

#[test]
fn close_fds_keeps_pass_fds_and_closes_the_rest() {
    let kept = Pipe::new();
    let leaked = Pipe::new();
    // Make the non-passed descriptor inheritable so only `close_fds` can
    // remove it; otherwise CLOEXEC alone would hide a broken close loop.
    clear_close_on_exec(leaked.read);
    let errpipe = Pipe::new();
    let script = format!(
        "test -e /dev/fd/{} && test ! -e /dev/fd/{}",
        kept.read, leaked.read
    );
    let args = spawn_args(
        &["/bin/sh", "-c", script.as_str()],
        &["/bin/sh"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[kept.read],
    );
    let pid = launch(&args);
    kept.close_read();
    kept.close_write();
    leaked.close_read();
    leaked.close_write();
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert_eq!(status, 0);
}

#[test]
fn close_fds_with_a_small_errpipe_write_is_rejected() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (3, 2),
        &[],
    );
    args[3] = int_tuple(&[]);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    assert!(message().contains("errpipe_write must be >= 3"), "{}", message());
}

#[test]
fn unsorted_pass_fds_are_rejected() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (6, 7),
        &[],
    );
    args[3] = int_tuple(&[5, 3]);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    assert!(
        message().contains("bad value(s) in fds_to_keep"),
        "{}",
        message()
    );
}

#[test]
fn setsid_starts_a_new_session() {
    // `/bin/cat` blocks reading stdin, so the child is still alive (and not a
    // zombie) when the parent queries its session with `getsid`.
    let stdin = Pipe::new();
    let errpipe = Pipe::new();
    let mut args = spawn_args(
        &["/bin/cat"],
        &["/bin/cat"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[6] = int(stdin.read as i64);
    args[15] = value::TRUE; // call_setsid
    let pid = launch(&args);
    stdin.close_read();
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    assert!(child_error.is_empty(), "{child_error:?}");

    let session = unsafe { libc::getsid(pid) };
    assert_eq!(session, pid, "setsid() did not run in the child");

    stdin.close_write();
    let status = wait_child_status(pid);
    assert!(libc::WIFEXITED(status), "status {status:#x}");
    assert_eq!(libc::WEXITSTATUS(status), 0);
}

#[test]
fn process_group_makes_the_child_a_group_leader() {
    let stdin = Pipe::new();
    let errpipe = Pipe::new();
    let mut args = spawn_args(
        &["/bin/cat"],
        &["/bin/cat"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[6] = int(stdin.read as i64);
    args[16] = int(0); // pgid_to_set
    let pid = launch(&args);
    stdin.close_read();
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    assert!(child_error.is_empty(), "{child_error:?}");

    let group = unsafe { libc::getpgid(pid) };
    assert_eq!(group, pid, "setpgid(0, 0) did not run in the child");

    stdin.close_write();
    let status = wait_child_status(pid);
    assert!(libc::WIFEXITED(status), "status {status:#x}");
    assert_eq!(libc::WEXITSTATUS(status), 0);
}

#[test]
fn restore_signals_resets_sigpipe_to_default() {
    let ignored = IgnoredSignal::ignore(libc::SIGPIPE);

    // A pipe whose read end is already closed: a default SIGPIPE disposition
    // kills the writer, while an ignored one turns the write into EPIPE.
    let spawn_writer = |restore_signals: bool| -> libc::c_int {
        let broken_pipe = Pipe::new();
        broken_pipe.close_read();
        let errpipe = Pipe::new();
        let mut args = spawn_args(
            &["/bin/echo", "hello"],
            &["/bin/echo"],
            NONE,
            NONE,
            broken_pipe.write,
            (errpipe.read, errpipe.write),
            &[],
        );
        args[14] = if restore_signals {
            value::TRUE
        } else {
            value::FALSE
        };
        let pid = launch(&args);
        broken_pipe.close_write();
        errpipe.close_write();
        let child_error = read_all(errpipe.read);
        errpipe.close_read();
        assert!(child_error.is_empty(), "{child_error:?}");
        wait_child_status(pid)
    };

    let restored = spawn_writer(true);
    assert!(
        libc::WIFSIGNALED(restored),
        "restore_signals=True must reset SIGPIPE to SIG_DFL; status {restored:#x}"
    );
    assert_eq!(libc::WTERMSIG(restored), libc::SIGPIPE);

    let inherited = spawn_writer(false);
    assert!(
        libc::WIFEXITED(inherited),
        "restore_signals=False must inherit the ignored SIGPIPE; status {inherited:#x}"
    );
    assert_ne!(libc::WEXITSTATUS(inherited), 0);

    drop(ignored);
}

#[test]
fn exec_permission_failure_is_reported_through_the_error_pipe() {
    use std::os::unix::fs::PermissionsExt;

    let script = std::env::temp_dir().join(format!(
        "hydro-posixsubprocess-eacces-{}-{}.sh",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::write(&script, b"#!/bin/sh\nexit 0\n").expect("script");
    let metadata = std::fs::metadata(&script).expect("script metadata");
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o644);
    std::fs::set_permissions(&script, permissions).expect("script permissions");
    let executable = script.to_str().expect("utf-8 temp path");

    let errpipe = Pipe::new();
    let args = spawn_args(
        &[executable],
        &[executable],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child_status(pid);
    let _ = std::fs::remove_file(&script);

    // CPython clears the message before exec; the parent derives strerror()
    // from the errno field.
    assert_eq!(
        child_error,
        format!("OSError:{:x}:", libc::EACCES).into_bytes()
    );
    assert!(libc::WIFEXITED(status), "status {status:#x}");
    assert_eq!(libc::WEXITSTATUS(status), 255);
}

#[test]
fn non_tuple_pass_fds_is_rejected() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[3] = list_new(Vec::new());
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert_eq!(message(), "fork_exec() argument 4 must be tuple, not list");
}

#[test]
fn non_integer_extra_groups_are_rejected() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[18] = list_new(vec![text("wheel")]);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert!(
        message().contains("extra_groups must be integers"),
        "{}",
        message()
    );
}

#[test]
fn wrong_argument_count_uses_cpython_wording() {
    exc::init();
    let result = call("fork_exec", &[]);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert_eq!(
        message(),
        "fork_exec expected 22 arguments, got 0"
    );
}

#[test]
fn non_integer_file_descriptor_arguments_are_rejected() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[13] = value::float_new(1.5);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert_eq!(
        message(),
        "'float' object cannot be interpreted as an integer"
    );
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn dirent_names_parse_only_decimal_descriptors() {
    // The `/proc/self/fd` fallback must never mistake `.`/`..` (or a name with
    // a non-digit) for a descriptor to close.
    // SAFETY: each pointer/length pair describes a NUL-terminated byte literal
    // owned by this test.
    unsafe {
        assert_eq!(dirent_fd(c"17".as_ptr().cast(), 3), Some(17));
        assert_eq!(dirent_fd(c"0".as_ptr().cast(), 2), Some(0));
        assert_eq!(dirent_fd(c".".as_ptr().cast(), 2), None);
        assert_eq!(dirent_fd(c"..".as_ptr().cast(), 3), None);
        assert_eq!(dirent_fd(c"x1".as_ptr().cast(), 3), None);
        assert_eq!(dirent_fd(c"1x".as_ptr().cast(), 3), None);
        assert_eq!(dirent_fd(c"".as_ptr().cast(), 1), None);
    }
}

#[test]
fn embedded_null_in_env_is_rejected_with_cpythons_message() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[5] = bytes_list(&[&b"FOO=a\0b"[..]]);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    assert_eq!(message(), "embedded null byte");
}

#[test]
fn stdin_stdout_and_stderr_redirection_with_cwd_and_env() {
    let directory = scratch_path("redirect");
    std::fs::create_dir_all(&directory).expect("scratch directory");
    let canonical = std::fs::canonicalize(&directory).expect("canonical path");

    let input = Pipe::new();
    let output = Pipe::new();
    let errors = Pipe::new();
    let errpipe = Pipe::new();
    let mut args = spawn_args(
        &["/bin/cat"],
        &["/bin/cat"],
        text(canonical.to_str().expect("utf-8 temp path")),
        bytes_list(&[&b"HYDRO_REDIRECT=1"[..]]),
        output.write,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[6] = int(input.read as i64); // p2cread -> fd 0
    args[11] = int(errors.write as i64); // errwrite -> fd 2

    write_bytes(input.write, b"through stdin\n");
    input.close_write();

    let pid = launch(&args);
    input.close_read();
    output.close_write();
    errors.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_errors = read_all(errors.read);
    errors.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);
    let _ = std::fs::remove_dir_all(&directory);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert!(child_errors.is_empty(), "{child_errors:?}");
    assert_eq!(status, 0);
    assert_eq!(captured, b"through stdin\n");
}

#[test]
fn stderr_is_redirected_through_errwrite() {
    let output = Pipe::new();
    let errors = Pipe::new();
    let errpipe = Pipe::new();
    let missing = "/nonexistent/hydro-posixsubprocess-stderr";
    let mut args = spawn_args(
        &["/bin/cat", missing],
        &["/bin/cat"],
        NONE,
        NONE,
        output.write,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[11] = int(errors.write as i64); // errwrite -> fd 2

    let pid = launch(&args);
    output.close_write();
    errors.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_errors = read_all(errors.read);
    errors.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child_status(pid);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert!(captured.is_empty(), "{captured:?}");
    // `cat` writes its strerror()-based diagnostic here; assert only that the
    // redirection carried it, not the (localised) text.
    assert!(!child_errors.is_empty(), "stderr was not redirected");
    assert!(libc::WIFEXITED(status));
    assert_ne!(libc::WEXITSTATUS(status), 0);
}

#[test]
fn pass_fds_survive_exec_and_can_be_opened_by_the_child() {
    let payload = Pipe::new();
    let output = Pipe::new();
    let errpipe = Pipe::new();
    write_bytes(payload.write, b"inherited fd\n");
    payload.close_write();

    // Only an inherited descriptor has a `/dev/fd/<n>` entry after exec, so
    // reading it succeeds exactly when pass_fds skipped both CLOEXEC and the
    // close sweep.
    let inherited = format!("/dev/fd/{}", payload.read);
    let args = spawn_args(
        &["/bin/cat", inherited.as_str()],
        &["/bin/cat"],
        NONE,
        NONE,
        output.write,
        (errpipe.read, errpipe.write),
        &[payload.read],
    );
    let pid = launch(&args);
    payload.close_read();
    output.close_write();
    errpipe.close_write();

    let captured = read_all(output.read);
    output.close_read();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert_eq!(status, 0);
    assert_eq!(captured, b"inherited fd\n");
}

#[test]
fn preexec_fn_exception_is_reported_as_subprocess_error() {
    let errpipe = Pipe::new();
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    // `next()` without an argument raises TypeError inside the child.
    args[21] = value::builtin_function_new(hydro_ir::Builtin::Next);

    let pid = launch(&args);
    errpipe.close_write();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert_eq!(
        child_error,
        b"SubprocessError:0:Exception occurred in preexec_fn."
    );
    assert_eq!(status, 255);
}

#[test]
fn exec_reports_the_first_non_missing_error_across_the_executable_list() {
    use std::os::unix::fs::PermissionsExt;

    let script = scratch_path("eacces-first.sh");
    std::fs::write(&script, b"#!/bin/sh\nexit 0\n").expect("script");
    let mut permissions = std::fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o644);
    std::fs::set_permissions(&script, permissions).expect("script permissions");
    let executable = script.to_str().expect("utf-8 temp path");
    let missing = "/nonexistent/hydro-posixsubprocess-second";

    let errpipe = Pipe::new();
    let args = spawn_args(
        &[executable],
        &[executable, missing],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);
    let _ = std::fs::remove_file(&script);

    // The later ENOENT is ignored: the first error that is neither ENOENT nor
    // ENOTDIR is the one reported.
    assert_eq!(
        child_error,
        format!("OSError:{:x}:", libc::EACCES).into_bytes()
    );
    assert_eq!(status, 255);
}

#[test]
fn exec_reports_the_last_missing_path_error_when_every_attempt_misses() {
    let file = scratch_path("not-a-directory");
    std::fs::write(&file, b"").expect("regular file");
    let through_file = format!("{}/child", file.to_str().expect("utf-8 temp path"));
    let missing = "/nonexistent/hydro-posixsubprocess-first";

    let errpipe = Pipe::new();
    let args = spawn_args(
        &[missing],
        &[missing, through_file.as_str()],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    let pid = launch(&args);
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);
    let _ = std::fs::remove_file(&file);

    // No attempt produced a non-missing-path error, so the last attempt's
    // ENOTDIR (not the first ENOENT) is reported.
    assert_eq!(
        child_error,
        format!("OSError:{:x}:", libc::ENOTDIR).into_bytes()
    );
    assert_eq!(status, 255);
}

#[test]
fn restore_signals_resets_sigxfsz_to_default() {
    let ignored = IgnoredSignal::ignore(libc::SIGXFSZ);

    let spawn = |restore_signals: bool| -> libc::c_int {
        let errpipe = Pipe::new();
        let mut args = spawn_args(
            &["/bin/sh", "-c", "kill -s XFSZ $$"],
            &["/bin/sh"],
            NONE,
            NONE,
            -1,
            (errpipe.read, errpipe.write),
            &[],
        );
        args[14] = if restore_signals {
            value::TRUE
        } else {
            value::FALSE
        };
        let pid = launch(&args);
        errpipe.close_write();
        let child_error = read_all(errpipe.read);
        errpipe.close_read();
        assert!(child_error.is_empty(), "{child_error:?}");
        wait_child_status(pid)
    };

    let restored = spawn(true);
    assert!(
        libc::WIFSIGNALED(restored),
        "restore_signals=True must reset SIGXFSZ to SIG_DFL; status {restored:#x}"
    );
    assert_eq!(libc::WTERMSIG(restored), libc::SIGXFSZ);

    let inherited = spawn(false);
    assert!(
        libc::WIFEXITED(inherited),
        "restore_signals=False must inherit the ignored SIGXFSZ; status {inherited:#x}"
    );
    assert_eq!(libc::WEXITSTATUS(inherited), 0);

    drop(ignored);
}

#[test]
fn close_fds_false_still_closes_the_parent_pipe_ends_in_the_child() {
    let p2cwrite = Pipe::new();
    let c2pread = Pipe::new();
    let errread = Pipe::new();
    // Inheritable so only the explicit child-side closes can remove them;
    // otherwise CLOEXEC would hide a missing close.
    clear_close_on_exec(p2cwrite.write);
    clear_close_on_exec(c2pread.read);
    clear_close_on_exec(errread.read);

    let errpipe = Pipe::new();
    let script = format!(
        "test ! -e /dev/fd/{} && test ! -e /dev/fd/{} && test ! -e /dev/fd/{}",
        p2cwrite.write, c2pread.read, errread.read
    );
    let mut args = spawn_args(
        &["/bin/sh", "-c", script.as_str()],
        &["/bin/sh"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[2] = value::FALSE; // close_fds
    args[7] = int(p2cwrite.write as i64);
    args[8] = int(c2pread.read as i64);
    args[10] = int(errread.read as i64);

    let pid = launch(&args);
    p2cwrite.close_write();
    c2pread.close_read();
    errread.close_read();
    errpipe.close_write();

    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child(pid);

    assert!(child_error.is_empty(), "{child_error:?}");
    assert_eq!(status, 0, "a parent pipe end leaked into the child");
}

#[test]
fn env_entries_must_be_bytes() {
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[5] = list_new(vec![text("FOO=bar")]);
    exc::init();
    let result = call("fork_exec", &args);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert_eq!(message(), "expected bytes, str found");
}

#[test]
fn gid_and_uid_conversion_errors_use_cpythons_messages() {
    // Non-integer gid.
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[17] = text("wheel");
    exc::init();
    assert_eq!(call("fork_exec", &args), NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::TYPE_ERROR));
    assert_eq!(message(), "gid should be integer, not str");

    // Negative uid other than the -1 sentinel.
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[19] = int(-2);
    exc::init();
    assert_eq!(call("fork_exec", &args), NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::OVERFLOW_ERROR));
    assert_eq!(message(), "uid is less than minimum");

    // gid beyond the values `_Py_Gid_Converter` can represent.
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[17] = value::bigint_new(num_bigint::BigInt::from(u64::MAX));
    exc::init();
    assert_eq!(call("fork_exec", &args), NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::OVERFLOW_ERROR));
    assert_eq!(message(), "gid is greater than maximum");

    // A group id outside `gid_t` is reported with the groups-specific text.
    let mut args = spawn_args(
        &["/bin/true"],
        &["/bin/true"],
        NONE,
        NONE,
        -1,
        (4, 5),
        &[],
    );
    args[18] = list_new(vec![int(-2)]);
    exc::init();
    assert_eq!(call("fork_exec", &args), NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    assert_eq!(message(), "invalid group id");
}

#[test]
fn restore_signals_leaves_other_dispositions_alone() {
    let ignored = IgnoredSignal::ignore(libc::SIGUSR1);

    let errpipe = Pipe::new();
    let mut args = spawn_args(
        &["/bin/sh", "-c", "kill -s USR1 $$"],
        &["/bin/sh"],
        NONE,
        NONE,
        -1,
        (errpipe.read, errpipe.write),
        &[],
    );
    args[14] = value::TRUE;
    let pid = launch(&args);
    errpipe.close_write();
    let child_error = read_all(errpipe.read);
    errpipe.close_read();
    let status = wait_child_status(pid);

    assert!(child_error.is_empty(), "{child_error:?}");
    // `_Py_RestoreSignals` only resets SIGPIPE/SIGXFSZ; an ignored SIGUSR1
    // stays ignored (and the shell reports the self-kill as success).
    assert!(libc::WIFEXITED(status), "status {status:#x}");
    assert_eq!(libc::WEXITSTATUS(status), 0);

    drop(ignored);
}

fn cstrings(items: &[&str]) -> Vec<CString> {
    items
        .iter()
        .map(|item| CString::new(*item).expect("no embedded NUL"))
        .collect()
}

#[test]
fn launcher_translation_accepts_cpython_interpreter_invocations() {
    let dir = std::env::temp_dir().join(format!(
        "hydro-launcher-argv-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let script = dir.join("child.py");
    std::fs::write(&script, b"print('child')\n").expect("script");
    let script_text = script.to_string_lossy().into_owned();

    // Interpreter options before a script path are consumed and the script
    // becomes `tea infuse <script>`; trailing tokens stay program arguments.
    let argv = cstrings(&["/exe", "-E", "-W", "ignore", "-X", "dev", &script_text, "a"]);
    let translated = translate_python_launcher_argv(&argv).expect("script form");
    let words: Vec<Vec<u8>> = translated
        .iter()
        .map(|item| item.as_bytes().to_vec())
        .collect();
    assert_eq!(
        words,
        vec![
            b"/exe".to_vec(),
            b"infuse".to_vec(),
            b"--color=never".to_vec(),
            script_text.as_bytes().to_vec(),
            b"a".to_vec(),
        ]
    );

    // `-c` keeps the code and the program arguments, dropping options. `-W`
    // and `-X` consume a separate value; the joined spellings are options.
    let argv = cstrings(&["/exe", "-I", "-Xdev", "-Wignore", "-c", "print(1)", "a"]);
    let translated = translate_python_launcher_argv(&argv).expect("-c form");
    let words: Vec<Vec<u8>> = translated
        .iter()
        .map(|item| item.as_bytes().to_vec())
        .collect();
    assert_eq!(
        words,
        vec![
            b"/exe".to_vec(),
            b"-c".to_vec(),
            b"print(1)".to_vec(),
            b"a".to_vec(),
        ]
    );

    // A bare `-c` invocation keeps the same launcher and code.
    let argv = cstrings(&["/exe", "-c", "x"]);
    let translated = translate_python_launcher_argv(&argv).expect("bare -c form");
    let words: Vec<Vec<u8>> = translated
        .iter()
        .map(|item| item.as_bytes().to_vec())
        .collect();
    assert_eq!(
        words,
        vec![b"/exe".to_vec(), b"-c".to_vec(), b"x".to_vec()]
    );

    // `-m module` becomes `tea -c` running the module with `runpy`, keeping
    // the program arguments after the module name.
    let argv = cstrings(&["/exe", "-X", "faulthandler", "-I", "-m", "base64", "-d", "f"]);
    let translated = translate_python_launcher_argv(&argv).expect("-m form");
    let words: Vec<Vec<u8>> = translated
        .iter()
        .map(|item| item.as_bytes().to_vec())
        .collect();
    assert_eq!(words[0], b"/exe".to_vec());
    assert_eq!(words[1], b"-c".to_vec());
    let code = String::from_utf8(words[2].clone()).expect("utf-8 bootstrap");
    assert!(code.contains("runpy.run_module(\"base64\""));
    assert!(code.contains("alter_sys=True"));
    assert_eq!(words[3..], [b"-d".to_vec(), b"f".to_vec()]);

    // Native `tea` subcommands, unsupported CPython modes and a bare launcher
    // stay untouched so the CLI reports its own usage error.
    let native = cstrings(&["/exe", "infuse", "missing.py"]);
    assert!(translate_python_launcher_argv(&native).is_none());
    let stdin = cstrings(&["/exe", "-"]);
    assert!(translate_python_launcher_argv(&stdin).is_none());
    assert!(translate_python_launcher_argv(&cstrings(&["/exe"])).is_none());
    let unknown = cstrings(&["/exe", "--unknown", &script_text]);
    assert!(translate_python_launcher_argv(&unknown).is_none());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn jit_launcher_detection_accepts_a_c_process_without_a_jit_source() {
    // `run`/`infuse` registers a JIT source; `tea -c` is recognised by its
    // program name instead, so nested `Popen` calls from `-c` code translate.
    assert!(is_jit_launcher_process(true, None));
    assert!(is_jit_launcher_process(true, Some("infuse")));
    assert!(is_jit_launcher_process(false, Some("-c")));
    assert!(!is_jit_launcher_process(false, None));
    assert!(!is_jit_launcher_process(false, Some("infuse")));
    assert!(!is_jit_launcher_process(false, Some("/usr/bin/python3")));
}

#[test]
fn fork_failure_maps_errno_to_the_os_error_subclass() {
    exc::init();
    let error = fork_failure_value(libc::EAGAIN, "Resource temporarily unavailable");
    let keep = crate::heap::root_values(&[error]);
    assert_eq!(
        value::exception_data(error).expect("OSError payload").tag,
        exc::BLOCKING_IO_ERROR
    );
    assert_eq!(value::type_name(error), "BlockingIOError");
    assert_eq!(
        value::as_integer(exc::exception_attr(error, "errno").expect("errno")),
        Some(i64::from(libc::EAGAIN))
    );
    assert_eq!(
        value::to_string(error),
        format!("[Errno {}] Resource temporarily unavailable", libc::EAGAIN)
    );
    crate::heap::release_roots(keep);
}

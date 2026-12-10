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

fn wait_child(pid: libc::pid_t) -> libc::c_int {
    let mut status = 0;
    loop {
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == pid {
            break;
        }
        if reaped < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        panic!("waitpid({pid}) failed");
    }
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        -1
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
        child_error.contains(b":noexec:chdir"),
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

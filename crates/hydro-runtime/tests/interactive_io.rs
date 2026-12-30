//! Pty- and pipe-driven integration tests for interactive terminal reads.
//!
//! Every interactive child runs in its own process and is killed after a
//! bounded timeout: a blocked `readline`/`getpass` is a test failure, never an
//! infinite wait.
// Test helpers call the runtime C ABI directly.
#![allow(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use hydro_runtime::abi::*;

fn text(value: &str) -> i64 {
    hydro_str_new(value.as_ptr(), value.len())
}

fn value_text(value: i64) -> String {
    let mut needed = 0u64;
    let status = hydro_str_copy(value, std::ptr::null_mut(), 0, &mut needed);
    if status != 2 {
        return format!("<non-str value, status {status}>");
    }
    let mut buffer = vec![0u8; needed as usize];
    let mut copied = 0u64;
    let status = hydro_str_copy(value, buffer.as_mut_ptr(), buffer.len() as u64, &mut copied);
    if status != 1 {
        return format!("<copy failed, status {status}>");
    }
    String::from_utf8_lossy(&buffer[..copied as usize]).into_owned()
}

fn write_all_fd(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        // SAFETY: `data` is a valid readable slice and `fd` is an open pipe or
        // pty descriptor owned by the test.
        let written = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if written > 0 {
            data = &data[written as usize..];
        } else {
            break;
        }
    }
}

/// Runs `source` through the runtime's `exec` builtin in the current process.
///
/// Errors are printed to stderr and reported as a non-zero exit status. Used
/// only in a forked child so a blocked read can be killed by the parent.
fn run_source(source: &str) -> i32 {
    hydro_runtime_init();
    let exec = hydro_builtin_function(b"exec".as_ptr(), 4);
    let globals = hydro_dict_new(0, std::ptr::null(), std::ptr::null());
    let source = text(source);
    let args = [source, globals];
    hydro_call(exec, args.len(), args.as_ptr());
    if hydro_exc_pending() != 0 {
        let message = value_text(hydro_to_str(hydro_exc_value()));
        let output = format!("EXC {message}\n");
        write_all_fd(2, output.as_bytes());
        return 1;
    }
    0
}

fn exit_status(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        -libc::WTERMSIG(status)
    } else {
        -1
    }
}

struct ChildResult {
    output: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: i32,
    timed_out: bool,
}

fn drain_nonblocking(fd: i32, into: &mut Vec<u8>) {
    let mut buffer = [0u8; 4096];
    loop {
        // SAFETY: `buffer` is a valid writable destination and `fd` is open.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        match read {
            n if n > 0 => into.extend_from_slice(&buffer[..n as usize]),
            _ => break,
        }
    }
}

fn set_nonblocking(fd: i32) {
    // SAFETY: `fd` is an open descriptor owned by the test.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
}

fn open_pty_pair() -> Option<(i32, i32)> {
    // SAFETY: `posix_openpt`/`grantpt`/`unlockpt`/`ptsname_r` only touch the
    // descriptors and the stack buffer allocated here.
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if master < 0 {
            return None;
        }
        if libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
            libc::close(master);
            return None;
        }
        let mut name = [0 as libc::c_char; 128];
        if libc::ptsname_r(master, name.as_mut_ptr(), name.len()) != 0 {
            libc::close(master);
            return None;
        }
        let slave = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if slave < 0 {
            libc::close(master);
            return None;
        }
        Some((master, slave))
    }
}

/// Forks a child attached to a pty, sends `send` after `wait_for` appears (or
/// after `delay`), and collects the pty output with a hard timeout.
fn run_pty_child(
    source: &str,
    send: &[u8],
    wait_for: Option<&[u8]>,
    delay: Duration,
    timeout: Duration,
) -> ChildResult {
    let Some((master, slave)) = open_pty_pair() else {
        return ChildResult {
            output: Vec::new(),
            stderr: Vec::new(),
            exit_code: 0,
            timed_out: false,
        };
    };
    // SAFETY: `fork` is called before the child initialises runtime threads;
    // the child immediately sets up its tty and runs the requested source.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // Child.
        unsafe {
            libc::close(master);
            libc::setsid();
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave, 0);
            libc::dup2(slave, 1);
            libc::dup2(slave, 2);
            if slave > 2 {
                libc::close(slave);
            }
        }
        let code = run_source(source);
        // SAFETY: flush C stdio is unnecessary here (Hydro writes with write(2));
        // `_exit` avoids running test-harness destructors in the forked child.
        unsafe { libc::_exit(code) };
    }
    // Parent.
    unsafe {
        libc::close(slave);
    }
    set_nonblocking(master);
    let start = Instant::now();
    let mut sent = false;
    let mut output = Vec::new();
    let mut child_status = 0;
    let mut timed_out = false;
    loop {
        let elapsed = start.elapsed();
        let trigger = match wait_for {
            Some(marker) => {
                marker.is_empty() || output.windows(marker.len()).any(|window| window == marker)
            }
            None => elapsed >= delay,
        };
        if !sent && trigger {
            write_all_fd(master, send);
            sent = true;
        }
        drain_nonblocking(master, &mut output);
        // SAFETY: our child pid and a valid status slot.
        let waited = unsafe { libc::waitpid(pid, &mut child_status, libc::WNOHANG) };
        if waited == pid {
            break;
        }
        if elapsed >= timeout {
            // SAFETY: the child is still running and we own its pid.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut child_status, 0);
            }
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Drain anything that arrived just before exit.
    for _ in 0..5 {
        drain_nonblocking(master, &mut output);
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: `master` is our owned pty descriptor.
    unsafe {
        libc::close(master);
    }
    ChildResult {
        output,
        stderr: Vec::new(),
        exit_code: exit_status(child_status),
        timed_out,
    }
}

/// Forks a child with stdin/stdout/stderr pipes, optionally writes `input` to
/// stdin after `wait_for` appears on stderr (or after `delay`), and collects
/// both output streams with a hard timeout.
fn run_pipe_child(
    source: &str,
    input: Option<&[u8]>,
    wait_for: Option<&[u8]>,
    delay: Duration,
    timeout: Duration,
) -> ChildResult {
    let mut stdin_pipe = [0i32; 2];
    let mut stdout_pipe = [0i32; 2];
    let mut stderr_pipe = [0i32; 2];
    // SAFETY: each call fills the two-element array with fresh descriptors.
    unsafe {
        if libc::pipe(stdin_pipe.as_mut_ptr()) != 0 {
            return ChildResult {
                output: Vec::new(),
                stderr: Vec::new(),
                exit_code: 0,
                timed_out: false,
            };
        }
        if libc::pipe(stdout_pipe.as_mut_ptr()) != 0 || libc::pipe(stderr_pipe.as_mut_ptr()) != 0 {
            return ChildResult {
                output: Vec::new(),
                stderr: Vec::new(),
                exit_code: 0,
                timed_out: false,
            };
        }
    }
    // SAFETY: same fork contract as `run_pty_child`.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // Child.
        unsafe {
            libc::close(stdin_pipe[1]);
            libc::close(stdout_pipe[0]);
            libc::close(stderr_pipe[0]);
            libc::setsid();
            libc::dup2(stdin_pipe[0], 0);
            libc::dup2(stdout_pipe[1], 1);
            libc::dup2(stderr_pipe[1], 2);
            for fd in [stdin_pipe[0], stdout_pipe[1], stderr_pipe[1]] {
                if fd > 2 {
                    libc::close(fd);
                }
            }
        }
        let code = run_source(source);
        // SAFETY: see `run_pty_child`.
        unsafe { libc::_exit(code) };
    }
    // Parent.
    unsafe {
        libc::close(stdin_pipe[0]);
        libc::close(stdout_pipe[1]);
        libc::close(stderr_pipe[1]);
    }
    let stdin_fd = stdin_pipe[1];
    let stdout_fd = stdout_pipe[0];
    let stderr_fd = stderr_pipe[0];
    set_nonblocking(stdout_fd);
    set_nonblocking(stderr_fd);
    let mut input = input;
    if input.is_none() {
        // SAFETY: child side of the stdin pipe.
        unsafe {
            libc::close(stdin_fd);
        }
    }
    let start = Instant::now();
    let mut output = Vec::new();
    let mut stderr = Vec::new();
    let mut child_status = 0;
    let mut timed_out = false;
    loop {
        let elapsed = start.elapsed();
        let trigger = match wait_for {
            Some(marker) => {
                marker.is_empty() || stderr.windows(marker.len()).any(|window| window == marker)
            }
            None => elapsed >= delay,
        };
        if let Some(data) = input {
            if trigger {
                write_all_fd(stdin_fd, data);
                // SAFETY: closing the parent's write end so a fallback stdin
                // read sees EOF after the password line.
                unsafe {
                    libc::close(stdin_fd);
                }
                input = None;
            }
        }
        drain_nonblocking(stdout_fd, &mut output);
        drain_nonblocking(stderr_fd, &mut stderr);
        // SAFETY: our child pid and a valid status slot.
        let waited = unsafe { libc::waitpid(pid, &mut child_status, libc::WNOHANG) };
        if waited == pid {
            break;
        }
        if elapsed >= timeout {
            // SAFETY: the child is still running and we own its pid.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut child_status, 0);
            }
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..5 {
        drain_nonblocking(stdout_fd, &mut output);
        drain_nonblocking(stderr_fd, &mut stderr);
        std::thread::sleep(Duration::from_millis(5));
    }
    if input.is_some() {
        // SAFETY: close the still-open parent write end.
        unsafe {
            libc::close(stdin_fd);
        }
    }
    // SAFETY: parent read ends are owned descriptors.
    unsafe {
        libc::close(stdout_fd);
        libc::close(stderr_fd);
    }
    ChildResult {
        output,
        stderr,
        exit_code: exit_status(child_status),
        timed_out,
    }
}

fn assert_success(result: &ChildResult, label: &str) {
    assert!(
        !result.timed_out,
        "{label}: timed out; output={:?} stderr={:?}",
        String::from_utf8_lossy(&result.output),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        result.exit_code,
        0,
        "{label}: child failed; output={:?} stderr={:?}",
        String::from_utf8_lossy(&result.output),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn file_io_readline_on_pty_returns_the_line_without_seeking() {
    let source = r#"
import io, os
fd = os.open('/dev/tty', os.O_RDWR | os.O_NOCTTY)
f = io.FileIO(fd, 'w+')
assert not f.seekable(), "tty must not be seekable"
try:
    f.tell()
    raise AssertionError("tell() must raise on a tty")
except OSError:
    pass
print("READY", flush=True)
line = f.readline()
print("LINE", repr(line), flush=True)
"#;
    let result = run_pty_child(
        source,
        b"secret\n",
        Some(b"READY"),
        Duration::from_millis(200),
        Duration::from_secs(8),
    );
    assert_success(&result, "FileIO.readline on pty");
    assert!(
        contains(&result.output, b"LINE b'secret\\n'"),
        "unexpected output: {:?}",
        String::from_utf8_lossy(&result.output)
    );
}

#[test]
fn text_io_wrapper_readline_on_pty_returns_the_line() {
    let source = r#"
import io, os
fd = os.open('/dev/tty', os.O_RDWR | os.O_NOCTTY)
tty = io.FileIO(fd, 'w+')
wrapper = io.TextIOWrapper(tty)
assert not wrapper.seekable(), "tty wrapper must not be seekable"
print("READY", flush=True)
line = wrapper.readline()
print("LINE", repr(line), flush=True)
"#;
    let result = run_pty_child(
        source,
        b"secret\n",
        Some(b"READY"),
        Duration::from_millis(200),
        Duration::from_secs(8),
    );
    assert_success(&result, "TextIOWrapper.readline on pty");
    assert!(
        contains(&result.output, b"LINE 'secret\\n'"),
        "unexpected output: {:?}",
        String::from_utf8_lossy(&result.output)
    );
}

#[test]
fn file_io_sized_reads_and_buffered_read1_on_pty_are_short() {
    let source = r#"
import io, os
fd = os.open('/dev/tty', os.O_RDWR | os.O_NOCTTY)
f = io.FileIO(fd, 'w+')
print("READY", flush=True)
a = f.read(3)
b = f.read(2)
print("READ", repr(a), repr(b), flush=True)
"#;
    let result = run_pty_child(
        source,
        b"abcde\n",
        Some(b"READY"),
        Duration::from_millis(200),
        Duration::from_secs(8),
    );
    assert_success(&result, "FileIO.read on pty");
    assert!(
        contains(&result.output, b"READ b'abc' b'de'"),
        "unexpected output: {:?}",
        String::from_utf8_lossy(&result.output)
    );

    let source = r#"
import io, os
fd = os.open('/dev/tty', os.O_RDWR | os.O_NOCTTY)
reader = io.BufferedReader(io.FileIO(fd, 'w+'))
print("READY", flush=True)
a = reader.read1(3)
b = reader.read1(2)
print("READ1", repr(a), repr(b), flush=True)
"#;
    let result = run_pty_child(
        source,
        b"abcde\n",
        Some(b"READY"),
        Duration::from_millis(200),
        Duration::from_secs(8),
    );
    assert_success(&result, "BufferedReader.read1 on pty");
    assert!(
        contains(&result.output, b"READ1 b'abc' b'de'"),
        "unexpected output: {:?}",
        String::from_utf8_lossy(&result.output)
    );
}

#[test]
fn readline_on_live_pipes_returns_before_eof() {
    let source = r#"
import io, os
r, w = os.pipe()
os.write(w, b"one\ntwo\n")
raw = io.FileIO(r, 'rb')
assert raw.readline() == b"one\n"
assert raw.readline() == b"two\n"

r2, w2 = os.pipe()
os.write(w2, b"alpha\nbeta\n")
text = io.TextIOWrapper(io.FileIO(r2, 'rb'))
assert text.readline() == 'alpha\n'
assert text.readline() == 'beta\n'

r3, w3 = os.pipe()
os.write(w3, b"buffered\n")
buffered = io.BufferedReader(io.FileIO(r3, 'rb'))
assert buffered.readline() == b"buffered\n"

r4, w4 = os.pipe()
os.write(w4, b"wrapped\n")
wrapped = io.TextIOWrapper(io.open(r4, 'rb'))
assert wrapped.readline() == 'wrapped\n'
# Keep the write ends open: every readline above had to return at the newline.
assert w > 0 and w2 > 0 and w3 > 0 and w4 > 0
print("PIPE_OK", flush=True)
"#;
    let result = run_pipe_child(
        source,
        None,
        None,
        Duration::from_millis(0),
        Duration::from_secs(8),
    );
    assert_success(&result, "readline on live pipes");
    assert!(
        contains(&result.output, b"PIPE_OK"),
        "unexpected output: {:?}",
        String::from_utf8_lossy(&result.output)
    );
}

#[test]
fn getpass_reads_a_pty_with_echo_off_and_restores_it() {
    let source = r#"
import getpass, termios
pw = getpass.getpass("pw: ")
restored = bool(termios.tcgetattr(0)[3] & termios.ECHO)
print("RESULT", pw == "s3cr3t", restored, flush=True)
"#;
    let result = run_pty_child(
        source,
        b"s3cr3t\n",
        Some(b"pw: "),
        Duration::from_millis(500),
        Duration::from_secs(8),
    );
    assert_success(&result, "getpass on pty");
    let out = String::from_utf8_lossy(&result.output);
    assert!(
        out.contains("RESULT True True"),
        "unexpected output: {out:?}"
    );
    assert!(
        !out.contains("s3cr3t"),
        "password was echoed on the pty: {out:?}"
    );
    // getpass writes a newline after reading the password.
    let after_prompt = &result.output[result
        .output
        .windows(4)
        .position(|window| window == b"pw: ")
        .map_or(0, |index| index + 4)..];
    assert!(
        contains(after_prompt, b"\n") || contains(after_prompt, b"\r\n"),
        "getpass did not write a newline: {out:?}"
    );
}

#[test]
fn getpass_accepts_an_explicit_stream_on_a_pty() {
    let source = r#"
import getpass, sys, termios
pw = getpass.getpass("custom: ", sys.stderr)
restored = bool(termios.tcgetattr(0)[3] & termios.ECHO)
print("RESULT", pw == "s3cr3t", restored, flush=True)
"#;
    let result = run_pty_child(
        source,
        b"s3cr3t\n",
        Some(b"custom: "),
        Duration::from_millis(500),
        Duration::from_secs(8),
    );
    assert_success(&result, "getpass with stream on pty");
    let out = String::from_utf8_lossy(&result.output);
    assert!(
        out.contains("RESULT True True"),
        "unexpected output: {out:?}"
    );
    assert!(
        !out.contains("s3cr3t"),
        "password was echoed on the pty: {out:?}"
    );
}

#[test]
fn getpass_falls_back_to_stdin_when_dev_tty_is_unavailable() {
    let source = r#"
import getpass, warnings
with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    pw = getpass.getpass("pw: ")
kinds = [type(item.message).__name__ for item in caught]
print("RESULT", pw == "s3cr3t", kinds, flush=True)
"#;
    let result = run_pipe_child(
        source,
        Some(b"s3cr3t\n"),
        Some(b"pw: "),
        Duration::from_millis(500),
        Duration::from_secs(8),
    );
    assert_success(&result, "getpass fallback on pipe");
    let out = String::from_utf8_lossy(&result.output);
    let err = String::from_utf8_lossy(&result.stderr);
    assert!(
        out.contains("RESULT True ['GetPassWarning']"),
        "unexpected output: {out:?} stderr={err:?}"
    );
    assert!(
        err.contains("Warning") && err.contains("pw: "),
        "unexpected stderr: {err:?}"
    );
}

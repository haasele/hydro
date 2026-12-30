#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{encode_int, str_alloc, NONE};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn text(item: &str) -> i64 {
    str_alloc(item.to_string())
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

#[cfg(unix)]
fn dev_null() -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .open("/dev/null")
        .expect("/dev/null")
}

#[cfg(unix)]
fn scratch_file() -> (std::path::PathBuf, std::fs::File) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "hydro-fcntl-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("scratch file");
    (path, file)
}

#[cfg(unix)]
#[test]
fn constants_match_the_platform_headers() {
    assert_eq!(constant("F_GETFD"), Some(int(i64::from(libc::F_GETFD))));
    assert_eq!(constant("F_SETFL"), Some(int(i64::from(libc::F_SETFL))));
    assert_eq!(constant("FD_CLOEXEC"), Some(int(1)));
    assert_eq!(constant("LOCK_EX"), Some(int(2)));
    assert_eq!(constant("LOCK_NB"), Some(int(4)));
    assert_eq!(constant("NOPE"), None);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn i_push_is_absent_without_streams() {
    // Linux has no STREAMS and CPython's `fcntl` exposes no `I_PUSH`
    // there, so `pty` never reaches the guarded push and the module must
    // not invent a value.
    assert_eq!(constant("I_PUSH"), None);
    assert_eq!(constant("I_POP"), None);
    assert_eq!(constant("NOPE"), None);
}

#[cfg(any(target_os = "solaris", target_os = "illumos"))]
#[test]
fn i_push_matches_libc_where_streams_exist() {
    assert_eq!(constant("I_PUSH"), Some(int(i64::from(libc::I_PUSH))));
    assert_eq!(constant("I_POP"), Some(int(i64::from(libc::I_POP))));
}

#[cfg(unix)]
#[test]
fn fcntl_reads_and_sets_descriptor_flags() {
    use std::os::unix::io::AsRawFd;
    exc::init();
    let file = dev_null();
    let fd = file.as_raw_fd();
    let getfd = constant("F_GETFD").expect("F_GETFD");
    let setfd = constant("F_SETFD").expect("F_SETFD");
    let flags = call("fcntl", &[int(i64::from(fd)), getfd]);
    assert!(!exc::pending(), "F_GETFD failed: {}", message());
    value::as_integer(flags).expect("integer flags");

    // Clear `FD_CLOEXEC`, then set it again and observe the bit.
    let result = call("fcntl", &[int(i64::from(fd)), setfd, int(0)]);
    assert!(!exc::pending(), "F_SETFD failed: {}", message());
    assert_eq!(result, int(0));
    let flags = call("fcntl", &[int(i64::from(fd)), getfd]);
    assert!(!exc::pending());
    assert_eq!(value::as_integer(flags).expect("integer flags") & 1, 0);

    let result = call(
        "fcntl",
        &[int(i64::from(fd)), setfd, int(i64::from(libc::FD_CLOEXEC))],
    );
    assert!(!exc::pending(), "F_SETFD failed: {}", message());
    assert_eq!(result, int(0));

    let flags = call("fcntl", &[int(i64::from(fd)), getfd]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(flags).expect("integer flags") & 1,
        i64::from(libc::FD_CLOEXEC) & 1
    );

    // A bytes-like third argument is copied and returned as `bytes`.
    let returned = call("fcntl", &[int(i64::from(fd)), getfd, text("x")]);
    assert!(!exc::pending(), "buffer form failed: {}", message());
    assert_eq!(value::as_bytes(returned), Some(&b"x"[..]));

    let returned = call(
        "fcntl",
        &[int(i64::from(fd)), getfd, value::bytes_from_slice(b"ab")],
    );
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(returned), Some(&b"ab"[..]));
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn ioctl_buffer_form_fills_the_buffer() {
    exc::init();
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `pipe` fills both descriptor slots.
    let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(created, 0, "pipe failed");
    let payload = b"abc";
    // SAFETY: the write descriptor and payload are valid.
    let written = unsafe {
        libc::write(
            fds[1],
            payload.as_ptr() as *const libc::c_void,
            payload.len(),
        )
    };
    assert_eq!(written as usize, payload.len());

    let request = i64::from(libc::FIONREAD as u32);
    let buffer = value::bytes_from_slice(&[0u8; 4]);
    let returned = call("ioctl", &[int(i64::from(fds[0])), int(request), buffer]);
    assert!(!exc::pending(), "ioctl failed: {}", message());
    let returned = value::as_bytes(returned).expect("bytes result");
    assert_eq!(returned.len(), 4);
    let available = i32::from_ne_bytes([returned[0], returned[1], returned[2], returned[3]]);
    assert_eq!(available, payload.len() as i32);

    // SAFETY: both descriptors were created above and are closed once.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
}

#[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
#[test]
fn flock_locks_and_unlocks_a_file() {
    use std::os::unix::io::AsRawFd;
    exc::init();
    let (path, file) = scratch_file();
    let fd = int(i64::from(file.as_raw_fd()));
    let operation = int(1 | 4); // LOCK_EX | LOCK_NB
    assert_eq!(call("flock", &[fd, operation]), NONE);
    assert!(!exc::pending(), "flock failed: {}", message());
    assert_eq!(call("flock", &[fd, int(8)]), NONE);
    assert!(!exc::pending());
    drop(file);
    let _ = std::fs::remove_file(path);
}

#[cfg(unix)]
#[test]
fn lockf_locks_and_unlocks_a_file() {
    use std::os::unix::io::AsRawFd;
    exc::init();
    let (path, file) = scratch_file();
    let fd = int(i64::from(file.as_raw_fd()));
    assert_eq!(call("lockf", &[fd, int(2), int(0)]), NONE);
    assert!(!exc::pending(), "lockf failed: {}", message());
    assert_eq!(call("lockf", &[fd, int(8), int(0)]), NONE);
    assert!(!exc::pending());
    // `LOCK_EX | LOCK_NB` must map to a non-blocking `F_SETLK`, not be passed
    // to `lockf(3)` verbatim (which rejects it with `EINVAL`).
    assert_eq!(call("lockf", &[fd, int(2 | 4), int(0)]), NONE);
    assert!(!exc::pending(), "non-blocking lockf failed: {}", message());
    assert_eq!(call("lockf", &[fd, int(8), int(0)]), NONE);
    assert!(!exc::pending());
    drop(file);
    let _ = std::fs::remove_file(path);
}

#[cfg(unix)]
#[test]
fn argument_validation_raises_documented_errors() {
    exc::init();
    assert_eq!(call("fcntl", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("fcntl", &[text("fd"), int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // CPython 3.14 validates the descriptor itself: a negative value is a
    // `ValueError` raised before the syscall (a closed non-negative one
    // would reach the kernel and surface as `OSError`).
    let closed = -1;
    let getfd = constant("F_GETFD").expect("F_GETFD");
    assert_eq!(call("fcntl", &[int(closed), getfd]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(
        message(),
        "file descriptor cannot be a negative integer (-1)"
    );
    exc::init();

    // A terminal query on a non-terminal descriptor is an errno failure.
    use std::os::unix::io::AsRawFd;
    let null = dev_null();
    let winsize = i64::from(libc::TIOCGWINSZ as u32);
    assert_eq!(
        call("ioctl", &[int(i64::from(null.as_raw_fd())), int(winsize)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(OS_ERROR));
    exc::init();

    assert_eq!(call("flock", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // `whence` is handed to the kernel with the rest of the request; an
    // invalid value surfaces as the `EINVAL` OSError, as in CPython.
    assert_eq!(
        call("lockf", &[int(0), int(2), int(0), int(0), int(7)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(OS_ERROR));
    exc::init();

    // A negative length is a legal `off_t` value; the kernel rejects this
    // reversed range with `EINVAL`.
    assert_eq!(call("lockf", &[int(0), int(2), int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(OS_ERROR));
    exc::init();

    // A command with no LOCK_SH/LOCK_EX/LOCK_UN bit is rejected by CPython.
    assert_eq!(call("lockf", &[int(0), int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(message(), "unrecognized lockf argument");
    exc::init();

    assert_eq!(call("lockf", &[int(0), text("lock")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("nope", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
}

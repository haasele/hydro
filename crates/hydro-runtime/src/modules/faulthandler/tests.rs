#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

/// Pushes one synthetic Python activation named `name` so a report has a frame
/// to print (a plain Rust call has none).
fn with_probe_frame<R>(name: &[u8], line: u32, body: impl FnOnce() -> R) -> R {
    exc::set_file_ptr(b"<probe>".as_ptr(), 7);
    exc::set_line(line);
    let mut slots = [NONE; 1];
    let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
    crate::abi::hydro_frame_enter(name.as_ptr(), name.len());
    let result = body();
    crate::abi::hydro_frame_leave();
    crate::abi::hydro_gc_frame_pop(token);
    result
}

/// A fresh scratch file: the open file (so its descriptor stays valid for the
/// whole test), the descriptor a report is written to, and the path.
fn scratch_file(label: &str) -> (std::fs::File, i64, std::path::PathBuf) {
    let path = temp_root("faulthandler").join(format!("{label}.txt"));
    let file = std::fs::File::create(&path).expect("create report file");
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = i64::from(file.as_raw_fd());
        (file, fd, path)
    }
    #[cfg(not(unix))]
    {
        // Windows has no anonymous report descriptor here; the descriptor-based
        // cases are exercised on unix only.
        (file, 2, path)
    }
}

#[test]
fn faulthandler_tracks_the_enabled_state() {
    exc::init();
    assert_eq!(call("faulthandler", "disable", &[]), FALSE);
    assert_eq!(call("faulthandler", "is_enabled", &[]), FALSE);
    // `enable(file=..., all_threads=..., c_stack=...)` binds CPython's keyword
    // names; the descriptor form needs no stream object.
    let (_file, fd, path) = scratch_file("enable");
    assert_eq!(call("faulthandler", "enable", &[int(fd), FALSE, TRUE]), NONE);
    assert!(!exc::pending());
    assert_eq!(call("faulthandler", "is_enabled", &[]), TRUE);
    // CPython 3.14's `disable()` reports whether the module was enabled.
    assert_eq!(call("faulthandler", "disable", &[]), TRUE);
    assert_eq!(call("faulthandler", "is_enabled", &[]), FALSE);
    assert_eq!(call("faulthandler", "disable", &[]), FALSE);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn dump_traceback_writes_the_cpython_layout() {
    exc::init();
    // `all_threads=False` prints the plain stack header.
    let (_file, fd, path) = scratch_file("dump");
    let result = with_probe_frame(b"funcB", 9, || {
        call("faulthandler", "dump_traceback", &[int(fd), FALSE])
    });
    assert_eq!(result, NONE);
    assert!(!exc::pending());
    assert_eq!(
        std::fs::read_to_string(&path).expect("report is readable"),
        "Stack (most recent call first):\n  File \"<probe>\", line 9 in funcB\n"
    );
    // `all_threads=True` uses the per-thread header, innermost frame first.
    let (_file, fd, path) = scratch_file("dump-all");
    assert_eq!(
        with_probe_frame(b"here", 4, || call(
            "faulthandler",
            "dump_traceback",
            &[int(fd), TRUE]
        )),
        NONE
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("report is readable"),
        format!(
            "Current thread 0x{:016x} (most recent call first):\n  File \"<probe>\", line 4 in here\n",
            crate::heap::current_thread_id()
        )
    );
    let _ = std::fs::remove_file(&path);
    // The keyword spellings reach the same implementation.
    let (_file, fd, path) = scratch_file("dump-kw");
    assert_eq!(
        with_probe_frame(b"kw", 2, || call_kw(
            "faulthandler",
            "dump_traceback",
            &[],
            &[("file", int(fd)), ("all_threads", FALSE)]
        )),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(
        std::fs::read_to_string(&path).expect("report is readable"),
        "Stack (most recent call first):\n  File \"<probe>\", line 2 in kw\n"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn dump_traceback_rejects_bad_destinations() {
    exc::init();
    assert_eq!(call("faulthandler", "dump_traceback", &[int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "file is not a valid file descriptor");
    exc::clear();
    assert_eq!(call("faulthandler", "dump_traceback_later", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "timeout must be greater than 0");
    exc::clear();
    // Cancelling without an armed timer is a no-op, never an error.
    assert_eq!(
        call("faulthandler", "cancel_dump_traceback_later", &[]),
        NONE
    );
    assert!(!exc::pending());
}

#[test]
fn dump_traceback_later_reports_after_the_timeout() {
    exc::init();
    let (_file, fd, path) = scratch_file("later");
    assert_eq!(
        with_probe_frame(b"armed", 7, || call(
            "faulthandler",
            "dump_traceback_later",
            &[crate::value::float_new(0.02), FALSE, int(fd), FALSE]
        )),
        NONE
    );
    assert!(!exc::pending());
    std::thread::sleep(std::time::Duration::from_millis(150));
    let text = std::fs::read_to_string(&path).expect("report is readable");
    assert!(text.starts_with("Timeout (0:00:00.020000)!\n"), "{text}");
    assert!(text.contains("  File \"<probe>\", line 7 in armed\n"), "{text}");
    // A cancelled timer writes nothing at all.
    let (_cancel_file, cancel_fd, cancel_path) = scratch_file("later-cancel");
    assert_eq!(
        with_probe_frame(b"armed", 3, || call(
            "faulthandler",
            "dump_traceback_later",
            &[crate::value::float_new(0.02), FALSE, int(cancel_fd), FALSE]
        )),
        NONE
    );
    assert_eq!(
        call("faulthandler", "cancel_dump_traceback_later", &[]),
        NONE
    );
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(
        std::fs::read(&cancel_path).expect("file is readable"),
        Vec::<u8>::new()
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&cancel_path);
}

#[test]
fn register_and_unregister_validate_their_arguments() {
    exc::init();
    assert_eq!(call("faulthandler", "register", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "invalid signal number");
    exc::clear();
    assert_eq!(call("faulthandler", "unregister", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    // A valid registration is accepted; it installs no kernel handler, so the
    // call only validates and records its arguments.
    assert_eq!(call("faulthandler", "register", &[int(10)]), NONE);
    assert!(!exc::pending());
    assert_eq!(
        call(
            "faulthandler",
            "register",
            &[int(10), int(2), FALSE, TRUE]
        ),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(call("faulthandler", "unregister", &[int(10)]), NONE);
    assert!(!exc::pending());
}

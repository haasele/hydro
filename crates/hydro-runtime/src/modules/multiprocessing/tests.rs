//! Tests for the native `multiprocessing` / `_multiprocessing` surface.

use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn exception_classes_are_exported_under_process_error() {
    exc::init();
    let process_error = get("multiprocessing", "ProcessError");
    assert!(!exc::pending(), "ProcessError: {}", message());
    assert!(value::as_class(process_error).is_some());

    for name in ["BufferTooShort", "TimeoutError", "AuthenticationError"] {
        let class = get("multiprocessing", name);
        assert!(!exc::pending(), "{name}: {}", message());
        let state = value::as_class(class).unwrap_or_else(|| panic!("{name} is not a class"));
        assert_eq!(state.name, name);
        assert!(
            value::is_subclass_of(class, process_error),
            "{name} must derive from ProcessError"
        );
        assert_eq!(
            get("multiprocessing", name),
            class,
            "{name} identity must be stable"
        );
    }

    // `_multiprocessing` shares the package table, so the alias resolves the
    // same class object.
    assert_eq!(get("_multiprocessing", "ProcessError"), process_error);
}

#[test]
fn process_exposes_start_join_and_is_alive() {
    exc::init();
    let target = value::builtin_function_new(hydro_ir::Builtin::Print);
    let process = call("multiprocessing", "Process", &[target]);
    assert!(!exc::pending(), "Process(): {}", message());
    assert_eq!(value::type_name(process), "Process");
    // A dynamically typed receiver reads these through the attribute getter,
    // so the method surface must be bound there.
    for name in ["start", "join", "is_alive", "exitcode"] {
        let bound = attribute(process, name);
        assert!(!exc::pending(), "{name}: {}", message());
        assert!(
            value::as_function(bound).is_some(),
            "{name} must be a bound method"
        );
    }
    // Before the process exits the bound `exitcode()` answers `None`.
    let exitcode = attribute(process, "exitcode");
    assert_eq!(
        crate::core::builtins::call(exitcode, 0, std::ptr::null()),
        value::NONE
    );
    assert!(!exc::pending(), "exitcode(): {}", message());
    // Data attributes still answer directly.
    assert_eq!(attribute(process, "daemon"), value::FALSE);
    assert!(!exc::pending());

    // `Queue` exposes its transfer methods through the same getter.
    let queue = call("multiprocessing", "Queue", &[]);
    assert!(!exc::pending(), "Queue(): {}", message());
    for name in ["put", "put_nowait", "get", "get_nowait"] {
        let bound = attribute(queue, name);
        assert!(!exc::pending(), "Queue.{name}: {}", message());
        assert!(
            value::as_function(bound).is_some(),
            "Queue.{name} must be a bound method"
        );
    }
    exc::init();
}

#[cfg(unix)]
#[test]
fn bad_descriptor_reports_oserror() {
    exc::init();
    let buffer = value::bytes_new(b"x".to_vec());
    let outcome = call("_multiprocessing", "send", &[int(-1), buffer]);
    assert_eq!(outcome, NONE);
    assert_eq!(exc::pending_tag(), exc::OS_ERROR as i64);
    assert!(message().contains("[Errno"), "{}", message());
}

#[cfg(unix)]
#[test]
fn send_round_trips_bytes_over_a_socketpair() {
    exc::init();
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `socketpair` fills both descriptor slots.
    let created = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
    assert_eq!(created, 0, "socketpair failed");

    let payload = b"hydro multiprocessing payload\0";
    let buffer = value::bytes_new(payload.to_vec());
    let sent = call(
        "_multiprocessing",
        "send",
        &[int(i64::from(fds[0])), buffer],
    );
    assert!(!exc::pending(), "send failed: {}", message());
    assert_eq!(as_int(sent), payload.len() as i64);

    let received = call(
        "_multiprocessing",
        "recv",
        &[int(i64::from(fds[1])), int(payload.len() as i64)],
    );
    assert!(!exc::pending(), "recv failed: {}", message());
    assert_eq!(value::as_bytes(received), Some(&payload[..]));

    // SAFETY: both descriptors were created above and are closed once.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
}

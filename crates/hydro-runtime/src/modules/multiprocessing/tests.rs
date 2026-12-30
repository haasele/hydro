//! Tests for the native `multiprocessing` / `_multiprocessing` surface.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
    for name in ["start", "join", "is_alive"] {
        let bound = attribute(process, name);
        assert!(!exc::pending(), "{name}: {}", message());
        assert!(
            value::as_function(bound).is_some(),
            "{name} must be a bound method"
        );
    }
    // Before the process exits the `exitcode` property answers `None`.
    assert_eq!(attribute(process, "exitcode"), value::NONE);
    assert!(!exc::pending(), "exitcode: {}", message());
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

#[test]
fn semlock_class_is_exported_with_sem_value_max() {
    exc::init();
    let class = get("_multiprocessing", "SemLock");
    assert!(!exc::pending(), "SemLock: {}", message());
    assert_eq!(get("_multiprocessing", "SemLock"), class);
    let state = value::as_class(class).expect("SemLock is a class");
    assert_eq!(state.name, "SemLock");
    let maximum = attribute(class, "SEM_VALUE_MAX");
    assert!(!exc::pending(), "SEM_VALUE_MAX: {}", message());
    assert_eq!(as_int(maximum), i64::from(i32::MAX));
    let module = attribute(class, "__module__");
    assert!(!exc::pending(), "__module__: {}", message());
    assert_eq!(value::as_str(module), Some("_multiprocessing"));
    exc::clear();
}

#[cfg(unix)]
#[test]
fn semlock_semaphore_counts_values_and_releases() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fn unique(tag: &str) -> String {
        format!(
            "/hydro-semlock-{}-{tag}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }
    fn unlink(name: &str) {
        let Ok(path) = std::ffi::CString::new(name) else {
            return;
        };
        // SAFETY: `path` is a valid NUL-terminated C string.
        unsafe {
            libc::sem_unlink(path.as_ptr());
        }
    }

    exc::init();
    let class = get("_multiprocessing", "SemLock");
    assert!(!exc::pending(), "SemLock: {}", message());
    let name = unique("sem");
    let semaphore = call_value(
        class,
        &[
            int(1),
            int(2),
            int(3),
            string(&name),
            value::TRUE,
        ],
    );
    assert!(!exc::pending(), "SemLock(): {}", message());
    assert_ne!(as_int(attribute(semaphore, "handle")), 0);
    assert_eq!(as_int(attribute(semaphore, "kind")), 1);
    assert_eq!(as_int(attribute(semaphore, "maxvalue")), 3);
    assert_eq!(attribute(semaphore, "name"), NONE);
    assert_eq!(
        as_int(attribute(semaphore, "SEM_VALUE_MAX")),
        i64::from(i32::MAX)
    );
    assert_eq!(as_int(method(semaphore, "_get_value", &[])), 2);
    assert_eq!(method(semaphore, "_is_zero", &[]), value::FALSE);
    assert_eq!(as_int(method(semaphore, "_count", &[])), 0);

    assert_eq!(method(semaphore, "acquire", &[value::FALSE]), value::TRUE);
    assert_eq!(as_int(method(semaphore, "_get_value", &[])), 1);
    assert_eq!(as_int(method(semaphore, "_count", &[])), 1);
    assert!(!exc::pending(), "acquire: {}", message());
    assert_eq!(method(semaphore, "release", &[]), NONE);
    assert_eq!(as_int(method(semaphore, "_get_value", &[])), 2);
    assert_eq!(as_int(method(semaphore, "_count", &[])), 0);

    // Releasing at the bound reports CPython's exact ValueError.
    let bounded = call_value(
        class,
        &[
            int(1),
            int(2),
            int(2),
            string(&unique("bounded")),
            value::TRUE,
        ],
    );
    assert!(!exc::pending(), "bounded SemLock(): {}", message());
    let outcome = method(bounded, "release", &[]);
    assert_eq!(outcome, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::VALUE_ERROR));
    assert_eq!(message(), "semaphore or lock released too many times");
    exc::clear();
    unlink(&name);
}

#[cfg(unix)]
#[test]
fn semlock_recursive_owner_checks_match_cpython() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "/hydro-semlock-rec-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    exc::init();
    let class = get("_multiprocessing", "SemLock");
    let recursive = call_value(
        class,
        &[int(0), int(1), int(1), string(&name), value::TRUE],
    );
    assert!(!exc::pending(), "recursive SemLock(): {}", message());
    assert_eq!(method(recursive, "acquire", &[]), value::TRUE);
    assert_eq!(method(recursive, "acquire", &[]), value::TRUE);
    assert_eq!(method(recursive, "_is_mine", &[]), value::TRUE);
    assert_eq!(as_int(method(recursive, "_count", &[])), 2);
    assert_eq!(method(recursive, "release", &[]), NONE);
    assert_eq!(as_int(method(recursive, "_count", &[])), 1);
    assert_eq!(method(recursive, "release", &[]), NONE);
    assert_eq!(as_int(method(recursive, "_count", &[])), 0);
    let outcome = method(recursive, "release", &[]);
    assert_eq!(outcome, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::ASSERTION_ERROR));
    assert_eq!(
        message(),
        "attempt to release recursive lock not owned by thread"
    );
    exc::clear();
}

#[cfg(unix)]
#[test]
fn semlock_timeout_and_duplicate_name_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fn unique(tag: &str) -> String {
        format!(
            "/hydro-semlock-{}-{tag}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }
    fn unlink(name: &str) {
        let Ok(path) = std::ffi::CString::new(name) else {
            return;
        };
        // SAFETY: `path` is a valid NUL-terminated C string.
        unsafe {
            libc::sem_unlink(path.as_ptr());
        }
    }

    exc::init();
    let class = get("_multiprocessing", "SemLock");
    let empty = call_value(
        class,
        &[
            int(1),
            int(0),
            int(1),
            string(&unique("empty")),
            value::TRUE,
        ],
    );
    assert!(!exc::pending(), "empty SemLock(): {}", message());
    assert_eq!(
        method(empty, "acquire", &[value::TRUE, int(0)]),
        value::FALSE
    );
    assert!(!exc::pending(), "timed acquire: {}", message());
    assert_eq!(method(empty, "acquire", &[value::FALSE]), value::FALSE);
    assert!(!exc::pending());

    let name = unique("dup");
    let held = call_value(
        class,
        &[int(1), int(1), int(1), string(&name), value::FALSE],
    );
    assert!(!exc::pending(), "named SemLock(): {}", message());
    assert_eq!(
        value::as_str(attribute(held, "name")),
        Some(name.as_str())
    );
    let duplicate = call_value(
        class,
        &[int(1), int(1), int(1), string(&name), value::TRUE],
    );
    assert_eq!(duplicate, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::FILE_EXISTS_ERROR));
    assert!(message().starts_with("[Errno 17]"), "{}", message());
    exc::clear();

    // `_multiprocessing.sem_unlink` removes the name and then reports the
    // missing entry as `FileNotFoundError`.
    assert_eq!(
        call("_multiprocessing", "sem_unlink", &[string(&name)]),
        NONE
    );
    assert!(!exc::pending(), "sem_unlink: {}", message());
    let missing = call("_multiprocessing", "sem_unlink", &[string(&name)]);
    assert_eq!(missing, NONE);
    assert_eq!(exc::pending_tag(), i64::from(exc::FILE_NOT_FOUND_ERROR));
    assert!(message().starts_with("[Errno 2]"), "{}", message());
    exc::clear();
    unlink(&name);
}

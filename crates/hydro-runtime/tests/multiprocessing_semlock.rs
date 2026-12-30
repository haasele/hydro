//! Integration tests for the native `_multiprocessing.SemLock` surface.
//!
//! The runtime is a process-global, so the tests in this binary serialise on
//! `TEST_LOCK` and every body starts from `hydro_runtime_init`. Blocking
//! paths run under a watchdog; the semaphore timeouts in the tests also make a
//! broken implementation fail bounded instead of hanging the harness.
//!
//! POSIX semaphores are identified by a process-unique name. Each name has a
//! drop guard that removes it with `_multiprocessing.sem_unlink`, so a failing
//! assertion never leaves state behind for another test.
// Test helpers call the runtime C ABI directly.
#![allow(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hydro_runtime::abi::*;

// Exception tags, fixed by the runtime's exception table.
const VALUE_ERROR: i64 = 0;
const ASSERTION_ERROR: i64 = 14;
const FILE_NOT_FOUND_ERROR: i64 = 15;
const FILE_EXISTS_ERROR: i64 = 61;

// `operator.eq` / `operator.is` opcodes used by `hydro_binop`.
const OP_EQ: u32 = 7;

/// Serialises the tests in this binary: the runtime is a process-global.
static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Upper bound for one test body; a blocking acquire that ignores its timeout
/// fails here instead of hanging the harness.
const WATCHDOG: Duration = Duration::from_secs(10);

static NAME_COUNTER: AtomicU64 = AtomicU64::new(0);

fn guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs `body` under the test lock with a deadlock watchdog.
fn run<F: FnOnce() + Send + 'static>(name: &str, body: F) {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .name(format!("test-{name}"))
        .spawn(move || {
            let _guard = guard();
            body();
            let _ = tx.send(());
        })
        .expect("watchdog thread");
    match rx.recv_timeout(WATCHDOG) {
        Ok(()) => handle.join().expect("test body panicked"),
        Err(RecvTimeoutError::Disconnected) => {
            // The body panicked (its sender was dropped) or aborted.
            handle.join().expect("test body panicked");
        }
        Err(RecvTimeoutError::Timeout) => {
            panic!("test '{name}' timed out: blocking operation deadlocked")
        }
    }
}

fn int(n: i64) -> i64 {
    n << 3
}

fn decode(value: i64) -> i64 {
    hydro_to_int(value) >> 3
}

fn text(value: &str) -> i64 {
    hydro_str_new(value.as_ptr(), value.len())
}

fn list(items: &[i64]) -> i64 {
    hydro_list_new(items.len(), items.as_ptr())
}

fn argv(args: &[i64]) -> *const i64 {
    if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    }
}

fn module(module: &str, function: &str, args: &[i64]) -> i64 {
    hydro_module_call(
        module.as_ptr(),
        module.len(),
        function.as_ptr(),
        function.len(),
        args.len(),
        argv(args),
    )
}

fn module_get(module: &str, name: &str) -> i64 {
    hydro_module_get(module.as_ptr(), module.len(), name.as_ptr(), name.len())
}

fn call(function: i64, args: &[i64]) -> i64 {
    hydro_call(function, args.len(), argv(args))
}

fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    hydro_method(obj, name.as_ptr(), name.len(), args.len(), argv(args))
}

fn method_kw(obj: i64, name: &str, args: &[i64], kwargs: &[(&str, i64)]) -> i64 {
    let mut pairs = Vec::with_capacity(kwargs.len() * 2);
    for (key, value) in kwargs {
        pairs.push(text(key));
        pairs.push(*value);
    }
    hydro_method_kw(
        obj,
        name.as_ptr(),
        name.len(),
        args.len(),
        argv(args),
        kwargs.len(),
        argv(&pairs),
    )
}

fn getattr(obj: i64, name: &str) -> i64 {
    hydro_getattr(obj, name.as_ptr(), name.len())
}

fn function(wrapper: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    hydro_function_new(wrapper as *const u8, arity, name.as_ptr(), name.len(), 0)
}

fn same(a: i64, b: i64) -> bool {
    hydro_binop(OP_EQ, a, b) == hydro_true()
}

fn assert_no_error() {
    if hydro_exc_pending() != 0 {
        let tag = hydro_exc_tag();
        hydro_exc_clear();
        panic!("unexpected pending exception (tag {tag})");
    }
}

fn assert_int(actual: i64, expected: i64) {
    assert_no_error();
    assert_eq!(decode(actual), expected, "integer mismatch");
}

fn assert_str(actual: i64, expected: &str) {
    assert_no_error();
    assert!(
        same(actual, text(expected)),
        "string mismatch, expected {expected:?}"
    );
}

fn assert_bool(actual: i64, expected: bool) {
    assert_no_error();
    assert_eq!(
        actual,
        if expected {
            hydro_true()
        } else {
            hydro_false()
        }
    );
}

fn expect_error(tag: i64, expected_message: &str) {
    assert_eq!(hydro_exc_pending(), 1, "expected a pending exception");
    assert_eq!(hydro_exc_tag(), tag, "wrong exception tag");
    let message = hydro_to_str(hydro_exc_value());
    let matches = same(message, text(expected_message));
    hydro_exc_clear();
    assert!(
        matches,
        "exception message mismatch, expected {expected_message:?}"
    );
}

/// Checks the errno-derived class plus CPython's `[Errno N] ...` rendering.
fn expect_errno_error(tag: i64, errno: i64) {
    assert_eq!(hydro_exc_pending(), 1, "expected a pending exception");
    assert_eq!(hydro_exc_tag(), tag, "wrong exception tag");
    let message = hydro_to_str(hydro_exc_value());
    let prefix = format!("[Errno {errno}]");
    let starts = method(message, "startswith", &[text(&prefix)]);
    let rendered = starts == hydro_true();
    hydro_exc_clear();
    assert!(rendered, "exception message must start with {prefix:?}");
}

/// A process-unique POSIX semaphore name with best-effort unlink cleanup.
struct SemName {
    name: String,
    armed: bool,
}

impl SemName {
    fn new(tag: &str) -> SemName {
        let id = NAME_COUNTER.fetch_add(1, Ordering::Relaxed);
        SemName {
            name: format!("/hydro_semlock_{}_{}_{}", std::process::id(), tag, id),
            armed: true,
        }
    }

    fn as_str(&self) -> &str {
        &self.name
    }

    /// Unlinks the name and asserts success, disarming the drop guard.
    fn unlink_ok(&mut self) {
        let result = module("_multiprocessing", "sem_unlink", &[text(self.as_str())]);
        if result == hydro_none() && hydro_exc_pending() == 0 {
            self.armed = false;
        }
        assert_no_error();
        assert_eq!(result, hydro_none(), "sem_unlink returned a value");
    }
}

impl Drop for SemName {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Best effort: never panic during unwinding and never leave an error
        // pending for a later test.
        let _ = module("_multiprocessing", "sem_unlink", &[text(self.as_str())]);
        if hydro_exc_pending() != 0 {
            hydro_exc_clear();
        }
        self.armed = false;
    }
}

fn semlock_class() -> i64 {
    let class = module_get("_multiprocessing", "SemLock");
    assert_no_error();
    assert_ne!(class, hydro_none(), "SemLock is not exported");
    class
}

fn construct_semlock(
    class: i64,
    kind: i64,
    value: i64,
    maxvalue: i64,
    name: &str,
    unlink: bool,
) -> i64 {
    let args = [
        int(kind),
        int(value),
        int(maxvalue),
        text(name),
        if unlink { hydro_true() } else { hydro_false() },
    ];
    call(class, &args)
}

fn new_semlock(class: i64, kind: i64, value: i64, maxvalue: i64, name: &str, unlink: bool) -> i64 {
    let obj = construct_semlock(class, kind, value, maxvalue, name, unlink);
    assert_no_error();
    assert_ne!(obj, hydro_none(), "SemLock(...) returned None");
    obj
}

fn start_thread(worker: extern "C" fn(*const i64) -> i64, arity: usize, args: &[i64]) -> i64 {
    let worker = function(worker, arity, "semlock_worker");
    assert_no_error();
    let args = list(args);
    assert_no_error();
    let handle = module("_thread", "start_new_thread", &[worker, args]);
    assert_no_error();
    handle
}

fn join_thread(handle: i64) {
    let result = module("_thread", "join", &[handle]);
    assert_eq!(result, hydro_none(), "_thread.join returned a value");
    assert_no_error();
}

fn sleep(seconds: f64) {
    let result = module("time", "sleep", &[hydro_float_new(seconds)]);
    assert_eq!(result, hydro_none(), "time.sleep returned a value");
    assert_no_error();
}

/// Worker result slots: `[acquired, pending, tag]`.
fn worker_result(out: i64) -> (i64, i64, i64) {
    let acquired = hydro_subscript(out, int(0));
    let pending = decode(hydro_subscript(out, int(1)));
    let tag = decode(hydro_subscript(out, int(2)));
    assert_no_error();
    (acquired, pending, tag)
}

/// Blocks on a semaphore for up to five seconds and records the result.
extern "C" fn acquire_blocking_worker(argv: *const i64) -> i64 {
    // SAFETY: `_thread.start_new_thread` passes exactly two arguments.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    let acquired = method(args[0], "acquire", &[hydro_true(), hydro_float_new(5.0)]);
    let pending = hydro_exc_pending();
    let tag = if pending != 0 { hydro_exc_tag() } else { 0 };
    hydro_subscript_set(args[1], int(0), acquired);
    hydro_subscript_set(args[1], int(1), int(pending));
    hydro_subscript_set(args[1], int(2), int(tag));
    if pending != 0 {
        hydro_exc_clear();
    }
    hydro_none()
}

/// Waits 50 ms on a semaphore held by another thread.
extern "C" fn acquire_timeout_worker(argv: *const i64) -> i64 {
    // SAFETY: `_thread.start_new_thread` passes exactly two arguments.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    let acquired = method(args[0], "acquire", &[hydro_true(), hydro_float_new(0.05)]);
    let pending = hydro_exc_pending();
    let tag = if pending != 0 { hydro_exc_tag() } else { 0 };
    hydro_subscript_set(args[1], int(0), acquired);
    hydro_subscript_set(args[1], int(1), int(pending));
    hydro_subscript_set(args[1], int(2), int(tag));
    if pending != 0 {
        hydro_exc_clear();
    }
    hydro_none()
}

// -------------------------------------------------------------------------
// Semaphore count/value and over-release
// -------------------------------------------------------------------------

#[test]
fn semaphore_count_value_and_over_release() {
    run("semaphore-count-value", || {
        hydro_runtime_init();
        let class = semlock_class();
        let mut name = SemName::new("count");
        let lock = new_semlock(class, 1, 2, 3, name.as_str(), false);

        assert_int(getattr(lock, "kind"), 1);
        assert_int(getattr(lock, "maxvalue"), 3);
        assert_str(getattr(lock, "name"), name.as_str());
        let handle = getattr(lock, "handle");
        assert_no_error();
        assert_ne!(handle, hydro_none(), "handle must be an int");
        assert_ne!(decode(handle), 0, "handle must be nonzero");
        assert_int(method(lock, "_get_value", &[]), 2);

        assert_bool(method(lock, "acquire", &[hydro_false()]), true);
        assert_bool(method(lock, "acquire", &[hydro_false()]), true);
        assert_int(method(lock, "_count", &[]), 2);
        assert_bool(method(lock, "_is_mine", &[]), true);
        assert_int(method(lock, "_get_value", &[]), 0);
        assert_bool(method(lock, "_is_zero", &[]), true);

        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_get_value", &[]), 1);
        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_get_value", &[]), 2);

        // A release may bring the value up to `maxvalue`; releasing again at
        // the limit is CPython's over-release error.
        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_get_value", &[]), 3);
        assert_eq!(method(lock, "release", &[]), hydro_none());
        expect_error(VALUE_ERROR, "semaphore or lock released too many times");
        name.unlink_ok();

        // `unlink=True` removes the name at creation, so the object reports
        // `name is None` and the same name can immediately be created again.
        let mut unlinked = SemName::new("unlink-now");
        let first = new_semlock(class, 1, 1, 1, unlinked.as_str(), true);
        assert_eq!(getattr(first, "name"), hydro_none());
        assert_no_error();
        let second = new_semlock(class, 1, 1, 1, unlinked.as_str(), false);
        assert_str(getattr(second, "name"), unlinked.as_str());
        assert_ne!(second, hydro_none());

        unlinked.unlink_ok();
        let missing = module("_multiprocessing", "sem_unlink", &[text(unlinked.as_str())]);
        assert_eq!(missing, hydro_none());
        expect_errno_error(FILE_NOT_FOUND_ERROR, 2);
    });
}

// -------------------------------------------------------------------------
// Duplicate names
// -------------------------------------------------------------------------

#[test]
fn duplicate_name_raises_file_exists() {
    run("duplicate-name", || {
        hydro_runtime_init();
        let class = semlock_class();
        let mut name = SemName::new("duplicate");
        let _first = new_semlock(class, 1, 1, 1, name.as_str(), false);

        let duplicate = construct_semlock(class, 1, 1, 1, name.as_str(), false);
        assert_eq!(duplicate, hydro_none());
        expect_errno_error(FILE_EXISTS_ERROR, 17);

        name.unlink_ok();
    });
}

// -------------------------------------------------------------------------
// Recursive mutex ownership/depth
// -------------------------------------------------------------------------

#[test]
fn recursive_mutex_tracks_owner_and_depth() {
    run("recursive-mutex", || {
        hydro_runtime_init();
        let class = semlock_class();
        let mut name = SemName::new("recursive");
        let lock = new_semlock(class, 0, 1, 1, name.as_str(), false);

        assert_bool(method(lock, "acquire", &[]), true);
        assert_bool(method(lock, "acquire", &[]), true);
        assert_int(method(lock, "_count", &[]), 2);
        assert_bool(method(lock, "_is_mine", &[]), true);
        assert_int(method(lock, "_get_value", &[]), 0);

        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_count", &[]), 1);
        assert_bool(method(lock, "_is_mine", &[]), true);

        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_count", &[]), 0);
        assert_bool(method(lock, "_is_mine", &[]), false);
        assert_int(method(lock, "_get_value", &[]), 1);

        // The owner released every level; a further release is an assertion
        // failure (not a silent no-op).
        assert_eq!(method(lock, "release", &[]), hydro_none());
        expect_error(
            ASSERTION_ERROR,
            "attempt to release recursive lock not owned by thread",
        );

        // `_after_fork` drops the depth (and therefore ownership), while the
        // underlying semaphore value is untouched.
        assert_bool(method(lock, "acquire", &[]), true);
        assert_int(method(lock, "_count", &[]), 1);
        assert_bool(method(lock, "_is_mine", &[]), true);
        assert_eq!(method(lock, "_after_fork", &[]), hydro_none());
        assert_no_error();
        assert_int(method(lock, "_count", &[]), 0);
        assert_bool(method(lock, "_is_mine", &[]), false);
        assert_int(method(lock, "_get_value", &[]), 0);

        name.unlink_ok();
    });
}

// -------------------------------------------------------------------------
// Non-blocking and timed acquire
// -------------------------------------------------------------------------

#[test]
fn acquire_honours_blocking_and_timeout() {
    run("timed-acquire", || {
        hydro_runtime_init();
        let class = semlock_class();
        let mut name = SemName::new("timeout");
        let lock = new_semlock(class, 1, 0, 1, name.as_str(), false);

        assert_bool(method(lock, "acquire", &[hydro_false()]), false);

        let start = Instant::now();
        let acquired = method(lock, "acquire", &[hydro_true(), hydro_float_new(0.02)]);
        let elapsed = start.elapsed();
        assert_bool(acquired, false);
        assert!(
            elapsed < Duration::from_secs(2),
            "timed acquire took {elapsed:?}"
        );

        let acquired = method_kw(lock, "acquire", &[], &[("block", hydro_false())]);
        assert_bool(acquired, false);

        let start = Instant::now();
        let acquired = method_kw(
            lock,
            "acquire",
            &[],
            &[("block", hydro_true()), ("timeout", hydro_float_new(0.01))],
        );
        let elapsed = start.elapsed();
        assert_bool(acquired, false);
        assert!(
            elapsed < Duration::from_secs(2),
            "keyword timed acquire took {elapsed:?}"
        );

        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_bool(
            method(lock, "acquire", &[hydro_true(), hydro_float_new(0.0)]),
            true,
        );
        assert_bool(method(lock, "_is_zero", &[]), true);
        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();

        name.unlink_ok();
    });
}

// -------------------------------------------------------------------------
// Rebuild and class attributes
// -------------------------------------------------------------------------

#[test]
fn rebuild_shares_handle_and_has_independent_state() {
    run("rebuild", || {
        hydro_runtime_init();
        let class = semlock_class();
        assert_int(getattr(class, "SEM_VALUE_MAX"), i64::from(i32::MAX));

        let mut name = SemName::new("rebuild");
        let lock = new_semlock(class, 1, 1, 2, name.as_str(), false);
        assert_int(getattr(lock, "SEM_VALUE_MAX"), i64::from(i32::MAX));

        assert_bool(method(lock, "acquire", &[hydro_false()]), true);
        assert_int(method(lock, "_count", &[]), 1);

        let handle = getattr(lock, "handle");
        let kind = getattr(lock, "kind");
        let maxvalue = getattr(lock, "maxvalue");
        let stored_name = getattr(lock, "name");
        assert_no_error();
        assert_ne!(decode(handle), 0);

        let rebuild = getattr(class, "_rebuild");
        assert_no_error();
        assert_ne!(rebuild, hydro_none(), "SemLock._rebuild is not exported");
        let rebuilt = call(rebuild, &[handle, kind, maxvalue, stored_name]);
        assert_no_error();
        assert_ne!(rebuilt, hydro_none(), "_rebuild returned None");

        assert_int(getattr(rebuilt, "kind"), 1);
        assert_int(getattr(rebuilt, "maxvalue"), 2);
        assert_str(getattr(rebuilt, "name"), name.as_str());
        assert_int(getattr(rebuilt, "SEM_VALUE_MAX"), i64::from(i32::MAX));
        // The new object shares the semaphore but has its own count/owner.
        assert_int(method(rebuilt, "_count", &[]), 0);
        assert_bool(method(rebuilt, "_is_mine", &[]), false);
        assert_int(method(rebuilt, "_get_value", &[]), 0);

        // Releasing the original wakes the shared semaphore; acquiring via the
        // rebuilt object proves the handle is shared.
        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(rebuilt, "_get_value", &[]), 1);
        assert_bool(method(rebuilt, "acquire", &[hydro_false()]), true);
        assert_int(method(rebuilt, "_count", &[]), 1);
        assert_bool(method(rebuilt, "_is_mine", &[]), true);
        assert_int(method(lock, "_count", &[]), 0);
        assert_int(method(rebuilt, "_get_value", &[]), 0);
        assert_eq!(method(rebuilt, "release", &[]), hydro_none());
        assert_no_error();

        // CPython's rebuild does not validate `kind`; an inert handle (0) is
        // accepted and the object carries the supplied fields.
        let inert = call(rebuild, &[int(0), int(99), int(1), hydro_none()]);
        assert_no_error();
        assert_ne!(inert, hydro_none(), "_rebuild of an inert handle failed");
        assert_int(getattr(inert, "handle"), 0);
        assert_int(getattr(inert, "kind"), 99);
        assert_int(getattr(inert, "maxvalue"), 1);
        assert_eq!(getattr(inert, "name"), hydro_none());
        assert_no_error();

        name.unlink_ok();
    });
}

// -------------------------------------------------------------------------
// Cross-thread blocking acquire and timed release
// -------------------------------------------------------------------------

#[test]
fn blocking_acquire_wakes_from_another_thread() {
    run("threaded-acquire", || {
        hydro_runtime_init();
        let class = semlock_class();
        let mut name = SemName::new("threaded");
        let lock = new_semlock(class, 1, 0, 1, name.as_str(), false);

        let out = list(&[int(0), int(0), int(0)]);
        let thread = start_thread(acquire_blocking_worker, 2, &[lock, out]);

        // Give the worker time to reach `sem_timedwait`, then wake it. Even if
        // it has not reached it yet, the release leaves the value at one so
        // the acquire must still succeed.
        sleep(0.02);
        assert_eq!(method(lock, "release", &[]), hydro_none());
        assert_no_error();
        join_thread(thread);

        let (acquired, pending, tag) = worker_result(out);
        assert_eq!(pending, 0, "blocked acquire raised exception tag {tag}");
        assert_eq!(acquired, hydro_true(), "other thread did not acquire");
        assert_int(method(lock, "_get_value", &[]), 0);
        assert_bool(method(lock, "_is_zero", &[]), true);
        name.unlink_ok();

        // A timed acquire in another thread fails while this thread holds the
        // semaphore, and returns after roughly the requested timeout.
        let mut held_name = SemName::new("threaded-timeout");
        let held = new_semlock(class, 1, 1, 1, held_name.as_str(), false);
        assert_bool(method(held, "acquire", &[]), true);

        let out = list(&[int(0), int(0), int(0)]);
        let thread = start_thread(acquire_timeout_worker, 2, &[held, out]);
        let start = Instant::now();
        join_thread(thread);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "timed acquire in another thread took {elapsed:?}"
        );
        let (acquired, pending, tag) = worker_result(out);
        assert_eq!(pending, 0, "timed acquire raised exception tag {tag}");
        assert_eq!(
            acquired,
            hydro_false(),
            "timed acquire unexpectedly succeeded"
        );

        assert_eq!(method(held, "release", &[]), hydro_none());
        assert_no_error();
        assert_int(method(held, "_get_value", &[]), 1);
        held_name.unlink_ok();
    });
}

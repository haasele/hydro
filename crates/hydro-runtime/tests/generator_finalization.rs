//! Regression tests for abandoned generators and their stackful fibers.
//!
//! A generator expression abandoned early by `all()`/`any()`/`next()` keeps a
//! 1 MiB fiber alive until the collector closes it. With a second thread
//! mutating the shared heap, the runtime used to:
//!
//! * scan the *stale* register frame each fiber leaves behind after a switch,
//!   which typically holds the fiber's own handle and made every abandoned
//!   generator immortal (thousands of live stacks, then `RuntimeError: cannot
//!   allocate a generator/coroutine stack`);
//! * let whichever thread drained the finalizer queue resume the generator,
//!   which corrupted the fiber's saved root set (RefCell panics inside the
//!   body, heap corruption, SIGSEGV/SIGABRT).
//!
//! These tests pin the fixed behaviour: stacks stay bounded, generators are
//! closed on the thread that owns their context (running their `finally`
//! blocks), a generator whose owner thread exited is abandoned without being
//! resumed elsewhere, and no finalizer writes `Exception ignored in: ...`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use hydro_runtime::abi::*;
use hydro_runtime::test_support;

/// Serialises the tests: the runtime and its heap are process-global.
static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Set by the spinner thread's body to stop.
static STOP: AtomicBool = AtomicBool::new(false);

/// Number of simulated `finally` blocks that ran after a close.
static FINALLY_RUNS: AtomicU64 = AtomicU64::new(0);

fn guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn int(n: i64) -> i64 {
    hydro_int(n)
}

fn module(name: &str, function: &str, args: &[i64]) -> i64 {
    hydro_module_call(
        name.as_ptr(),
        name.len(),
        function.as_ptr(),
        function.len(),
        args.len(),
        args.as_ptr(),
    )
}

/// Second mutator: allocates a fresh string and parks briefly (well under the
/// 50 ms test budget) so the main thread's collections race a live thread.
extern "C" fn spin(_argv: *const i64) -> i64 {
    let mut n: i64 = 0;
    while !STOP.load(Ordering::Relaxed) {
        n += 1;
        let text = n.to_string();
        let _ = hydro_str_new(text.as_ptr(), text.len());
        std::thread::sleep(Duration::from_millis(1));
    }
    hydro_none()
}

/// Generator body: yields 50 values. When the finalizer injects
/// `GeneratorExit`, `hydro_yield_checked` reports the exceptional path and the
/// body runs its simulated `finally` block before returning.
extern "C" fn gen_body(_argv: *const i64) -> i64 {
    let mut i: i64 = 0;
    while i < 50 {
        let sent = hydro_yield_checked(int(i));
        if sent == 2 || hydro_exc_pending() == 1 {
            FINALLY_RUNS.fetch_add(1, Ordering::Relaxed);
            return hydro_none();
        }
        i += 1;
    }
    hydro_none()
}

/// Body for the "owner exited" test: it never finishes on its own, so the
/// generator is only reclaimed by the abandonment path.
extern "C" fn stays_suspended(_argv: *const i64) -> i64 {
    let mut i: i64 = 0;
    loop {
        let sent = hydro_yield_checked(int(i));
        if sent == 2 || hydro_exc_pending() == 1 {
            FINALLY_RUNS.fetch_add(1, Ordering::Relaxed);
            return hydro_none();
        }
        i += 1;
    }
}

fn start_spinner() -> i64 {
    let function = hydro_function_new(spin as *const u8, 0, b"spin".as_ptr(), b"spin".len(), 0);
    let args = hydro_tuple_new(0, std::ptr::null());
    let id = module("_thread", "start_new_thread", &[function, args]);
    assert_eq!(hydro_exc_pending(), 0, "thread start raised");
    id
}

/// Creates, partially iterates and abandons one generator.
fn abandon_one_generator(entry: extern "C" fn(*const i64) -> i64) {
    let generator = hydro_generator_new(entry as *const u8, 0, std::ptr::null());
    assert_eq!(hydro_exc_pending(), 0, "generator creation raised");
    let iter = hydro_iter_new(generator);
    let mut out = 0i64;
    let mut step = 0;
    while step < 3 {
        if hydro_iter_next(iter, &mut out) == 0 {
            break;
        }
        step += 1;
    }
    assert_eq!(hydro_exc_pending(), 0, "iterating the generator raised");
}

#[test]
fn abandoned_generators_stay_bounded_with_a_second_thread() {
    let _guard = guard();
    // Drive collections by fiber-stack pressure (the fixed trigger) rather
    // than by object count, so every round is meaningful and the test is fast.
    std::env::set_var("HYDRO_GC_THRESHOLD", "1000000");
    std::env::remove_var("HYDRO_GC_PRECISE");
    hydro_runtime_init();
    FINALLY_RUNS.store(0, Ordering::Relaxed);
    let reports_before = test_support::unraisable_reports();

    let spinner = start_spinner();
    let mut peak_bytes = 0u64;
    for round in 0..20000 {
        abandon_one_generator(gen_body);
        if round % 50 == 0 {
            peak_bytes = peak_bytes.max(test_support::fiber_stack_bytes());
            assert!(
                peak_bytes < 512 * 1024 * 1024,
                "live fiber stacks grew to {peak_bytes} bytes at round {round}"
            );
        }
    }
    let _ = hydro_gc_collect();
    assert_eq!(hydro_exc_pending(), 0, "collection raised");

    STOP.store(true, Ordering::Relaxed);
    let _ = module("_thread", "join", &[spinner]);
    assert_eq!(hydro_exc_pending(), 0, "join raised");
    // Finalizing a generator drops its stack in the cycle after the one that
    // found it unreachable, and a loaded machine (CI runners) can leave
    // finalizers queued behind the spinner thread's last cycles: drain until
    // the count settles instead of relying on a single collection.
    for _ in 0..50 {
        let _ = hydro_gc_collect();
        if test_support::fiber_stack_count() <= 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    assert_eq!(
        test_support::unraisable_reports(),
        reports_before,
        "a generator finalizer wrote 'Exception ignored in: ...'"
    );
    assert!(
        FINALLY_RUNS.load(Ordering::Relaxed) > 0,
        "abandoned suspended generators were never closed"
    );
    // The loop's own live locals may conservatively pin the final generator;
    // everything else must be reclaimed (before the fix this grew without
    // bound).
    let stacks = test_support::fiber_stack_count();
    assert!(
        stacks <= 4,
        "abandoned generator stacks leaked: {stacks} still allocated"
    );
    let bytes = test_support::fiber_stack_bytes();
    assert!(
        bytes < 8 * 1024 * 1024,
        "fiber stack storage leaked: {bytes} bytes"
    );
}

#[test]
fn generator_whose_owner_thread_exited_is_reclaimed() {
    let _guard = guard();
    std::env::set_var("HYDRO_GC_THRESHOLD", "1000000");
    std::env::remove_var("HYDRO_GC_PRECISE");
    hydro_runtime_init();
    FINALLY_RUNS.store(0, Ordering::Relaxed);
    let reports_before = test_support::unraisable_reports();
    let baseline = test_support::fiber_stack_count();

    // The only reference to the generator lives on a thread that exits: no
    // live thread owns the fiber's saved context, so the collector must
    // abandon it instead of resuming it elsewhere.
    let function = hydro_function_new(
        {
            extern "C" fn worker(_argv: *const i64) -> i64 {
                abandon_one_generator(stays_suspended);
                hydro_none()
            }
            worker as *const u8
        },
        0,
        b"worker".as_ptr(),
        b"worker".len(),
        0,
    );
    let args = hydro_tuple_new(0, std::ptr::null());
    let id = module("_thread", "start_new_thread", &[function, args]);
    assert_eq!(hydro_exc_pending(), 0, "thread start raised");
    let _ = module("_thread", "join", &[id]);
    assert_eq!(hydro_exc_pending(), 0, "join raised");

    let _ = hydro_gc_collect();
    let _ = hydro_gc_collect();
    assert_eq!(hydro_exc_pending(), 0, "collection raised");
    assert_eq!(
        test_support::unraisable_reports(),
        reports_before,
        "abandoning an ownerless generator reported an unraisable exception"
    );
    let stacks = test_support::fiber_stack_count();
    assert!(
        stacks <= baseline + 1,
        "ownerless generator stack leaked: baseline {baseline}, now {stacks}"
    );
    // The abandoned generator's body must not have run on another thread.
    assert_eq!(
        FINALLY_RUNS.load(Ordering::Relaxed),
        0,
        "a foreign thread resumed a generator whose owner exited"
    );
}

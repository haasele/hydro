#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn threading_local_is_an_empty_base_class() {
    exc::init();
    let class = get("threading", "local");
    assert_eq!(value::class_display_name(class), Some("local"));
    assert!(value::as_class(class).is_some());
    assert!(stdlib::constant("threading", "local").is_some());
    assert!(!exc::pending());
}

#[test]
fn threading_stack_size_sets_and_restores() {
    exc::init();
    let original = as_int(call("threading", "stack_size", &[]));
    // A valid size returns the previous one and becomes the new setting.
    assert_eq!(
        as_int(call("threading", "stack_size", &[int(1024 * 1024)])),
        original
    );
    assert_eq!(as_int(call("threading", "stack_size", &[])), 1024 * 1024);
    // Restore the previous value; the setting is process-wide.
    assert_eq!(
        as_int(call("threading", "stack_size", &[int(original)])),
        1024 * 1024
    );
    assert_eq!(as_int(call("threading", "stack_size", &[])), original);

    // Below 32 KiB is rejected and leaves the setting untouched.
    exc::init();
    assert_eq!(call("threading", "stack_size", &[int(1024)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(as_int(call("threading", "stack_size", &[])), original);
}

#[test]
fn thread_rlock_and_thread_object_registry() {
    exc::init();
    assert!(value::as_lock(call("_thread", "RLock", &[])).is_some());
    assert!(value::as_lock(call("threading", "RLock", &[])).is_some());

    let current = call("threading", "current_thread", &[]);
    assert!(value::as_thread(current).is_some());
    assert_eq!(call("threading", "current_thread", &[]), current);
    let main = call("threading", "main_thread", &[]);
    assert_eq!(main, current);
    let state = value::as_thread(main).expect("main Thread");
    assert_eq!(state.name, "MainThread");
    assert_eq!(
        state.id.load(Ordering::Acquire),
        as_int(call("threading", "get_ident", &[]))
    );
}

#[test]
fn threading_enumerate_and_active_describe_live_threads() {
    exc::init();
    let current = call("threading", "current_thread", &[]);
    let list = call("threading", "enumerate", &[]);
    let threads = value::as_list(list).expect("enumerate returns a list");
    assert!(threads.contains(&current));
    assert_eq!(threads.first().copied(), Some(current));

    // `_active` maps every live ident to the same identity-stable object.
    let active = get("threading", "_active");
    let entries = value::as_dict(active).expect("_active is a dict");
    let ident = as_int(call("threading", "get_ident", &[]));
    assert!(entries
        .iter()
        .any(|(key, thread)| as_int(*key) == ident && *thread == current));
}

#[test]
fn threading_barrier_trips_times_out_resets_and_aborts() {
    fn invoke(obj: i64, method: &str, args: &[i64]) -> i64 {
        let argv = if args.is_empty() {
            std::ptr::null()
        } else {
            args.as_ptr()
        };
        crate::core::methods::call(obj, method.as_ptr(), method.len(), args.len(), argv)
    }

    fn attribute(obj: i64, name: &str) -> i64 {
        crate::core::methods::getattr(obj, name.as_ptr(), name.len())
    }

    static ACTION_CALLS: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn action(_argv: *const i64) -> i64 {
        ACTION_CALLS.fetch_add(1, Ordering::SeqCst);
        NONE
    }

    exc::init();
    // `threading.Barrier` is the cached class; a module call constructs an
    // instance through the class and runs the native `__init__`.
    let class = get("threading", "Barrier");
    assert!(value::as_class(class).is_some(), "Barrier must be a class");
    let action = value::function_new(action as *const () as usize, 0, "action".to_string());
    let barrier = call("threading", "Barrier", &[int(1), action]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(value::type_class(barrier), class);
    assert_eq!(as_int(attribute(barrier, "parties")), 1);
    assert_eq!(as_int(attribute(barrier, "n_waiting")), 0);
    assert_eq!(attribute(barrier, "broken"), FALSE);

    // A one-party barrier trips immediately: index 0, action first.
    assert_eq!(as_int(invoke(barrier, "wait", &[])), 0);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(ACTION_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(as_int(attribute(barrier, "n_waiting")), 0);
    assert_eq!(attribute(barrier, "broken"), FALSE);

    // A lone waiter of a two-party barrier times out, breaks the barrier
    // and raises `BrokenBarrierError` (a `RuntimeError` subclass).
    let barrier = call("threading", "Barrier", &[int(2), NONE, NONE]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(as_int(attribute(barrier, "parties")), 2);
    invoke(barrier, "wait", &[value::float_new(0.02)]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
    assert_eq!(
        value::type_class(exc::pending_value()),
        get("threading", "BrokenBarrierError")
    );
    exc::clear();
    assert_eq!(as_int(attribute(barrier, "n_waiting")), 0);
    assert_eq!(attribute(barrier, "broken"), TRUE);

    // `reset` returns the broken barrier to the initial state.
    assert_eq!(invoke(barrier, "reset", &[]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(attribute(barrier, "broken"), FALSE);

    // `abort` breaks it and every later wait fails immediately.
    assert_eq!(invoke(barrier, "abort", &[]), NONE);
    assert_eq!(attribute(barrier, "broken"), TRUE);
    invoke(barrier, "wait", &[]);
    assert!(exc::pending());
    assert_eq!(
        value::type_class(exc::pending_value()),
        get("threading", "BrokenBarrierError")
    );
    exc::clear();

    // The spec exposes every native member the class binds.
    for name in [
        "Barrier",
        "BrokenBarrierError",
        "_barrier_init",
        "_barrier_wait",
        "_barrier_reset",
        "_barrier_abort",
        "_barrier_parties",
        "_barrier_n_waiting",
        "_barrier_broken",
    ] {
        let exposed = if stdlib::function("threading", name).is_some() {
            true
        } else {
            stdlib::constant("threading", name).is_some()
        };
        assert!(exposed, "{name} missing from the threading spec");
    }
}

#[test]
fn semaphores_count_and_validate_releases() {
    let sem = call("threading", "Semaphore", &[int(2)]);
    assert!(value::as_instance(sem).is_some());
    assert_eq!(method(sem, "acquire", &[]), TRUE);
    assert_eq!(method(sem, "acquire", &[]), TRUE);
    assert_eq!(method(sem, "acquire", &[FALSE]), FALSE);
    assert_eq!(as_int(attribute(sem, "_value")), 0);
    assert_eq!(method(sem, "release", &[]), NONE);
    assert_eq!(as_int(attribute(sem, "_value")), 1);

    // Context-manager protocol: enter acquires, exit releases.
    assert_eq!(method(sem, "__enter__", &[]), TRUE);
    assert_eq!(as_int(attribute(sem, "_value")), 0);
    assert_eq!(method(sem, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert_eq!(as_int(attribute(sem, "_value")), 1);

    // A timeout is rejected when the acquire is non-blocking.
    assert_eq!(
        method(sem, "acquire", &[FALSE, value::float_new(1.0)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    // The initial value must be non-negative, and keyword construction
    // binds `value`.
    assert_eq!(call("threading", "Semaphore", &[int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    let keyword = call_kw("threading", "Semaphore", &[], &[("value", int(3))]);
    assert_eq!(as_int(attribute(keyword, "_value")), 3);

    // A bounded semaphore refuses releases past its initial value.
    let bounded = call("threading", "BoundedSemaphore", &[int(1)]);
    assert_eq!(as_int(attribute(bounded, "_value")), 1);
    assert_eq!(as_int(attribute(bounded, "_initial_value")), 1);
    assert_eq!(method(bounded, "release", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "Semaphore released too many times");
    exc::clear();
    assert_eq!(method(bounded, "acquire", &[]), TRUE);
    assert_eq!(method(bounded, "release", &[int(1)]), NONE);
    assert_eq!(as_int(attribute(bounded, "_value")), 1);
    assert_eq!(method(bounded, "release", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    // `type()`/repr keep the class identity and the live counter.
    let repr = value::repr(sem);
    assert!(repr.starts_with("<threading.Semaphore at "), "{repr}");
    assert!(repr.ends_with("value=1>"), "{repr}");
}

#[test]
fn thread_construction_supports_kwargs_and_hooks() {
    // `Thread()` with no target is valid; its default `run` does nothing.
    let thread = call("threading", "Thread", &[]);
    assert!(value::as_instance(thread).is_some());

    // `kwargs` binds and is stored for the default `run` to forward.
    let kwargs = value::dict_new(vec![(string("x"), int(1))]);
    let keyword_thread = call_kw("threading", "Thread", &[], &[("kwargs", kwargs)]);
    assert!(value::as_instance(keyword_thread).is_some());
    assert_eq!(
        call_kw("threading", "Thread", &[], &[("kwargs", int(1))]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    // The introspection/hook surface exists and is callable.
    assert!(value::as_list(get("threading", "_dangling")).is_some());
    assert!(value::as_function(get("threading", "excepthook")).is_some());
    assert!(value::as_function(get("threading", "__excepthook__")).is_some());
    assert_eq!(
        call(
            "threading",
            "excepthook",
            &[value::tuple_new(vec![NONE, NONE, NONE])]
        ),
        NONE
    );
}

#[test]
fn thread_class_exposes_and_runs_the_lifecycle() {
    exc::init();
    // `threading.Thread` is a class value, so the methods are real attributes.
    let class = get("threading", "Thread");
    assert!(value::as_class(class).is_some());
    for name in ["start", "join", "is_alive", "run"] {
        assert_eq!(
            crate::core::methods::hasattr(class, name.as_ptr(), name.len()),
            TRUE,
            "threading.Thread.{name}"
        );
    }

    // A target-less thread is constructible; it has not started yet.
    let thread = call("threading", "Thread", &[]);
    assert!(value::as_instance(thread).is_some());
    assert_eq!(method(thread, "is_alive", &[]), FALSE);
    assert_eq!(attribute(thread, "ident"), NONE);
    assert_eq!(attribute(thread, "native_id"), NONE);
    assert_eq!(attribute(thread, "daemon"), FALSE);
    assert!(value::as_str(attribute(thread, "name")).is_some());

    // Joining before start is an error.
    assert_eq!(method(thread, "join", &[]), NONE);
    assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
    exc::clear();

    // The real native thread runs `_thread_noop` and joins cleanly.
    let target = get("threading", "_thread_noop");
    let thread = call("threading", "Thread", &[target]);
    assert_eq!(method(thread, "start", &[]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(method(thread, "join", &[]), NONE);
    assert_eq!(method(thread, "is_alive", &[]), FALSE);
    assert!(value::as_integer(attribute(thread, "ident")).is_some());
    assert!(value::as_integer(attribute(thread, "native_id")).is_some());

    // Starting twice is rejected.
    assert_eq!(method(thread, "start", &[]), NONE);
    assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
    assert_eq!(message(), "threads can only be started once");
    exc::clear();
}

#[test]
fn threading_timer_runs_the_target_after_the_interval_and_cancels() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static RAN: AtomicBool = AtomicBool::new(false);
    extern "C" fn mark(_argv: *const i64) -> i64 {
        RAN.store(true, Ordering::SeqCst);
        NONE
    }

    exc::init();
    let target = value::function_new(mark as *const () as usize, 0, "mark".to_string());
    let timer = call("threading", "Timer", &[value::float_new(0.01), target]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(method(timer, "start", &[]), NONE);
    assert_eq!(method(timer, "join", &[]), NONE);
    assert!(
        RAN.load(Ordering::SeqCst),
        "Timer.run must call the target after the interval"
    );

    // A cancelled timer still starts a thread, but its body returns as soon
    // as the finished event is set instead of calling the target.
    RAN.store(false, Ordering::SeqCst);
    let cancelled = call("threading", "Timer", &[value::float_new(30.0), target]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(method(cancelled, "cancel", &[]), NONE);
    assert_eq!(method(cancelled, "start", &[]), NONE);
    assert_eq!(method(cancelled, "join", &[]), NONE);
    assert!(!RAN.load(Ordering::SeqCst), "cancel must suppress the call");
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn number(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("integer result")
}

#[test]
fn constant_table_matches_linux() {
    exc::init();
    assert_eq!(number(constant("SIGINT")), 2);
    assert_eq!(number(constant("SIGKILL")), 9);
    assert_eq!(number(constant("SIGIOT")), number(constant("SIGABRT")));
    assert_eq!(number(constant("SIGCLD")), number(constant("SIGCHLD")));
    assert_eq!(number(constant("SIGPOLL")), number(constant("SIGIO")));
    assert_eq!(number(constant("SIG_DFL")), 0);
    assert_eq!(number(constant("SIG_IGN")), 1);
    assert_eq!(number(constant("SIG_BLOCK")), 0);
    assert_eq!(number(constant("SIG_UNBLOCK")), 1);
    assert_eq!(number(constant("SIG_SETMASK")), 2);
    assert_eq!(number(constant("ITIMER_REAL")), 0);
    assert_eq!(number(constant("ITIMER_VIRTUAL")), 1);
    assert_eq!(number(constant("ITIMER_PROF")), 2);
    let max = number(constant("SIGRTMAX"));
    let min = number(constant("SIGRTMIN"));
    assert!(min <= max);
    assert_eq!(number(constant("NSIG")), max + 1);
    assert!(!exc::pending());

    let signals = call("valid_signals", &[]);
    assert!(!exc::pending());
    let items = value::as_set(signals).expect("set result");
    // CPython builds the set from `sigfillset(3)`: `SIGKILL` and `SIGSTOP`
    // are valid signals and are included.
    assert!(items.contains(&int(9)));
    assert!(items.contains(&int(19)));
    assert!(items.contains(&int(1)));
    assert_eq!(items.len() as i64, max - 2);
}

#[test]
fn strsignal_and_signal_number_validation() {
    exc::init();
    let text = call("strsignal", &[int(2)]);
    assert!(!exc::pending());
    assert!(!value::as_str(text).expect("str result").is_empty());

    call("strsignal", &[int(0)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("strsignal", &[value::str_alloc("x".to_string())]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("getsignal", &[int(0)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("getsignal", &[int(i64::from(nsig()))]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("signal", &[int(0), int(SIG_DFL)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
}

#[test]
fn handler_table_round_trips_and_raise_dispatches() {
    exc::init();
    let signal = 28; // SIGWINCH: harmless and unused by the runtime.

    assert_eq!(number(call("getsignal", &[int(signal)])), SIG_DFL);
    assert_eq!(
        number(call("signal", &[int(signal), int(SIG_IGN)])),
        SIG_DFL
    );
    assert_eq!(number(call("getsignal", &[int(signal)])), SIG_IGN);

    let callback = value::builtin_function_new(hydro_ir::Builtin::Len);
    assert_eq!(number(call("signal", &[int(signal), callback])), SIG_IGN);
    assert_eq!(call("getsignal", &[int(signal)]), callback);

    // `len` is called with two arguments, so dispatch leaves a TypeError:
    // proof that the registered callback ran synchronously.
    assert_eq!(call("raise_signal", &[int(signal)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(call("signal", &[int(signal), int(SIG_DFL)]), callback);
    assert_eq!(number(call("getsignal", &[int(signal)])), SIG_DFL);

    // SIGKILL cannot be caught: the kernel rejects the disposition and the
    // table is left untouched.
    call("signal", &[int(9), int(SIG_IGN)]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();
    assert_eq!(number(call("getsignal", &[int(9)])), SIG_DFL);
}

#[test]
fn bad_handlers_and_arity_are_rejected() {
    exc::init();
    call("signal", &[int(1), int(2)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("signal", &[int(1), value::bool_value(true)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("signal", &[int(1)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("getsignal", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("pause", &[int(1)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("valid_signals", &[int(1)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
}

#[test]
fn masks_timers_alarm_and_default_handler() {
    exc::init();

    let previous = call(
        "pthread_sigmask",
        &[int(i64::from(SIG_BLOCK)), value::list_new(Vec::new())],
    );
    assert!(!exc::pending());
    assert!(value::as_set(previous).is_some());

    call("pthread_sigmask", &[int(99), value::list_new(Vec::new())]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();
    call(
        "pthread_sigmask",
        &[int(i64::from(SIG_BLOCK)), value::list_new(vec![int(0)])],
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    // SIGWINCH is harmless (its default action is to ignore the signal).
    call(
        "pthread_sigmask",
        &[int(i64::from(SIG_BLOCK)), value::list_new(vec![int(28)])],
    );
    assert!(!exc::pending());
    call(
        "pthread_sigmask",
        &[int(i64::from(SIG_UNBLOCK)), value::list_new(vec![int(28)])],
    );
    assert!(!exc::pending());

    // An explicit zero interval is accepted and disables the timer.
    call("setitimer", &[int(i64::from(ITIMER_REAL)), int(0), int(0)]);
    assert!(!exc::pending());
    call(
        "setitimer",
        &[
            int(i64::from(ITIMER_REAL)),
            value::str_alloc("x".to_string()),
        ],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("setitimer", &[int(99), int(0)]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();

    call("getitimer", &[int(-1)]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();
    let timer = call("getitimer", &[int(i64::from(ITIMER_REAL))]);
    assert!(!exc::pending());
    assert_eq!(value::as_tuple(timer).map(|items| items.len()), Some(2));

    assert!(number(call("alarm", &[int(0)])) >= 0);
    assert_eq!(call("raise_signal", &[int(0)]), NONE);
    assert!(!exc::pending());
    call("raise_signal", &[int(65)]);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    exc::clear();

    call("default_int_handler", &[int(2), NONE]);
    assert_eq!(exc::pending_tag(), KEYBOARD_INTERRUPT as i64);
}

#[test]
fn sigpending_reports_the_thread_pending_set() {
    exc::init();
    let usr1 = i64::from(libc::SIGUSR1);

    // A quiet test thread has nothing pending; the result is a real set,
    // not a list (the `signal` module converts its members to `Signals`).
    let pending = call("sigpending", &[]);
    assert!(!exc::pending());
    let items = value::as_set(pending).expect("set result");
    assert!(!items.contains(&int(usr1)));

    // Block SIGUSR1 in this thread and post it to this thread only, so no
    // other test thread can be terminated by its default action.
    let previous = call(
        "pthread_sigmask",
        &[int(i64::from(SIG_BLOCK)), value::list_new(vec![int(usr1)])],
    );
    assert!(!exc::pending());
    let restore: Vec<i64> = value::as_set(previous).expect("set result").to_vec();
    // SAFETY: `pthread_self` names the calling thread and the signal is
    // blocked, so the default action cannot run.
    let result = unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGUSR1) };
    assert_eq!(result, 0);

    let pending = call("sigpending", &[]);
    assert!(!exc::pending());
    let items = value::as_set(pending).expect("set result");
    assert!(items.contains(&int(usr1)));

    // Consume the pending signal without running its default action:
    // `sigwait` accepts a blocked signal and reports its number.
    let mut set: libc::sigset_t = unsafe { mem::zeroed() };
    // SAFETY: `set` is an output buffer owned by this frame.
    unsafe { libc::sigemptyset(&mut set) };
    unsafe { libc::sigaddset(&mut set, libc::SIGUSR1) };
    let mut received = 0;
    let result = unsafe { libc::sigwait(&set, &mut received) };
    assert_eq!(result, 0);
    assert_eq!(received, libc::SIGUSR1);

    let pending = call("sigpending", &[]);
    assert!(!exc::pending());
    let items = value::as_set(pending).expect("set result");
    assert!(!items.contains(&int(usr1)));

    call(
        "pthread_sigmask",
        &[int(i64::from(SIG_SETMASK)), value::list_new(restore)],
    );
    assert!(!exc::pending());

    call("sigpending", &[int(usr1)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

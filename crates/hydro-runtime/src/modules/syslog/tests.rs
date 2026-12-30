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

#[test]
fn constants_match_cpython() {
    assert_eq!(constant("LOG_EMERG"), Some(int(0)));
    assert_eq!(constant("LOG_DEBUG"), Some(int(7)));
    assert_eq!(constant("LOG_INFO"), Some(int(6)));
    assert_eq!(constant("LOG_USER"), Some(int(8)));
    assert_eq!(constant("LOG_LOCAL7"), Some(int(184)));
    assert_eq!(constant("LOG_PID"), Some(int(1)));
    assert_eq!(constant("LOG_PERROR"), Some(int(32)));
    assert_eq!(constant("NOT_A_FLAG"), None);
}

#[cfg(unix)]
#[test]
fn logging_round_trip_does_not_raise() {
    exc::init();
    let pid = constant("LOG_PID").expect("LOG_PID");
    let user = constant("LOG_USER").expect("LOG_USER");
    let info = constant("LOG_INFO").expect("LOG_INFO");

    assert_eq!(call("openlog", &[NONE, int(pid), int(user)]), NONE);
    assert!(!exc::pending(), "openlog failed: {}", message());
    assert_eq!(call("syslog", &[text("hydro syslog test")]), NONE);
    assert!(!exc::pending(), "syslog failed: {}", message());
    assert_eq!(
        call("syslog", &[int(info), text("hydro syslog test 100%")]),
        NONE
    );
    assert!(!exc::pending(), "syslog failed: {}", message());

    // `setlogmask()` returns the previous mask; save and restore the
    // process mask so the test leaves no trace.
    let previous = call("setlogmask", &[int(0xff)]);
    assert!(!exc::pending(), "setlogmask failed: {}", message());
    let previous = value::as_integer(previous).expect("previous mask");
    // The mask installed just above was `0xff`, so restoring returns it.
    let restored = call("setlogmask", &[int(previous)]);
    assert!(!exc::pending(), "setlogmask failed: {}", message());
    assert_eq!(value::as_integer(restored), Some(0xff));

    assert_eq!(call("closelog", &[]), NONE);
    assert!(!exc::pending());
}

#[test]
fn argument_validation_raises_documented_errors() {
    exc::init();
    assert_eq!(call("openlog", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("openlog", &[NONE, text("pid")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("openlog", &[NONE, int(0), int(0), int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("syslog", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("syslog", &[int(6), int(7)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // With two arguments the first must be the integer priority.
    assert_eq!(call("syslog", &[text("message"), text("x")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("syslog", &[text("a"), text("b"), text("c")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("setlogmask", &[text("all")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("closelog", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("system", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
}

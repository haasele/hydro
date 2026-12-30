#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn thread_stack_size_reads_the_shared_setting() {
    exc::init();
    // `_thread.stack_size()` and `threading.stack_size()` are one setting; this
    // test only reads it so it cannot race the `threading` module's writer.
    assert_eq!(
        call("_thread", "stack_size", &[]),
        call("threading", "stack_size", &[])
    );
    // A size that is too small is rejected without changing the setting.
    assert_eq!(call("_thread", "stack_size", &[int(123)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "size must be at least 32768 bytes");
    exc::clear();
    assert_eq!(call("_thread", "stack_size", &[int(-4096)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "size must be positive");
    exc::clear();
    // A non-integer is a `TypeError`, like every other `_thread` size argument.
    assert_eq!(call("_thread", "stack_size", &[string("big")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    assert_eq!(
        call("_thread", "stack_size", &[]),
        call("threading", "stack_size", &[])
    );
}

#[test]
fn thread_error_is_the_runtime_error_class() {
    exc::init();
    // `_thread.error` is CPython's alias of `RuntimeError`.
    assert_eq!(
        get("_thread", "error"),
        exc::exception_class(RUNTIME_ERROR)
    );
    assert!(!exc::pending());
}

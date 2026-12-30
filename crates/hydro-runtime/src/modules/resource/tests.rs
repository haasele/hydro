#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{encode_int, NONE};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn field(entry: i64, name: &str) -> i64 {
    value::as_namespace(entry)
        .and_then(|pairs| pairs.iter().find(|(key, _)| key == name))
        .map(|(_, item)| *item)
        .unwrap_or(NONE)
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

#[cfg(unix)]
#[test]
fn getpagesize_reports_a_positive_size() {
    exc::init();
    let size = call("getpagesize", &[]);
    assert!(!exc::pending(), "getpagesize failed: {}", message());
    let size = value::as_integer(size).expect("integer page size");
    assert!(size > 0);
}

#[cfg(unix)]
#[test]
fn getrlimit_and_setrlimit_round_trip() {
    exc::init();
    let limits = call("getrlimit", &[int(i64::from(libc::RLIMIT_NOFILE as i32))]);
    assert!(!exc::pending(), "getrlimit failed: {}", message());
    let items = value::as_tuple(limits).expect("(soft, hard) tuple");
    assert_eq!(items.len(), 2);
    let soft = value::as_integer(items[0]).expect("soft limit");
    let hard = value::as_integer(items[1]).expect("hard limit");
    assert!(soft >= -1);
    assert!(hard >= soft || soft == -1);

    // Writing back the values just read is always allowed.
    let values = value::tuple_new(vec![int(soft), int(hard)]);
    let result = call(
        "setrlimit",
        &[int(i64::from(libc::RLIMIT_NOFILE as i32)), values],
    );
    assert!(!exc::pending(), "setrlimit failed: {}", message());
    assert_eq!(result, NONE);
}

#[cfg(unix)]
#[test]
fn getrlimit_returns_tagged_python_ints() {
    exc::init();
    let resource = libc::RLIMIT_NOFILE;
    let limits = call("getrlimit", &[int(i64::from(resource as i32))]);
    assert!(!exc::pending(), "getrlimit failed: {}", message());
    let items = value::as_tuple(limits).expect("(soft, hard) tuple");
    assert_eq!(items.len(), 2);
    // Both entries are Python `int`s, not raw representation values.
    assert_eq!(value::type_name(items[0]), "int", "soft limit is not an int");
    assert_eq!(value::type_name(items[1]), "int", "hard limit is not an int");

    let mut raw: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `raw` is valid storage for the kernel to fill in.
    assert_eq!(unsafe { libc::getrlimit(resource as _, &mut raw) }, 0);
    let expected = |limit: libc::rlim_t| {
        if limit == libc::RLIM_INFINITY {
            -1
        } else {
            limit as i64
        }
    };
    assert_eq!(
        value::as_integer(items[0]),
        Some(expected(raw.rlim_cur)),
        "soft limit must match the kernel"
    );
    assert_eq!(
        value::as_integer(items[1]),
        Some(expected(raw.rlim_max)),
        "hard limit must match the kernel"
    );

    // `RLIM_INFINITY` is CPython's `-1`, and finite values are their number.
    assert!(value::is_int(rlim_to_value(libc::RLIM_INFINITY)));
    assert_eq!(
        value::as_integer(rlim_to_value(libc::RLIM_INFINITY)),
        Some(-1)
    );
    assert!(value::is_int(rlim_to_value(1024)));
    assert_eq!(value::as_integer(rlim_to_value(1024)), Some(1024));
}

#[cfg(unix)]
#[test]
fn getrusage_returns_cpython_fields() {
    exc::init();
    let usage = call("getrusage", &[constant("RUSAGE_SELF").expect("constant")]);
    assert!(!exc::pending(), "getrusage failed: {}", message());
    for name in [
        "ru_utime",
        "ru_stime",
        "ru_maxrss",
        "ru_ixrss",
        "ru_idrss",
        "ru_isrss",
        "ru_minflt",
        "ru_majflt",
        "ru_nswap",
        "ru_inblock",
        "ru_oublock",
        "ru_msgsnd",
        "ru_msgrcv",
        "ru_nsignals",
        "ru_nvcsw",
        "ru_nivcsw",
    ] {
        assert_ne!(field(usage, name), NONE, "missing {name}");
    }
    assert!(value::as_float(field(usage, "ru_utime")).is_some());
    assert!(value::as_integer(field(usage, "ru_maxrss")).is_some());
}

#[cfg(unix)]
#[test]
fn argument_validation_raises_the_documented_errors() {
    exc::init();
    assert_eq!(call("getrlimit", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getrlimit", &[value::str_alloc("cpu".into())]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // An unknown resource reaches the kernel and fails with EINVAL.
    assert_eq!(call("getrlimit", &[int(9_999)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(OS_ERROR));
    exc::init();

    assert_eq!(call("setrlimit", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // A 1-item sequence is rejected before the syscall.
    assert_eq!(
        call(
            "setrlimit",
            &[
                int(i64::from(libc::RLIMIT_NOFILE as i32)),
                value::tuple_new(vec![int(1)])
            ]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // Negative values other than -1 are invalid.
    assert_eq!(
        call(
            "setrlimit",
            &[
                int(i64::from(libc::RLIMIT_NOFILE as i32)),
                value::tuple_new(vec![int(-5), int(-1)])
            ]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    exc::init();

    assert_eq!(call("getrusage", &[value::str_alloc("self".into())]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getpagesize", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("nope", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
}

#[cfg(unix)]
#[test]
fn constants_match_the_kernel_headers() {
    assert_eq!(
        constant("RLIM_INFINITY"),
        Some(int_value(libc::RLIM_INFINITY as i64))
    );
    assert_eq!(
        constant("RLIMIT_NOFILE"),
        Some(int_value(libc::RLIMIT_NOFILE as i64))
    );
    assert_eq!(constant("RUSAGE_SELF"), Some(int(0)));
    assert_eq!(constant("RUSAGE_CHILDREN"), Some(int(-1)));
    assert_eq!(constant("NOT_A_LIMIT"), None);
}

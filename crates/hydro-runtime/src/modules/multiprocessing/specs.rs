//! Function/arity table for `_multiprocessing.SemLock` methods the central
//! spec does not model.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    ("Lock", native_member("Lock", 0, 0)),
    (
        "Semaphore",
        native_keyword_member("Semaphore", 0, 1, &["value"]),
    ),
    (
        "BoundedSemaphore",
        native_keyword_member("BoundedSemaphore", 0, 1, &["value"]),
    ),
    (
        "JoinableQueue",
        native_keyword_member("JoinableQueue", 0, 1, &["maxsize"]),
    ),
    ("SimpleQueue", native_member("SimpleQueue", 0, 0)),
    (
        "SemLock.acquire",
        native_keyword_member("SemLock.acquire", 1, 3, &["self", "block", "timeout"]),
    ),
    ("SemLock.release", native_member("SemLock.release", 1, 1)),
    (
        "SemLock.__enter__",
        native_member("SemLock.__enter__", 1, 1),
    ),
    (
        "SemLock.__exit__",
        native_member("SemLock.__exit__", 1, 4),
    ),
    ("SemLock._count", native_member("SemLock._count", 1, 1)),
    (
        "SemLock._is_mine",
        native_member("SemLock._is_mine", 1, 1),
    ),
    (
        "SemLock._get_value",
        native_member("SemLock._get_value", 1, 1),
    ),
    ("SemLock._is_zero", native_member("SemLock._is_zero", 1, 1)),
    (
        "SemLock._after_fork",
        native_member("SemLock._after_fork", 1, 1),
    ),
    (
        "SemLock._rebuild",
        native_member("SemLock._rebuild", 5, 5),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

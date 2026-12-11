//! `faulthandler` stdlib module spec.

use super::super::prelude::*;

/// `faulthandler`: the fault-handler surface.
///
/// Hydro installs no fatal-signal handlers of its own, so no handler runs on a
/// fault. The enabled flag, its destination and the `all_threads` setting are
/// real state: `enable`/`disable` set them, `is_enabled` reports the flag, and
/// `dump_traceback`/`dump_traceback_later`/the fault helpers write the report
/// CPython's handler would produce to that destination. `register`/
/// `unregister` keep their registrations but install no kernel handler, and
/// the `_sig*` helpers report and terminate instead of faulting the process.
pub static FAULTHANDLER: ModuleSpec = ModuleSpec {
    name: "faulthandler",
    functions: &[
        // `enable(file=sys.stderr, all_threads=True, c_stack=True)`: `file` is
        // a file object or an integer descriptor. `None` means `sys.stderr`.
        kw(
            "enable",
            0,
            3,
            Type::None,
            &["file", "all_threads", "c_stack"],
        ),
        // `disable()` reports whether it was enabled (CPython 3.14).
        f("disable", 0, 0, Type::Bool),
        f("is_enabled", 0, 0, Type::Bool),
        // `dump_traceback(file=sys.stderr, all_threads=True)`.
        kw(
            "dump_traceback",
            0,
            2,
            Type::None,
            &["file", "all_threads"],
        ),
        // `dump_traceback_later(timeout, repeat=False, file=sys.stderr,
        // exit=False)`: `timeout` is a float number of seconds.
        kw(
            "dump_traceback_later",
            1,
            4,
            Type::None,
            &["timeout", "repeat", "file", "exit"],
        ),
        f("cancel_dump_traceback_later", 0, 0, Type::None),
        // `dump_c_stack(file=sys.stderr)`.
        kw("dump_c_stack", 0, 1, Type::None, &["file"]),
        // `register(signum, file=sys.stderr, all_threads=True, chain=False)`.
        kw(
            "register",
            1,
            4,
            Type::None,
            &["signum", "file", "all_threads", "chain"],
        ),
        f("unregister", 1, 1, Type::None),
        // The fault helpers `test_faulthandler` drives in a child process.
        // `_sigsegv(release_gil=False)` takes CPython's `release_gil` flag,
        // which only selects whether the interpreter lock is released before
        // the fault and is therefore ignored here.
        f("_sigsegv", 0, 1, Type::None),
        f("_sigabrt", 0, 0, Type::None),
        f("_sigfpe", 0, 0, Type::None),
        f("_read_null", 0, 0, Type::None),
        f("_stack_overflow", 0, 0, Type::None),
        f("_fatal_error_c_thread", 0, 0, Type::None),
    ],
    constants: &[],
};

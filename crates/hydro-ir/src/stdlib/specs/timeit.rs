//! `timeit` stdlib module spec.

use super::super::prelude::*;

/// `timeit`: micro-benchmark timing.
///
/// Statements must be callables in Hydro; source strings are rejected by the
/// runtime. `Timer` is a native object whose internal methods are
/// `_timer_timeit`, `_timer_repeat` and `_timer_autorange`.
pub static TIMEIT: ModuleSpec = ModuleSpec {
    name: "timeit",
    functions: &[
        f("default_timer", 0, 0, Type::Float),
        kw(
            "timeit",
            1,
            5,
            Type::Float,
            &["stmt", "setup", "timer", "number", "globals"],
        ),
        kw(
            "repeat",
            1,
            6,
            Type::List,
            &["stmt", "setup", "timer", "repeat", "number", "globals"],
        ),
        kw(
            "Timer",
            1,
            4,
            Type::Any,
            &["stmt", "setup", "timer", "globals"],
        ),
        f("_timer_timeit", 1, 2, Type::Float),
        f("_timer_repeat", 1, 3, Type::List),
        f("_timer_autorange", 1, 2, Type::Tuple),
        // `reindent(src, indent)`: strips common leading whitespace.
        f("reindent", 2, 2, Type::Str),
        // `main(args=None, *, _wrap_timer=None)`: the command-line driver.
        kw("main", 0, 2, Type::None, &["args", "_wrap_timer"]),
    ],
    constants: &[],
};


//! `time` stdlib module spec.

use super::super::prelude::*;

pub static TIME: ModuleSpec = ModuleSpec {
    name: "time",
    functions: &[
        f("time", 0, 0, Type::Float),
        f("perf_counter", 0, 0, Type::Float),
        f("monotonic", 0, 0, Type::Float),
        f("time_ns", 0, 0, Type::Int),
        f("perf_counter_ns", 0, 0, Type::Int),
        f("monotonic_ns", 0, 0, Type::Int),
        // `process_time()`: consumed CPU time of the current process.
        f("process_time", 0, 0, Type::Float),
        // `process_time_ns()`: the same value in integer nanoseconds.
        f("process_time_ns", 0, 0, Type::Int),
        f("sleep", 1, 1, Type::None),
        // Broken-down local/UTC time as a `struct_time` sequence; both take an
        // optional epoch-seconds argument.
        f("localtime", 0, 1, Type::Any),
        f("gmtime", 0, 1, Type::Any),
        // `strftime(format[, t])`: formats either the given `struct_time` or
        // the current local time. Both parameters may be passed by name.
        kw("strftime", 1, 2, Type::Str, &["format", "t"]),
        // `strptime(string[, format])`: CPython's default format is
        // `%a %b %d %H:%M:%S %Y`; both parameters may be passed by name.
        kw("strptime", 1, 2, Type::Any, &["string", "format"]),
        // `ctime([secs])`: the `asctime(localtime(secs))` spelling with an
        // optional epoch-seconds argument.
        f("ctime", 0, 1, Type::Str),
        // `asctime([t])`: a nine-field time sequence (or `struct_time`) in
        // C `asctime` form; omitted means the current local time.
        f("asctime", 0, 1, Type::Str),
        // `mktime(t)`: the inverse of `localtime`, an epoch-seconds float for
        // a nine-field `struct_time` sequence.
        f("mktime", 1, 1, Type::Float),
        // `get_clock_info(name)`: a namespace with `implementation`,
        // `monotonic`, `adjustable` and `resolution` for one clock name. The
        // name is positional-only in CPython.
        f("get_clock_info", 1, 1, Type::Any),
        f("tzset", 0, 0, Type::None),
    ],
    constants: &[
        // `struct_time`: the nine-field broken-down time sequence.
        c("struct_time", Type::Any),
        // `tzname`: the `(std, dst)` timezone name pair.
        c("tzname", Type::Any),
        // Non-zero when daylight saving time is in effect.
        c("daylight", Type::Int),
        c("timezone", Type::Int),
        c("altzone", Type::Int),
        // The nine `struct_time` field names (`['tm_year', ...]`), not a count.
        c("_STRUCT_TM_ITEMS", Type::List),
    ],
};


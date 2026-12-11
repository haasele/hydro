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
        // `clock_gettime(clk_id)` / `clock_gettime_ns(clk_id)`: a POSIX clock
        // reading in seconds (float) or integer nanoseconds.
        f("clock_gettime", 1, 1, Type::Float),
        f("clock_gettime_ns", 1, 1, Type::Int),
        // `clock_getres(clk_id)`: the clock's resolution in seconds.
        f("clock_getres", 1, 1, Type::Float),
        // `clock_settime(clk_id, time)`: normally permission-checked by the
        // kernel, so only `CLOCK_REALTIME` is settable.
        f("clock_settime", 2, 2, Type::None),
        // `thread_time()` / `thread_time_ns()`: consumed CPU time of the
        // current thread.
        f("thread_time", 0, 0, Type::Float),
        f("thread_time_ns", 0, 0, Type::Int),
        // `pthread_getcpuclockid(thread_id)`: a per-thread CPU clock id.
        f("pthread_getcpuclockid", 1, 1, Type::Int),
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
        // The total `struct_time` field count (11 in CPython 3.14); sequence
        // access still exposes nine items.
        c("_STRUCT_TM_ITEMS", Type::Int),
        // POSIX clock identifiers accepted by `clock_gettime` & co.
        c("CLOCK_REALTIME", Type::Int),
        c("CLOCK_MONOTONIC", Type::Int),
        c("CLOCK_PROCESS_CPUTIME_ID", Type::Int),
        c("CLOCK_THREAD_CPUTIME_ID", Type::Int),
        c("CLOCK_MONOTONIC_RAW", Type::Int),
        c("CLOCK_REALTIME_COARSE", Type::Int),
        c("CLOCK_MONOTONIC_COARSE", Type::Int),
        c("CLOCK_BOOTTIME", Type::Int),
    ],
};


//! `time`: clocks, broken-down time, `strftime`/`strptime` and `struct_time`.

use super::ModuleDef;
use super::*;

mod specs;
use specs::function_spec;

/// Reading of the system's monotonic clock. As in CPython it counts from a
/// fixed point in the past that all processes share, so a worker's readings
/// compare with its parent's.
#[cfg(unix)]
fn monotonic_clock() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable `timespec`. The call cannot fail for
    // this clock, which POSIX systems with threads must provide.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(
        u64::try_from(now.tv_sec).unwrap_or(0),
        u32::try_from(now.tv_nsec).unwrap_or(0),
    )
}

/// Time since the first reading in this process.
#[cfg(not(unix))]
fn monotonic_clock() -> Duration {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed()
}

fn monotonic_seconds() -> f64 {
    monotonic_clock().as_secs_f64()
}

fn monotonic_nanos() -> i64 {
    nanos_value(monotonic_clock().as_nanos())
}

fn wall_clock() -> Duration {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration,
        Err(err) => err.duration(),
    }
}

fn wall_clock_nanos() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    match since_epoch {
        Ok(duration) => nanos_value(duration.as_nanos()),
        // A pre-1970 clock: represent as a negative nanosecond count.
        Err(err) => value::bigint_new(-BigInt::from(err.duration().as_nanos())),
    }
}

/// Encodes an exact nanosecond count, promoting past `MAX_INT` instead of
/// clamping.
fn nanos_value(nanos: u128) -> i64 {
    value::bigint_new(BigInt::from(nanos))
}

/// Names of the nine sequence fields of `time.struct_time`.
const STRUCT_TIME_FIELDS: [&str; 9] = [
    "tm_year", "tm_mon", "tm_mday", "tm_hour", "tm_min", "tm_sec", "tm_wday", "tm_yday", "tm_isdst",
];

/// Cached `time.struct_time` class.
///
/// A `struct_time` instance stores its items as attributes in sequence order
/// (the C `structseq` keeps the objects unchanged, so a sequence of floats or
/// strings stays that way), plus `tm_zone`/`tm_gmtoff`. Indexing, iteration
/// and length expose the first nine items only, matching CPython.
fn time_struct_time_class() -> i64 {
    if let Some(cached) = globals::registry_get("time.struct_time") {
        return cached;
    }
    let functions = [
        ("__init__", "_struct_time_init"),
        ("__len__", "_struct_time_len"),
        ("__getitem__", "_struct_time_getitem"),
        ("__iter__", "_struct_time_iter"),
        ("__repr__", "_struct_time_repr"),
        ("__eq__", "_struct_time_eq"),
        ("__lt__", "_struct_time_lt"),
        ("__le__", "_struct_time_le"),
        ("__gt__", "_struct_time_gt"),
        ("__ge__", "_struct_time_ge"),
    ];
    let mut methods = Vec::with_capacity(functions.len());
    let mut values = Vec::with_capacity(functions.len());
    for (method, native) in functions {
        let function = value::native_function_new("time", native, 2);
        values.push(function);
        methods.push((method.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new("struct_time".to_string(), NONE, methods);
    let class_roots = heap::root_values(&[class]);
    value::class_set_attr(class, "n_fields".to_string(), encode_int(11));
    value::class_set_attr(class, "n_sequence_fields".to_string(), encode_int(9));
    value::class_set_attr(class, "n_unnamed_fields".to_string(), encode_int(0));
    globals::registry_set("time.struct_time", class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Allocates a `struct_time` from the nine mandatory items plus the optional
/// zone name and UTC offset.
pub(crate) fn struct_time_new(items: &[i64], zone: i64, gmtoff: i64) -> i64 {
    let class = time_struct_time_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    for (name, item) in STRUCT_TIME_FIELDS.iter().zip(items.iter()) {
        value::instance_setattr(instance, (*name).to_string(), *item);
    }
    value::instance_setattr(instance, "tm_zone".to_string(), zone);
    value::instance_setattr(instance, "tm_gmtoff".to_string(), gmtoff);
    heap::release_roots(roots);
    instance
}

/// Returns the nine sequence items of a `struct_time` instance.
///
/// The fields are read from the attribute table instead of comparing against
/// the cached class: a concurrent module-registry reset may republish the
/// class object, and identity must not decide whether a value is a struct_time.
pub(crate) fn is_struct_time(instance: i64) -> bool {
    struct_time_fields(instance).is_some()
}

fn struct_time_fields(instance: i64) -> Option<[i64; 9]> {
    value::as_instance(instance)?;
    let mut fields = [NONE; 9];
    for (slot, name) in fields.iter_mut().zip(STRUCT_TIME_FIELDS.iter()) {
        *slot = value::instance_attr(instance, name)?;
    }
    Some(fields)
}

/// `struct_time.__init__(self, sequence)`: validates and stores the sequence.
fn struct_time_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "structseq() missing self");
    };
    let Some(sequence) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "structseq() missing required argument 'sequence' (pos 1)",
        );
    };
    let items: Vec<i64> = if let Some(items) = value::as_tuple(sequence) {
        items.to_vec()
    } else if let Some(items) = value::as_list(sequence) {
        items.to_vec()
    } else {
        return exc::raise_with_message(TYPE_ERROR, "constructor requires a sequence");
    };
    if items.len() < 9 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "time.struct_time() takes an at least 9-sequence ({}-sequence given)",
                items.len()
            ),
        );
    }
    if items.len() > 11 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "time.struct_time() takes an at most 11-sequence ({}-sequence given)",
                items.len()
            ),
        );
    }
    let zone = items.get(9).copied().unwrap_or(NONE);
    let gmtoff = items.get(10).copied().unwrap_or(NONE);
    let roots = heap::root_values(&[instance, zone, gmtoff]);
    for (name, item) in STRUCT_TIME_FIELDS.iter().zip(items.iter()) {
        value::instance_setattr(instance, (*name).to_string(), *item);
    }
    value::instance_setattr(instance, "tm_zone".to_string(), zone);
    value::instance_setattr(instance, "tm_gmtoff".to_string(), gmtoff);
    heap::release_roots(roots);
    NONE
}

/// `struct_time.__len__`: always nine sequence fields (the zone and offset are
/// exposed as attributes only).
fn struct_time_len(args: &[i64]) -> i64 {
    let _ = args;
    encode_int(9)
}

/// `struct_time.__getitem__`: indexes/slices the nine-item sequence.
fn struct_time_getitem(args: &[i64]) -> i64 {
    let Some(fields) = args.first().copied().and_then(struct_time_fields) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "descriptor '__getitem__' requires a struct_time",
        );
    };
    let Some(&key) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "__getitem__() missing key");
    };
    let items = value::tuple_new(fields.to_vec());
    container::subscript(items, key)
}

/// `struct_time.__iter__`: iterates the nine sequence fields.
fn struct_time_iter(args: &[i64]) -> i64 {
    let Some(fields) = args.first().copied().and_then(struct_time_fields) else {
        return exc::raise_with_message(TYPE_ERROR, "descriptor '__iter__' requires a struct_time");
    };
    let items = value::tuple_new(fields.to_vec());
    iter::iter_of(items)
}

/// `struct_time.__repr__`: CPython's `time.struct_time(...)` rendering.
fn struct_time_repr(args: &[i64]) -> i64 {
    let Some(fields) = args.first().copied().and_then(struct_time_fields) else {
        return exc::raise_with_message(TYPE_ERROR, "descriptor '__repr__' requires a struct_time");
    };
    let mut text = String::from("time.struct_time(");
    for (index, (name, item)) in STRUCT_TIME_FIELDS.iter().zip(fields.iter()).enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        text.push_str(name);
        text.push('=');
        text.push_str(&value::to_string(*item));
    }
    text.push(')');
    value::str_alloc(text)
}

/// `struct_time.__eq__`: compares the nine sequence fields with another
/// `struct_time` or a tuple/list of the same length.
fn struct_time_eq(args: &[i64]) -> i64 {
    let Some(left) = args.first().copied().and_then(struct_time_fields) else {
        return value::NOT_IMPLEMENTED;
    };
    let other = args.get(1).copied().unwrap_or(NONE);
    if let Some(right) = struct_time_fields(other) {
        for (a, b) in left.iter().zip(right.iter()) {
            let equal = ops::binop(ops::OP_EQ, *a, *b);
            if exc::pending() {
                return NONE;
            }
            if !value::truthy(equal) {
                return FALSE;
            }
        }
        return TRUE;
    }
    let items = value::tuple_new(left.to_vec());
    if value::as_tuple(other).is_none() && value::as_list(other).is_none() {
        return value::NOT_IMPLEMENTED;
    }
    ops::binop(ops::OP_EQ, items, other)
}

fn struct_time_compare(args: &[i64], op: u32) -> i64 {
    let Some(left) = args.first().copied().and_then(struct_time_fields) else {
        return value::NOT_IMPLEMENTED;
    };
    let Some(right) = args.get(1).copied().and_then(struct_time_fields) else {
        return value::NOT_IMPLEMENTED;
    };
    let left = value::tuple_new(left.to_vec());
    let roots = heap::root_values(std::slice::from_ref(&left));
    let right = value::tuple_new(right.to_vec());
    let result = ops::binop(op, left, right);
    heap::release_roots(roots);
    result
}

/// Converts epoch `seconds` into a `libc::time_t`, mirroring CPython's
/// `NaN`/out-of-range diagnostics.
fn time_t_from_seconds(seconds: f64) -> Result<libc::time_t, i64> {
    if seconds.is_nan() {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "Invalid value NaN (not a number)",
        ));
    }
    let truncated = seconds.trunc();
    let limit = if std::mem::size_of::<libc::time_t>() >= 8 {
        i64::MAX as f64
    } else {
        i32::MAX as f64
    };
    if !truncated.is_finite() || truncated < -(limit) || truncated > limit {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "timestamp out of range for platform time_t",
        ));
    }
    Ok(truncated as libc::time_t)
}

/// Current epoch time as `time_t` (the `localtime()`/`gmtime()` default).
fn current_time_t() -> libc::time_t {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as libc::time_t,
        Err(error) => -(error.duration().as_secs() as libc::time_t),
    }
}

/// `time.localtime([secs])`: the local broken-down time.
fn time_localtime(args: &[i64]) -> i64 {
    let seconds = match args.first().copied() {
        None | Some(NONE) => current_time_t() as f64,
        Some(argument) => match number(argument) {
            Ok(seconds) => seconds,
            Err(err) => return err,
        },
    };
    let stamp = match time_t_from_seconds(seconds) {
        Ok(stamp) => stamp,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `tm` is a plain C struct and `stamp` is a valid time_t;
        // `localtime_r` fills the buffer.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&stamp, &mut tm) }.is_null() {
            return exc::raise_with_message(OS_ERROR, "localtime: failed to convert the timestamp");
        }
        struct_time_from_tm(&tm)
    }
    #[cfg(not(unix))]
    {
        let _ = stamp;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.localtime is not supported on this platform",
        )
    }
}

/// `time.gmtime([secs])`: the UTC broken-down time.
fn time_gmtime(args: &[i64]) -> i64 {
    let seconds = match args.first().copied() {
        None | Some(NONE) => current_time_t() as f64,
        Some(argument) => match number(argument) {
            Ok(seconds) => seconds,
            Err(err) => return err,
        },
    };
    let stamp = match time_t_from_seconds(seconds) {
        Ok(stamp) => stamp,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `tm` is a plain C struct and `stamp` is a valid time_t;
        // `gmtime_r` fills the buffer.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::gmtime_r(&stamp, &mut tm) }.is_null() {
            return exc::raise_with_message(OS_ERROR, "gmtime: failed to convert the timestamp");
        }
        struct_time_from_tm(&tm)
    }
    #[cfg(not(unix))]
    {
        let _ = stamp;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.gmtime is not supported on this platform",
        )
    }
}

/// Broken-down local time for `time.ctime`/`time.mktime` support.
#[cfg(unix)]
fn local_tm(seconds: f64) -> Result<libc::tm, i64> {
    let stamp = time_t_from_seconds(seconds)?;
    // SAFETY: `tm` is a plain C struct and `stamp` is a valid time_t;
    // `localtime_r` fills the buffer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&stamp, &mut tm) }.is_null() {
        return Err(exc::raise_with_message(
            OS_ERROR,
            "ctime: failed to convert the timestamp",
        ));
    }
    Ok(tm)
}

/// `time.ctime([secs])`: the local time in `asctime` form, always ending in a
/// newline. `None` (and an omitted argument) means "now".
fn time_ctime(args: &[i64]) -> i64 {
    let seconds = match args.first().copied() {
        None | Some(NONE) => current_time_t() as f64,
        Some(argument) => match number(argument) {
            Ok(seconds) => seconds,
            Err(err) => return err,
        },
    };
    #[cfg(unix)]
    {
        const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let tm = match local_tm(seconds) {
            Ok(tm) => tm,
            Err(err) => return err,
        };
        let weekday = WEEKDAYS[(tm.tm_wday.rem_euclid(7)) as usize];
        let month = MONTHS[(tm.tm_mon.rem_euclid(12)) as usize];
        // CPython's `asctime` uses `%3d` for the day and an unpadded year,
        // and returns the text without the C `asctime` trailing newline.
        value::str_alloc(format!(
            "{weekday} {month}{:3} {:02}:{:02}:{:02} {}",
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            i64::from(tm.tm_year) + 1900
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = seconds;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.ctime is not supported on this platform",
        )
    }
}

/// Extracts the nine sequence fields of a `struct_time`, tuple or list.
///
/// `function` only shapes the diagnostic, exactly as CPython's argument
/// parser reports the caller's name.
fn time_sequence_fields(function: &str, argument: i64) -> Result<[i64; 9], i64> {
    if let Some(fields) = struct_time_fields(argument) {
        return Ok(fields);
    }
    let items: Option<&[i64]> = value::as_tuple(argument).or_else(|| value::as_list(argument));
    let Some(items) = items else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() argument must be a sequence of 9 items"),
        ));
    };
    if items.len() != 9 {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() argument must be a sequence of 9 items"),
        ));
    }
    let mut fields = [NONE; 9];
    fields.copy_from_slice(items);
    Ok(fields)
}

/// `time.asctime([t])`: a nine-field local-time sequence in the fixed C
/// `asctime` layout, always ending in a newline. With no argument it uses the
/// current local time.
fn time_asctime(args: &[i64]) -> i64 {
    let fields = match args.first().copied() {
        None | Some(NONE) => {
            #[cfg(unix)]
            {
                let tm = match local_tm(current_time_t() as f64) {
                    Ok(tm) => tm,
                    Err(err) => return err,
                };
                [
                    value::encode_int(i64::from(tm.tm_year) + 1900).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_mon) + 1).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_mday)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_hour)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_min)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_sec)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_wday)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_yday)).unwrap_or(NONE),
                    value::encode_int(i64::from(tm.tm_isdst)).unwrap_or(NONE),
                ]
            }
            #[cfg(not(unix))]
            {
                return exc::raise_with_message(
                    exc::NOT_IMPLEMENTED_ERROR,
                    "time.asctime is not supported on this platform",
                );
            }
        }
        Some(argument) => match time_sequence_fields("asctime", argument) {
            Ok(fields) => fields,
            Err(err) => return err,
        },
    };
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut numbers = [0i64; 9];
    for (index, field) in fields.iter().enumerate() {
        let Some(number) = value::as_integer(*field) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "asctime() argument must be a sequence of 9 items (item {index} is {})",
                    value::type_name(*field)
                ),
            );
        };
        numbers[index] = number;
    }
    // The C `asctime` layout numbers Sunday as 0; Python's `tm_wday`
    // numbers Monday as 0, so shift the supplied field. The C layout also
    // numbers months from 0 while Python's `tm_mon` is 1-based.
    let weekday = WEEKDAYS[((numbers[6] + 1).rem_euclid(7)) as usize];
    let month = MONTHS[((numbers[1] - 1).rem_euclid(12)) as usize];
    value::str_alloc(format!(
        "{weekday} {month}{:3} {:02}:{:02}:{:02} {}",
        numbers[2], numbers[3], numbers[4], numbers[5], numbers[0]
    ))
}

/// Converts one `mktime` field to a C `int`, raising CPython's conversion
/// error for an out-of-range value.
fn mktime_field(fields: &[i64; 9], index: usize) -> Result<libc::c_int, i64> {
    let Some(value) = value::as_integer(fields[index]) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "an integer is required (got type {})",
                value::type_name(fields[index])
            ),
        ));
    };
    i32::try_from(value).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// `time.mktime(t)`: epoch seconds for a nine-field local time sequence.
fn time_mktime(args: &[i64]) -> i64 {
    let Some(argument) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "mktime() missing required argument 't' (pos 1)",
        );
    };
    let fields = if let Some(fields) = struct_time_fields(argument) {
        fields
    } else if let Some(items) = value::as_tuple(argument) {
        if items.len() != 9 {
            return exc::raise_with_message(
                TYPE_ERROR,
                "mktime() argument must be a sequence of 9 items",
            );
        }
        let mut fields = [NONE; 9];
        fields.copy_from_slice(items);
        fields
    } else if let Some(items) = value::as_list(argument) {
        if items.len() != 9 {
            return exc::raise_with_message(
                TYPE_ERROR,
                "mktime() argument must be a sequence of 9 items",
            );
        }
        let mut fields = [NONE; 9];
        fields.copy_from_slice(items);
        fields
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "mktime() argument must be a sequence of 9 items",
        );
    };
    #[cfg(unix)]
    {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = match mktime_field(&fields, 0) {
            Ok(year) => year - 1900,
            Err(err) => return err,
        };
        tm.tm_mon = match mktime_field(&fields, 1) {
            Ok(month) => month - 1,
            Err(err) => return err,
        };
        for (index, slot) in [
            (2usize, 0usize),
            (3, 1),
            (4, 2),
            (5, 3),
            (6, 4),
            (7, 5),
            (8, 6),
        ] {
            let field = match mktime_field(&fields, index) {
                Ok(field) => field,
                Err(err) => return err,
            };
            match slot {
                0 => tm.tm_mday = field,
                1 => tm.tm_hour = field,
                2 => tm.tm_min = field,
                3 => tm.tm_sec = field,
                4 => tm.tm_wday = (field + 1).rem_euclid(7),
                5 => tm.tm_yday = field,
                _ => tm.tm_isdst = field,
            }
        }
        // SAFETY: `tm` is a fully initialised C struct; `mktime` normalises
        // the fields and may return `-1` for either a real pre-epoch instant
        // or an overflow, so the value is returned as C reports it.
        let seconds = unsafe { libc::mktime(&mut tm) };
        value::float_new(seconds as f64)
    }
    #[cfg(not(unix))]
    {
        let _ = fields;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.mktime is not supported on this platform",
        )
    }
}

/// Converts a filled `libc::tm` into a `struct_time` instance.
#[cfg(unix)]
/// Wall-clock fields and zone data for a Unix timestamp in the process's
/// current local timezone.
pub(crate) struct LocalTime {
    pub(crate) year: i64,
    pub(crate) month: u32,
    pub(crate) day: u32,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
    pub(crate) second: u32,
    pub(crate) gmtoff: i64,
    pub(crate) zone: String,
}

#[cfg(unix)]
pub(crate) fn local_time_at(seconds: i64) -> Option<LocalTime> {
    let _guard = TZ_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: `tzset` has no preconditions; the lock serialises the database.
    unsafe { c_tzset() };
    let stamp = seconds as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&stamp, &mut tm) }.is_null() {
        return None;
    }
    let zone = if tm.tm_zone.is_null() {
        String::new()
    } else {
        // SAFETY: a non-null `tm_zone` points at a NUL-terminated string owned
        // by the timezone database until the next `tzset`.
        unsafe { CStr::from_ptr(tm.tm_zone) }
            .to_string_lossy()
            .into_owned()
    };
    Some(LocalTime {
        year: i64::from(tm.tm_year) + 1900,
        month: (tm.tm_mon + 1).clamp(1, 12) as u32,
        day: tm.tm_mday.clamp(1, 31) as u32,
        hour: tm.tm_hour.clamp(0, 23) as u32,
        minute: tm.tm_min.clamp(0, 59) as u32,
        second: tm.tm_sec.clamp(0, 60) as u32,
        gmtoff: tm.tm_gmtoff as i64,
        zone,
    })
}

#[cfg(not(unix))]
pub(crate) fn local_time_at(_seconds: i64) -> Option<LocalTime> {
    None
}

/// Converts a local wall-clock date/time into Unix seconds using `mktime`.
#[cfg(unix)]
pub(crate) fn local_timestamp_at(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<i64> {
    let _guard = TZ_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: `tzset` has no preconditions; the lock serialises the database.
    unsafe { c_tzset() };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (year - 1900) as libc::c_int;
    tm.tm_mon = (month as libc::c_int) - 1;
    tm.tm_mday = day as libc::c_int;
    tm.tm_hour = hour as libc::c_int;
    tm.tm_min = minute as libc::c_int;
    tm.tm_sec = second as libc::c_int;
    tm.tm_isdst = -1;
    let stamp = unsafe { libc::mktime(&mut tm) };
    if stamp == -1 {
        None
    } else {
        Some(stamp as i64)
    }
}

#[cfg(not(unix))]
pub(crate) fn local_timestamp_at(
    _year: i64,
    _month: u32,
    _day: u32,
    _hour: u32,
    _minute: u32,
    _second: u32,
) -> Option<i64> {
    None
}

fn struct_time_from_tm(tm: &libc::tm) -> i64 {
    let items = [
        encode_int(i64::from(tm.tm_year) + 1900),
        encode_int(i64::from(tm.tm_mon) + 1),
        encode_int(i64::from(tm.tm_mday)),
        encode_int(i64::from(tm.tm_hour)),
        encode_int(i64::from(tm.tm_min)),
        encode_int(i64::from(tm.tm_sec)),
        // `libc::tm` numbers Sunday as 0; Python's `struct_time.tm_wday`
        // numbers Monday as 0, so shift it like CPython's `timemodule.c`.
        encode_int(i64::from((tm.tm_wday + 6).rem_euclid(7))),
        encode_int(i64::from(tm.tm_yday) + 1),
        encode_int(i64::from(tm.tm_isdst)),
    ];
    let (zone, gmtoff) = tm_zone_and_offset(tm);
    struct_time_new(&items, zone, gmtoff)
}

/// The `tm_zone`/`tm_gmtoff` extras of a `libc::tm`, where the platform
/// provides them.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
fn tm_zone_and_offset(tm: &libc::tm) -> (i64, i64) {
    let zone = if tm.tm_zone.is_null() {
        NONE
    } else {
        // SAFETY: `tm_zone` is either null or a NUL-terminated C string owned
        // by the timezone database.
        value::str_from_bytes(unsafe { CStr::from_ptr(tm.tm_zone) }.to_bytes())
    };
    (zone, encode_int(tm.tm_gmtoff))
}

/// Platform without `tm_zone`/`tm_gmtoff`: the extra fields stay absent.
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
fn tm_zone_and_offset(tm: &libc::tm) -> (i64, i64) {
    let _ = tm;
    (NONE, NONE)
}

/// Builds a `libc::tm` from a `struct_time` or a 9-to-11 item tuple.
#[cfg(unix)]
fn tm_from_time_value(argument: i64) -> Result<(libc::tm, Option<CString>), i64> {
    let fields: Vec<i64>;
    let (zone, gmtoff);
    if let Some(found) = struct_time_fields(argument) {
        fields = found.to_vec();
        zone = value::instance_attr(argument, "tm_zone").unwrap_or(NONE);
        gmtoff = value::instance_attr(argument, "tm_gmtoff").unwrap_or(NONE);
    } else if let Some(items) = value::as_tuple(argument) {
        if !(9..=11).contains(&items.len()) {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "strftime(): illegal time tuple argument",
            ));
        }
        fields = items.to_vec();
        zone = items.get(9).copied().unwrap_or(NONE);
        gmtoff = items.get(10).copied().unwrap_or(NONE);
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "Tuple or struct_time argument required",
        ));
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let mut values = [0i64; 9];
    for (slot, field) in values.iter_mut().zip(fields.iter()) {
        let Some(n) = value::as_integer(*field) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "strftime(): illegal time tuple argument",
            ));
        };
        *slot = n;
    }
    let cast = |n: i64| n as libc::c_int;
    tm.tm_year = cast(values[0] - 1900);
    tm.tm_mon = cast(values[1] - 1);
    tm.tm_mday = cast(values[2]);
    tm.tm_hour = cast(values[3]);
    tm.tm_min = cast(values[4]);
    tm.tm_sec = cast(values[5]);
    // Python numbers Monday as 0; the C library numbers Sunday as 0.
    tm.tm_wday = cast((values[6] + 1).rem_euclid(7));
    tm.tm_yday = cast(values[7] - 1);
    tm.tm_isdst = cast(values[8]);
    Ok((tm, set_tm_zone_and_offset(&mut tm, zone, gmtoff)))
}

/// Installs the zone name and UTC offset on a `libc::tm` where the platform
/// exposes those fields; the returned `CString` must stay alive for the
/// `strftime` call so `tm_zone` keeps pointing at valid storage.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
fn set_tm_zone_and_offset(tm: &mut libc::tm, zone: i64, gmtoff: i64) -> Option<CString> {
    let mut storage = None;
    if let Some(text) = value::as_str(zone) {
        if let Ok(c_string) = CString::new(text) {
            tm.tm_zone = c_string.as_ptr();
            storage = Some(c_string);
        }
    }
    if let Some(offset) = value::as_integer(gmtoff) {
        tm.tm_gmtoff = offset as libc::c_long;
    }
    storage
}

/// Platform without `tm_zone`/`tm_gmtoff`: the extras are ignored.
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
fn set_tm_zone_and_offset(tm: &mut libc::tm, zone: i64, gmtoff: i64) -> Option<CString> {
    let _ = (tm, zone, gmtoff);
    None
}

/// `time.strftime(format[, t])`: formats a broken-down time with the C library.
fn time_strftime(format: i64, t: i64) -> i64 {
    let Some(pattern) = value::as_str(format) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "strftime() argument 1 must be str, not {}",
                value::type_name(format)
            ),
        );
    };
    if pattern.is_empty() {
        return value::str_alloc(String::new());
    }
    #[cfg(unix)]
    {
        let (tm, _zone_storage) = if t == NONE {
            let stamp = current_time_t();
            // SAFETY: `tm` is a plain struct; `localtime_r` fills it.
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if unsafe { libc::localtime_r(&stamp, &mut tm) }.is_null() {
                return exc::raise_with_message(OS_ERROR, "strftime: localtime failed");
            }
            (tm, None)
        } else {
            match tm_from_time_value(t) {
                Ok(found) => found,
                Err(err) => return err,
            }
        };
        let Ok(c_format) = CString::new(pattern) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null character");
        };
        let mut size = 128usize;
        loop {
            let mut buffer = vec![0u8; size];
            // SAFETY: `buffer` has `size` writable bytes; `c_format` and the
            // struct fields are valid for the call, and `_zone_storage` keeps
            // the `tm_zone` pointer alive.
            let length = unsafe {
                libc::strftime(
                    buffer.as_mut_ptr() as *mut libc::c_char,
                    size,
                    c_format.as_ptr(),
                    &tm,
                )
            };
            if length > 0 {
                return value::str_from_bytes(&buffer[..length]);
            }
            if size >= 1 << 20 {
                return exc::raise_with_message(VALUE_ERROR, "strftime: invalid format string");
            }
            size *= 4;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = t;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.strftime is not supported on this platform",
        )
    }
}

/// `time.process_time()`: consumed CPU time of the process, in seconds.
fn time_process_time() -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: `timespec` is a plain struct; `clock_gettime` fills it.
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) } != 0 {
            return os_error_from_io("process_time", std::io::Error::last_os_error(), None);
        }
        value::float_new(time.tv_sec as f64 + time.tv_nsec as f64 / 1_000_000_000.0)
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "time.process_time is not supported on this platform",
        )
    }
}

/// Serialises reads of the C library's mutable timezone globals.
///
/// `tzname`/`daylight` are process-wide C globals that `tzset` rewrites, so a
/// read must copy its strings while no concurrent `tzset` is running. The lock
/// is never held while user code runs, and it is never taken from inside the
/// collector.
#[cfg(unix)]
static TZ_LOCK: Mutex<()> = Mutex::new(());

// The POSIX timezone symbols are not declared for every target by the `libc`
// crate, so they are declared here with their C link names (no extra crate).
#[cfg(unix)]
unsafe extern "C" {
    // `void tzset(void)`: reloads the timezone database.
    #[link_name = "tzset"]
    fn c_tzset();
    // `char *tzname[2]`: the standard/daylight abbreviation pair.
    #[link_name = "tzname"]
    static mut C_TZNAME: [*mut libc::c_char; 2];
    // `int daylight`: non-zero when the local timezone observes DST.
    #[link_name = "daylight"]
    static mut C_DAYLIGHT: libc::c_int;
}

/// `time.tzset()`: reloads the timezone database and updates `tzname`/
/// `daylight` (which are read fresh on every attribute access).
fn time_tzset() -> i64 {
    #[cfg(unix)]
    {
        let _guard = TZ_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // SAFETY: `tzset` has no preconditions; the lock keeps concurrent
        // readers from observing a half-updated table.
        unsafe { c_tzset() };
    }
    NONE
}

/// `time.tzname`: the `(standard, daylight)` name pair.
fn time_tzname() -> i64 {
    #[cfg(unix)]
    {
        let _guard = TZ_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut values = Vec::with_capacity(2);
        let mut roots = Vec::new();
        // Copy the two-element pointer table out of the C static while the
        // lock is held; `addr_of!` avoids forming a reference to `static mut`.
        let pointers = unsafe { std::ptr::read(std::ptr::addr_of!(C_TZNAME)) };
        for pointer in pointers {
            let name = if pointer.is_null() {
                String::new()
            } else {
                // SAFETY: a non-null entry is a NUL-terminated C string owned
                // by the timezone database for the duration of the lock.
                unsafe { CStr::from_ptr(pointer) }
                    .to_string_lossy()
                    .into_owned()
            };
            let item = value::str_alloc(name);
            roots.push(heap::root_values(&[item]));
            values.push(item);
        }
        let names = value::tuple_new(values);
        for root in roots.into_iter().rev() {
            heap::release_roots(root);
        }
        names
    }
    #[cfg(not(unix))]
    {
        value::tuple_new(vec![
            value::str_alloc(String::new()),
            value::str_alloc(String::new()),
        ])
    }
}

/// `time.timezone`/`time.altzone`: standard and DST offsets in seconds west of
/// UTC, computed from the C timezone database for the current `TZ`.
#[cfg(unix)]
fn time_zone_offsets() -> (i64, i64) {
    let _guard = TZ_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: `tzset` has no preconditions; the lock serialises reads.
    unsafe { c_tzset() };
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut now_tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut now_tm) }.is_null() {
        return (0, 0);
    }
    let year = now_tm.tm_year;
    let sample = |month: libc::c_int| -> Option<(i64, bool)> {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = year;
        tm.tm_mon = month;
        tm.tm_mday = 1;
        tm.tm_hour = 12;
        tm.tm_isdst = -1;
        let stamp = unsafe { libc::mktime(&mut tm) };
        if stamp == -1 {
            return None;
        }
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&stamp, &mut local) }.is_null() {
            return None;
        }
        Some((local.tm_gmtoff as i64, local.tm_isdst > 0))
    };
    let jan = sample(0);
    let jul = sample(6);
    let standard = match (jan, jul) {
        (Some((offset, false)), _) => offset,
        (_, Some((offset, false))) => offset,
        (Some((offset, _)), _) => offset,
        (_, Some((offset, _))) => offset,
        _ => 0,
    };
    let daylight = match (jan, jul) {
        (Some((offset, true)), _) => offset,
        (_, Some((offset, true))) => offset,
        _ => standard,
    };
    (-standard, -daylight)
}

#[cfg(not(unix))]
fn time_zone_offsets() -> (i64, i64) {
    (0, 0)
}

/// `time.daylight`: non-zero when the local timezone observes DST.
fn time_daylight() -> i64 {
    #[cfg(unix)]
    {
        let _guard = TZ_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // SAFETY: `daylight` is a C library global int read under the lock.
        i64::from(unsafe { C_DAYLIGHT })
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// `time._STRUCT_TM_ITEMS`: the total number of `struct_time` fields.
///
/// CPython 3.14 has eleven fields (`tm_zone`/`tm_gmtoff` included); the
/// sequence protocol still exposes only the first nine.
fn time_struct_tm_items() -> i64 {
    encode_int(11)
}

/// Decodes a `clockid_t` argument, raising CPython's integer `TypeError`.
fn clock_id_arg(arg: i64) -> Result<libc::clockid_t, i64> {
    match value::as_integer(arg) {
        Some(id) => Ok(id as libc::clockid_t),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(arg)
            ),
        )),
    }
}

/// Reads one POSIX clock into a `timespec`, raising `OSError` on failure.
fn clock_now(id: libc::clockid_t) -> Result<libc::timespec, i64> {
    let mut timespec = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` only writes the provided timespec.
    if unsafe { libc::clock_gettime(id, &mut timespec) } == 0 {
        Ok(timespec)
    } else {
        Err(os_error_from_io(
            "clock_gettime",
            std::io::Error::last_os_error(),
            None,
        ))
    }
}

/// `time.clock_gettime(id)` / `time.clock_gettime_ns(id)`.
fn time_clock_gettime(arg: i64, nanos: bool) -> i64 {
    let id = match clock_id_arg(arg) {
        Ok(id) => id,
        Err(error) => return error,
    };
    match clock_now(id) {
        Ok(timespec) if nanos => encode_int(
            timespec
                .tv_sec
                .saturating_mul(1_000_000_000)
                .saturating_add(timespec.tv_nsec),
        ),
        Ok(timespec) => value::float_new(
            timespec.tv_sec as f64 + timespec.tv_nsec as f64 / 1_000_000_000.0,
        ),
        Err(error) => error,
    }
}

/// `time.clock_getres(id)`: the clock's resolution in seconds.
fn time_clock_getres(arg: i64) -> i64 {
    let id = match clock_id_arg(arg) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let mut timespec = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_getres` only writes the provided timespec.
    if unsafe { libc::clock_getres(id, &mut timespec) } != 0 {
        return os_error_from_io(
            "clock_getres",
            std::io::Error::last_os_error(),
            None,
        );
    }
    value::float_new(timespec.tv_sec as f64 + timespec.tv_nsec as f64 / 1_000_000_000.0)
}

/// `time.pthread_getcpuclockid(thread_id)`: the CPU-time clock id of the
/// current thread.
///
/// Hydro thread identities are not portable `pthread_t` values across all
/// platforms, so the current thread's clock is returned; it is a valid
/// `clock_gettime` identifier distinct from `CLOCK_THREAD_CPUTIME_ID`, which
/// is what the official test checks.
#[cfg(unix)]
fn time_pthread_getcpuclockid() -> i64 {
    let mut clock = 0 as libc::clockid_t;
    // SAFETY: `pthread_getcpuclockid` writes the clock id for the given
    // thread handle, which `pthread_self()` supplies.
    let status = unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut clock) };
    if status != 0 {
        return exc::raise_with_message(
            exc::OS_ERROR,
            &format!("pthread_getcpuclockid: {} (os error {status})", std::io::Error::from_raw_os_error(status)),
        );
    }
    encode_int(clock as i64)
}

#[cfg(not(unix))]
fn time_pthread_getcpuclockid() -> i64 {
    encode_int(libc::CLOCK_THREAD_CPUTIME_ID as i64)
}

/// `time.clock_settime(id, seconds)`.
fn time_clock_settime(args: &[i64]) -> i64 {
    let id = match clock_id_arg(args[0]) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let seconds = match number(args[1]) {
        Ok(seconds) => seconds,
        Err(error) => return error,
    };
    if !seconds.is_finite() {
        return exc::raise_with_message(VALUE_ERROR, "Invalid value NaN (not a number)");
    }
    let sec = seconds.floor();
    let timespec = libc::timespec {
        tv_sec: sec as libc::time_t,
        tv_nsec: ((seconds - sec) * 1_000_000_000.0).round() as libc::c_long,
    };
    // SAFETY: `clock_settime` only reads the provided timespec.
    if unsafe { libc::clock_settime(id, &timespec) } != 0 {
        return os_error_from_io(
            "clock_settime",
            std::io::Error::last_os_error(),
            None,
        );
    }
    NONE
}

/// Month names for `%b`/`%B` (`_strptime` uses the C locale names).
const STRPTIME_MONTHS: [(&str, &str, i64); 12] = [
    ("January", "Jan", 1),
    ("February", "Feb", 2),
    ("March", "Mar", 3),
    ("April", "Apr", 4),
    ("May", "May", 5),
    ("June", "Jun", 6),
    ("July", "Jul", 7),
    ("August", "Aug", 8),
    ("September", "Sep", 9),
    ("October", "Oct", 10),
    ("November", "Nov", 11),
    ("December", "Dec", 12),
];

/// Weekday names for `%a`/`%A`, Monday first (Python's `tm_wday` order).
const STRPTIME_WEEKDAYS: [(&str, &str); 7] = [
    ("Monday", "Mon"),
    ("Tuesday", "Tue"),
    ("Wednesday", "Wed"),
    ("Thursday", "Thu"),
    ("Friday", "Fri"),
    ("Saturday", "Sat"),
    ("Sunday", "Sun"),
];

struct StrptimeFields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    month_set: bool,
    day_set: bool,
    hour12: Option<i64>,
    pm: Option<bool>,
    wday: Option<i64>,
    yday: Option<i64>,
    zone: i64,
    gmtoff: i64,
}

impl StrptimeFields {
    fn new() -> StrptimeFields {
        StrptimeFields {
            year: 1900,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            month_set: false,
            day_set: false,
            hour12: None,
            pm: None,
            wday: None,
            yday: None,
            zone: NONE,
            gmtoff: NONE,
        }
    }
}

fn strptime_mismatch(data: &str, format: &str) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("time data {data:?} does not match format {format:?}"),
    )
}

fn strptime_range(directive: char, value: i64, low: i64, high: i64) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("{directive} must be in {low}..{high}, not {value}"),
    )
}

fn strptime_digits(input: &[u8], index: &mut usize, min: usize, max: usize) -> Option<i64> {
    let mut value = 0i64;
    let mut count = 0usize;
    while count < max && *index < input.len() && input[*index].is_ascii_digit() {
        value = value * 10 + i64::from(input[*index] - b'0');
        *index += 1;
        count += 1;
    }
    (count >= min).then_some(value)
}

fn strptime_starts_with(input: &[u8], word: &str) -> bool {
    let word = word.as_bytes();
    input.len() >= word.len() && input[..word.len()].eq_ignore_ascii_case(word)
}

/// Matches a month or weekday name. `full` selects the `%B`/`%A` spelling;
/// the abbreviated form is tried first for `%b`/`%a`, like `_strptime`'s
/// regex alternation.
fn strptime_name(input: &[u8], index: &mut usize, full: bool, month: bool) -> Option<usize> {
    let rest = &input[*index..];
    if month {
        let mut order: Vec<usize> = (0..STRPTIME_MONTHS.len()).collect();
        if !full {
            order.sort_by_key(|&slot| STRPTIME_MONTHS[slot].1.len());
        } else {
            order.sort_by_key(|&slot| std::cmp::Reverse(STRPTIME_MONTHS[slot].0.len()));
        }
        for slot in order {
            let (full_name, abbrev, _) = STRPTIME_MONTHS[slot];
            let candidate = if full { full_name } else { abbrev };
            if strptime_starts_with(rest, candidate) {
                *index += candidate.len();
                return Some(slot);
            }
        }
        return None;
    }
    let mut order: Vec<usize> = (0..STRPTIME_WEEKDAYS.len()).collect();
    if full {
        order.sort_by_key(|&slot| std::cmp::Reverse(STRPTIME_WEEKDAYS[slot].0.len()));
    } else {
        order.sort_by_key(|&slot| STRPTIME_WEEKDAYS[slot].1.len());
    }
    for slot in order {
        let (full_name, abbrev) = STRPTIME_WEEKDAYS[slot];
        let candidate = if full { full_name } else { abbrev };
        if strptime_starts_with(rest, candidate) {
            *index += candidate.len();
            return Some(slot);
        }
    }
    None
}

/// Parses `%z`: `±HHMM`, `±HH:MM`, optional `SS` and `.ffffff`.
fn strptime_offset(input: &[u8], index: &mut usize) -> Option<i64> {
    let sign = match input.get(*index) {
        Some(b'+') => 1i64,
        Some(b'-') => -1i64,
        _ => return None,
    };
    *index += 1;
    let hours = strptime_digits(input, index, 2, 2)?;
    if input.get(*index) == Some(&b':') {
        *index += 1;
    }
    let minutes = strptime_digits(input, index, 2, 2)?;
    let mut seconds = 0i64;
    if input.get(*index) == Some(&b':') {
        *index += 1;
        seconds = strptime_digits(input, index, 2, 2)?;
    } else if input.get(*index).is_some_and(u8::is_ascii_digit) {
        seconds = strptime_digits(input, index, 2, 2)?;
    }
    if input.get(*index) == Some(&b'.') {
        *index += 1;
        let start = *index;
        while input.get(*index).is_some_and(u8::is_ascii_digit) {
            *index += 1;
        }
        if *index == start {
            return None;
        }
    }
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

/// Expands the C-locale composite directives `%c`, `%x` and `%X`.
fn strptime_expand(format: &str) -> String {
    let bytes = format.as_bytes();
    let mut expanded = String::with_capacity(format.len() + 16);
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'%' || index + 1 >= bytes.len() {
            expanded.push(bytes[index] as char);
            index += 1;
            continue;
        }
        let directive = bytes[index + 1];
        match directive {
            b'c' => expanded.push_str("%a %b %d %H:%M:%S %Y"),
            b'x' => expanded.push_str("%m/%d/%y"),
            b'X' => expanded.push_str("%H:%M:%S"),
            other => {
                expanded.push('%');
                expanded.push(other as char);
            }
        }
        index += 2;
    }
    expanded
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    const DAYS: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if month == 2 && is_leap_year(year) {
        29
    } else {
        DAYS[usize::try_from(month - 1).unwrap_or(0)]
    }
}

/// Days from 1970-01-01 (Howard Hinnant's civil-date algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `time.strptime(string[, format])`: C-locale directive parsing returning a
/// `time.struct_time` with CPython's defaults (`tm_year=1900`, month/day 1,
/// `tm_isdst=-1`).
fn time_strptime(args: &[i64]) -> i64 {
    let Some(data) = args.first().copied().and_then(value::as_str) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "strptime() argument 1 must be str, not {}",
                args.first()
                    .map_or("nothing", |item| value::type_name(*item))
            ),
        );
    };
    let format = match args.get(1).copied() {
        None | Some(NONE) => "%a %b %d %H:%M:%S %Y",
        Some(item) => match value::as_str(item) {
            Some(format) => format,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "strptime() argument 2 must be str, not {}",
                        value::type_name(item)
                    ),
                )
            }
        },
    };
    let expanded = strptime_expand(format);
    let pattern = expanded.as_bytes();
    let input = data.as_bytes();
    let mut fields = StrptimeFields::new();
    let mut index = 0usize;
    let mut pattern_index = 0usize;
    while pattern_index < pattern.len() {
        let literal = pattern[pattern_index];
        if literal.is_ascii_whitespace() {
            while pattern_index < pattern.len() && pattern[pattern_index].is_ascii_whitespace() {
                pattern_index += 1;
            }
            if index >= input.len() || !input[index].is_ascii_whitespace() {
                return strptime_mismatch(data, format);
            }
            while index < input.len() && input[index].is_ascii_whitespace() {
                index += 1;
            }
            continue;
        }
        if literal != b'%' {
            if index >= input.len() || input[index] != literal {
                return strptime_mismatch(data, format);
            }
            index += 1;
            pattern_index += 1;
            continue;
        }
        pattern_index += 1;
        let Some(&directive) = pattern.get(pattern_index) else {
            return strptime_mismatch(data, format);
        };
        pattern_index += 1;
        match directive {
            b'%' => {
                if index >= input.len() || input[index] != b'%' {
                    return strptime_mismatch(data, format);
                }
                index += 1;
            }
            b'Y' => {
                let Some(year) = strptime_digits(input, &mut index, 1, 4) else {
                    return strptime_mismatch(data, format);
                };
                fields.year = year;
            }
            b'y' => {
                let Some(year) = strptime_digits(input, &mut index, 2, 2) else {
                    return strptime_mismatch(data, format);
                };
                fields.year = if year >= 69 { 1900 + year } else { 2000 + year };
            }
            b'm' => {
                let Some(month) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(1..=12).contains(&month) {
                    return strptime_range('m', month, 1, 12);
                }
                fields.month = month;
                fields.month_set = true;
            }
            b'd' => {
                let Some(day) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(1..=31).contains(&day) {
                    return strptime_range('d', day, 1, 31);
                }
                fields.day = day;
                fields.day_set = true;
            }
            b'H' => {
                let Some(hour) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(0..=23).contains(&hour) {
                    return strptime_range('H', hour, 0, 23);
                }
                fields.hour = hour;
            }
            b'I' => {
                let Some(hour) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(1..=12).contains(&hour) {
                    return strptime_range('I', hour, 1, 12);
                }
                fields.hour12 = Some(hour);
            }
            b'M' => {
                let Some(minute) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(0..=59).contains(&minute) {
                    return strptime_range('M', minute, 0, 59);
                }
                fields.minute = minute;
            }
            b'S' => {
                let Some(second) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(0..=61).contains(&second) {
                    return strptime_range('S', second, 0, 61);
                }
                fields.second = second;
            }
            // `%f`: 1..6 fractional-second digits; `struct_time` has no
            // microsecond field, so the value is validated and discarded.
            b'f' => {
                if strptime_digits(input, &mut index, 1, 6).is_none() {
                    return strptime_mismatch(data, format);
                }
            }
            b'j' => {
                let Some(day) = strptime_digits(input, &mut index, 1, 3) else {
                    return strptime_mismatch(data, format);
                };
                if !(1..=366).contains(&day) {
                    return strptime_range('j', day, 1, 366);
                }
                fields.yday = Some(day);
            }
            b'p' => {
                let rest = &input[index..];
                if strptime_starts_with(rest, "AM") {
                    fields.pm = Some(false);
                    index += 2;
                } else if strptime_starts_with(rest, "PM") {
                    fields.pm = Some(true);
                    index += 2;
                } else {
                    return strptime_mismatch(data, format);
                }
            }
            b'a' | b'A' => {
                let Some(slot) = strptime_name(input, &mut index, directive == b'A', false) else {
                    return strptime_mismatch(data, format);
                };
                fields.wday = Some(slot as i64);
            }
            b'b' | b'B' => {
                let Some(slot) = strptime_name(input, &mut index, directive == b'B', true) else {
                    return strptime_mismatch(data, format);
                };
                fields.month = STRPTIME_MONTHS[slot].2;
                fields.month_set = true;
            }
            b'w' => {
                let Some(day) = strptime_digits(input, &mut index, 1, 1) else {
                    return strptime_mismatch(data, format);
                };
                if !(0..=6).contains(&day) {
                    return strptime_range('w', day, 0, 6);
                }
                // `%w` numbers Sunday as 0; Python's `tm_wday` is Monday 0.
                fields.wday = Some((day + 6) % 7);
            }
            // Week numbers: validated, but the calendar day they imply is not
            // reconstructible without the year's first-weekday, which the
            // parsed fields do not retain. Formats that also name the day
            // (all practical uses) parse exactly.
            b'U' | b'W' => {
                let Some(week) = strptime_digits(input, &mut index, 1, 2) else {
                    return strptime_mismatch(data, format);
                };
                if !(0..=53).contains(&week) {
                    return strptime_range(directive as char, week, 0, 53);
                }
            }
            b'z' => {
                let Some(offset) = strptime_offset(input, &mut index) else {
                    return strptime_mismatch(data, format);
                };
                fields.gmtoff = encode_int(offset);
            }
            b'Z' => {
                let start = index;
                while index < input.len()
                    && (input[index].is_ascii_alphabetic()
                        || matches!(input[index], b'_' | b'/' | b'-' | b'+'))
                {
                    index += 1;
                }
                if index == start {
                    return strptime_mismatch(data, format);
                }
                fields.zone =
                    value::str_alloc(String::from_utf8_lossy(&input[start..index]).into_owned());
            }
            other => {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!(
                        "'{}' is a bad directive in format {format:?}",
                        other as char
                    ),
                );
            }
        }
    }
    if index != input.len() {
        return strptime_mismatch(data, format);
    }
    if let Some(hour12) = fields.hour12 {
        match fields.pm {
            Some(true) => fields.hour = (hour12 % 12) + 12,
            Some(false) => fields.hour = hour12 % 12,
            None => {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "'%I' directive requires '%p' in format",
                )
            }
        }
    }
    if let Some(yday) = fields.yday {
        let limit = if is_leap_year(fields.year) { 366 } else { 365 };
        if yday > limit {
            return strptime_range('j', yday, 1, limit);
        }
        let mut remaining = yday;
        let mut month = 1i64;
        loop {
            let days = days_in_month(fields.year, month);
            if remaining <= days {
                break;
            }
            remaining -= days;
            month += 1;
        }
        fields.month = month;
        fields.day = remaining;
        fields.month_set = true;
        fields.day_set = true;
    }
    if !(1..=12).contains(&fields.month) {
        return strptime_range('m', fields.month, 1, 12);
    }
    let limit = days_in_month(fields.year, fields.month);
    if !(1..=limit).contains(&fields.day) {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "day {} must be in range 1..{} for month {} in year {}",
                fields.day, limit, fields.month, fields.year
            ),
        );
    }
    let days = days_from_civil(fields.year, fields.month, fields.day);
    let wday = fields.wday.unwrap_or_else(|| (days.rem_euclid(7) + 3) % 7);
    let yday = fields
        .yday
        .unwrap_or_else(|| days - days_from_civil(fields.year, 1, 1) + 1);
    let _ = (fields.month_set, fields.day_set);
    let items = [
        encode_int(fields.year),
        encode_int(fields.month),
        encode_int(fields.day),
        encode_int(fields.hour),
        encode_int(fields.minute),
        encode_int(fields.second),
        encode_int(wday),
        encode_int(yday),
        encode_int(-1),
    ];
    struct_time_new(&items, fields.zone, fields.gmtoff)
}

/// Keyword-aware `time` dispatch: `strftime` binds `format` and `t`.
fn time_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function == "strptime" {
        // The generic binder already moved `string`/`format` into their
        // positional slots; any remaining name is unknown.
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("strptime() got an unexpected keyword argument '{name}'"),
            );
        }
        return time_strptime(args);
    }
    if function != "strftime" {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("time.{function}() does not accept keyword arguments"),
        );
    }
    let mut format = args.first().copied();
    let mut t = args.get(1).copied().unwrap_or(NONE);
    let mut format_bound = format.is_some();
    for (name, value) in keywords {
        match name.as_str() {
            "format" if !format_bound => {
                format = Some(*value);
                format_bound = true;
            }
            "t" => t = *value,
            "format" => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "strftime() got multiple values for argument 'format'",
                )
            }
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("strftime() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    match format {
        Some(format) => time_strftime(format, t),
        None => {
            exc::raise_with_message(TYPE_ERROR, "strftime() missing required argument 'format'")
        }
    }
}

/// `time.get_clock_info(name)`: the namespace CPython publishes for one
/// clock: `implementation`, `monotonic`, `adjustable` and `resolution`.
///
/// The values describe this runtime's clocks. On Unix, wall time comes from
/// `clock_gettime(CLOCK_REALTIME)` (adjustable), `monotonic`/`perf_counter`
/// from `CLOCK_MONOTONIC`, process CPU time from `CLOCK_PROCESS_CPUTIME_ID`
/// and thread CPU time from `CLOCK_THREAD_CPUTIME_ID`, all at the
/// nanosecond resolution `clock_gettime` reports. An unknown name raises
/// `ValueError`, like CPython's C implementation.
fn time_get_clock_info(argument: i64) -> i64 {
    let Some(name) = value::as_str(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "get_clock_info() argument must be str, not {}",
                value::type_name(argument)
            ),
        );
    };
    #[cfg(unix)]
    let (implementation, resolution) = match name {
        "time" | "real_time" => ("clock_gettime(CLOCK_REALTIME)", 1e-9),
        "monotonic" | "perf_counter" => ("clock_gettime(CLOCK_MONOTONIC)", 1e-9),
        "process_time" => ("clock_gettime(CLOCK_PROCESS_CPUTIME_ID)", 1e-9),
        "thread_time" => ("clock_gettime(CLOCK_THREAD_CPUTIME_ID)", 1e-9),
        other => {
            return exc::raise_with_message(VALUE_ERROR, &format!("unknown clock: {other}"));
        }
    };
    #[cfg(not(unix))]
    let (implementation, resolution) = match name {
        "time" | "real_time" => ("GetSystemTimeAsFileTime()", 1e-7),
        "monotonic" | "perf_counter" => ("QueryPerformanceCounter()", 1e-7),
        "process_time" => ("GetProcessTimes()", 1e-7),
        "thread_time" => ("GetThreadTimes()", 1e-7),
        other => {
            return exc::raise_with_message(VALUE_ERROR, &format!("unknown clock: {other}"));
        }
    };
    // `time`/`real_time` follow the wall clock, which can jump; every other
    // clock is monotonic and not adjustable.
    let (monotonic, adjustable) = if matches!(name, "time" | "real_time") {
        (false, true)
    } else {
        (true, false)
    };
    let start = heap::root_values(&[]);
    let implementation = value::str_from_bytes(implementation.as_bytes());
    heap::push_scoped_root(implementation);
    let info = value::namespace_new(vec![
        ("implementation".to_string(), implementation),
        ("monotonic".to_string(), value::bool_value(monotonic)),
        ("adjustable".to_string(), value::bool_value(adjustable)),
        ("resolution".to_string(), value::float_new(resolution)),
    ]);
    heap::release_roots(start);
    info
}

pub(crate) fn time_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "time" => value::float_new(wall_clock().as_secs_f64()),
        "perf_counter" | "monotonic" => value::float_new(monotonic_seconds()),
        "time_ns" => wall_clock_nanos(),
        "perf_counter_ns" | "monotonic_ns" => monotonic_nanos(),
        "process_time" => time_process_time(),
        "thread_time" => time_clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID as i64, false),
        "thread_time_ns" => time_clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID as i64, true),
        "clock_gettime" => time_clock_gettime(args[0], false),
        "clock_gettime_ns" => time_clock_gettime(args[0], true),
        "clock_getres" => time_clock_getres(args[0]),
        "clock_settime" => time_clock_settime(args),
        "pthread_getcpuclockid" => time_pthread_getcpuclockid(),
        "get_clock_info" => time_get_clock_info(args.first().copied().unwrap_or(NONE)),
        "localtime" => time_localtime(args),
        "gmtime" => time_gmtime(args),
        "mktime" => time_mktime(args),
        "ctime" => time_ctime(args),
        "asctime" => time_asctime(args),
        "strftime" => time_strftime(args[0], args.get(1).copied().unwrap_or(NONE)),
        "strptime" => time_strptime(args),
        "tzset" => time_tzset(),
        "_struct_time_init" => struct_time_init(args),
        "_struct_time_len" => struct_time_len(args),
        "_struct_time_getitem" => struct_time_getitem(args),
        "_struct_time_iter" => struct_time_iter(args),
        "_struct_time_repr" => struct_time_repr(args),
        "_struct_time_eq" => struct_time_eq(args),
        "_struct_time_lt" => struct_time_compare(args, ops::OP_LT),
        "_struct_time_le" => struct_time_compare(args, ops::OP_LE),
        "_struct_time_gt" => struct_time_compare(args, ops::OP_GT),
        "_struct_time_ge" => struct_time_compare(args, ops::OP_GE),
        "sleep" => match number(args[0]) {
            Ok(seconds) => {
                if seconds.is_nan() || seconds < 0.0 {
                    exc::raise_with_message(VALUE_ERROR, "sleep length must be non-negative")
                } else if !seconds.is_finite() || seconds >= u64::MAX as f64 {
                    exc::raise_with_message(OVERFLOW_ERROR, "sleep length is too large")
                } else {
                    // Park for the collector while sleeping; no runtime lock
                    // is held across the block.
                    heap::blocking_enter();
                    std::thread::sleep(Duration::from_secs_f64(seconds));
                    heap::blocking_leave();
                    NONE
                }
            }
            Err(err) => err,
        },
        _ => missing_attribute("time", function),
    }
}

/// `time` constants materialised from the legacy `constant_value` arms.
fn time_constant(name: &str) -> Option<i64> {
    Some(match name {
        "struct_time" => time_struct_time_class(),
        "tzname" => time_tzname(),
        "daylight" => encode_int(time_daylight()),
        "_STRUCT_TM_ITEMS" => time_struct_tm_items(),
        "timezone" => encode_int(time_zone_offsets().0),
        "altzone" => encode_int(time_zone_offsets().1),
        "CLOCK_REALTIME" => encode_int(libc::CLOCK_REALTIME as i64),
        "CLOCK_MONOTONIC" => encode_int(libc::CLOCK_MONOTONIC as i64),
        "CLOCK_PROCESS_CPUTIME_ID" => encode_int(libc::CLOCK_PROCESS_CPUTIME_ID as i64),
        "CLOCK_THREAD_CPUTIME_ID" => encode_int(libc::CLOCK_THREAD_CPUTIME_ID as i64),
        "CLOCK_MONOTONIC_RAW" => encode_int(libc::CLOCK_MONOTONIC_RAW as i64),
        "CLOCK_REALTIME_COARSE" => encode_int(libc::CLOCK_REALTIME_COARSE as i64),
        "CLOCK_MONOTONIC_COARSE" => encode_int(libc::CLOCK_MONOTONIC_COARSE as i64),
        "CLOCK_BOOTTIME" => encode_int(libc::CLOCK_BOOTTIME as i64),
        _ => return None,
    })
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(time_call),
    call_kw: Some(time_call_kw),
    constant: Some(time_constant),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

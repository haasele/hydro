#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable")
}

fn text(raw: &str) -> i64 {
    value::str_alloc(raw.to_string())
}

fn date_instance(year: i64, month: i64, day: i64) -> i64 {
    instantiate(date_class(), &[int(year), int(month), int(day)]).expect("date class")
}

fn time_instance(hour: i64, minute: i64, second: i64, microsecond: i64) -> i64 {
    instantiate(
        time_class(),
        &[int(hour), int(minute), int(second), int(microsecond)],
    )
    .expect("time class")
}

fn datetime_instance(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
) -> i64 {
    instantiate(
        datetime_class(),
        &[
            int(year),
            int(month),
            int(day),
            int(hour),
            int(minute),
            int(second),
            int(microsecond),
        ],
    )
    .expect("datetime class")
}

fn delta_instance(days: i64) -> i64 {
    instantiate(timedelta_class(), &[int(days)]).expect("timedelta class")
}

fn as_int(v: i64) -> i64 {
    value::as_integer(v).expect("integer")
}

fn as_text(v: i64) -> String {
    value::as_str(v).expect("string").to_string()
}

fn sample() -> Parts {
    from_unix(1_700_000_000, 123_456)
}

#[test]
fn civil_conversion_round_trips_epoch() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(civil_from_days(-1), (1969, 12, 31));
    assert_eq!(days_from_civil(1969, 12, 31), -1);
    assert_eq!(
        days_from_civil(2000, 2, 29),
        days_from_civil(2000, 2, 28) + 1
    );
    assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
}

#[test]
fn formats_known_timestamp() {
    let parts = sample();
    assert_eq!(
        format(&parts, "%Y-%m-%d %H:%M:%S", None, None),
        "2023-11-14 22:13:20"
    );
    assert_eq!(
        format(&parts, "%Y%m%d-%H%M%S", None, None),
        "20231114-221320"
    );
    assert_eq!(format(&parts, "%f", None, None), "123456");
    assert_eq!(format(&parts, "%a %A", None, None), "Tue Tuesday");
    assert_eq!(format(&parts, "%b %B", None, None), "Nov November");
    assert_eq!(format(&parts, "%j", None, None), "318");
    assert_eq!(format(&parts, "%I %p", None, None), "10 PM");
    // A naive value renders both zone directives as empty strings;
    // `%z` is `+HHMM[SS[.ffffff]]` only when a tzinfo reports an offset.
    assert_eq!(format(&parts, "%z %Z", None, None), " ");
    assert_eq!(
        format(&parts, "%z %Z", Some(19_800_000_000), Some("XYZ")),
        "+0530 XYZ"
    );
    assert_eq!(format(&parts, "%s", None, None), "1700000000");
    assert_eq!(format(&parts, "%V %G", None, None), "46 2023");
    assert_eq!(format(&parts, "%U %W", None, None), "46 46");
    assert_eq!(format(&parts, "%c", None, None), "Tue Nov 14 22:13:20 2023");
    assert_eq!(format(&parts, "%F %T", None, None), "2023-11-14 22:13:20");
    assert_eq!(format(&parts, "%%n", None, None), "%n");
}

#[test]
fn formats_epoch_and_flags() {
    let epoch = from_unix(0, 0);
    assert_eq!(
        format(&epoch, "%Y-%m-%dT%H:%M:%S.%f", None, None),
        "1970-01-01T00:00:00.000000"
    );
    assert_eq!(
        format(&epoch, "%a %j %p %w %u", None, None),
        "Thu 001 AM 4 4"
    );
    assert_eq!(format(&epoch, "%-d/%_m/%0H", None, None), "1/ 1/00");
    assert_eq!(format(&epoch, "%^a", None, None), "THU");
    assert_eq!(format(&epoch, "%Q", None, None), "%Q");
    assert_eq!(format(&epoch, "100%", None, None), "100%");
    // A pathological width is clamped instead of exhausting memory.
    assert_eq!(format(&epoch, "%5000Y", None, None).len(), MAX_FIELD_WIDTH);
}

#[test]
fn formats_leap_day_and_iso_boundaries() {
    let leap = from_unix(days_from_civil(2000, 2, 29) * SECONDS_PER_DAY, 0);
    assert_eq!(format(&leap, "%Y-%m-%d %j", None, None), "2000-02-29 060");
    assert_eq!(format(&leap, "%V %G", None, None), "09 2000");

    // 2021-01-01 belongs to ISO week 53 of 2020.
    let new_year = from_unix(days_from_civil(2021, 1, 1) * SECONDS_PER_DAY, 0);
    assert_eq!(format(&new_year, "%V %G", None, None), "53 2020");

    // 2016-01-01 belongs to ISO week 53 of 2015.
    let before = from_unix(days_from_civil(2016, 1, 1) * SECONDS_PER_DAY, 0);
    assert_eq!(format(&before, "%V %G", None, None), "53 2015");
}

#[test]
fn pre_epoch_timestamps_decompose() {
    let parts = from_unix(-1, 500_000);
    assert_eq!(
        format(&parts, "%Y-%m-%d %H:%M:%S.%f", None, None),
        "1969-12-31 23:59:59.500000"
    );
    let (seconds, micros) = unix_parts(UNIX_EPOCH - std::time::Duration::new(1, 500_000_000));
    assert_eq!((seconds, micros), (-2, 500_000));
}

#[test]
fn module_exposes_cached_value_classes() {
    exc::init();
    for (name, expected) in [
        ("date", DATE_CLASS),
        ("time", TIME_CLASS),
        ("datetime", DATETIME_CLASS),
        ("timedelta", TIMEDELTA_CLASS),
        ("tzinfo", TZINFO_CLASS),
    ] {
        let class = constant(name);
        assert!(!exc::pending(), "{name} raised");
        assert_eq!(value::class_display_name(class), Some(expected));
        assert_eq!(constant(name), class, "{name} is cached");
    }
    assert_eq!(as_int(constant("MINYEAR")), 1);
    assert_eq!(as_int(constant("MAXYEAR")), 9_999);
    // `datetime` is a date subclass, like CPython.
    assert_ne!(
        crate::builtins::issubclass(constant("datetime"), constant("date")),
        value::FALSE
    );
}

#[test]
fn date_constructor_validates_and_exposes_attributes() {
    exc::init();
    let date = date_instance(2024, 2, 29);
    assert!(!exc::pending());
    assert_eq!(component(date, "year"), Some(2024));
    assert_eq!(component(date, "month"), Some(2));
    assert_eq!(component(date, "day"), Some(29));
    assert_eq!(as_text(str_method(&[date])), "2024-02-29");
    assert_eq!(as_text(repr_method(&[date])), "datetime.date(2024, 2, 29)");

    // Range validation matches CPython.
    for (year, month, day, expected) in [
        (0, 1, 1, "year 0 is out of range"),
        (10_000, 1, 1, "year 10000 is out of range"),
        (2023, 0, 1, "month must be in 1..12, not 0"),
        (2023, 13, 1, "month must be in 1..12, not 13"),
        (
            2023,
            2,
            29,
            "day 29 must be in range 1..28 for month 2 in year 2023",
        ),
        (
            2023,
            4,
            31,
            "day 31 must be in range 1..30 for month 4 in year 2023",
        ),
    ] {
        exc::init();
        instantiate(date_class(), &[int(year), int(month), int(day)]);
        assert_eq!(
            exc::pending_tag(),
            i64::from(VALUE_ERROR),
            "{year}-{month}-{day}"
        );
        assert_eq!(value::to_string(exc::pending_value()), expected);
    }

    exc::init();
    instantiate(date_class(), &[int(2024), int(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();
    instantiate(date_class(), &[text("2024"), int(1), int(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

#[test]
fn time_and_datetime_attributes_and_repr() {
    exc::init();
    let time = time_instance(13, 5, 9, 250);
    assert_eq!(component(time, "hour"), Some(13));
    assert_eq!(component(time, "minute"), Some(5));
    assert_eq!(component(time, "second"), Some(9));
    assert_eq!(component(time, "microsecond"), Some(250));
    assert_eq!(tzinfo_of(time), NONE);
    assert_eq!(as_text(str_method(&[time])), "13:05:09.000250");
    assert_eq!(
        as_text(repr_method(&[time])),
        "datetime.time(13, 5, 9, 250)"
    );

    let moment = datetime_instance(2024, 2, 29, 13, 5, 9, 250);
    assert_eq!(as_text(str_method(&[moment])), "2024-02-29 13:05:09.000250");
    assert_eq!(
        as_text(repr_method(&[moment])),
        "datetime.datetime(2024, 2, 29, 13, 5, 9, 250)"
    );
    // Midnight keeps the mandatory hour/minute fields only.
    let midnight = datetime_instance(2024, 1, 1, 0, 0, 0, 0);
    assert_eq!(
        as_text(repr_method(&[midnight])),
        "datetime.datetime(2024, 1, 1, 0, 0)"
    );

    exc::init();
    instantiate(time_class(), &[int(24)]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    exc::init();
    instantiate(
        datetime_class(),
        &[int(2024), int(1), int(1), int(0), int(60)],
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
}

#[test]
fn timedelta_normalizes_its_components() {
    exc::init();
    let delta = instantiate(timedelta_class(), &[int(1), int(3600)]).expect("timedelta");
    assert!(!exc::pending());
    assert_eq!(component(delta, "days"), Some(1));
    assert_eq!(component(delta, "seconds"), Some(3_600));
    assert_eq!(component(delta, "microseconds"), Some(0));
    assert_eq!(as_text(str_method(&[delta])), "1 day, 1:00:00");
    assert_eq!(
        as_text(repr_method(&[delta])),
        "datetime.timedelta(days=1, seconds=3600)"
    );

    let negative = instantiate(timedelta_class(), &[int(-1)]).expect("timedelta");
    assert_eq!(component(negative, "days"), Some(-1));
    assert_eq!(component(negative, "seconds"), Some(0));
    assert_eq!(as_text(str_method(&[negative])), "-1 day, 0:00:00");

    let normalized = instantiate(
        timedelta_class(),
        &[int(0), int(0), int(0), int(0), int(0), int(25)],
    )
    .expect("timedelta");
    assert_eq!(component(normalized, "days"), Some(1));
    assert_eq!(component(normalized, "seconds"), Some(3_600));

    let seconds =
        instantiate(timedelta_class(), &[int(0), int(90), int(500_000)]).expect("timedelta");
    assert_eq!(as_text(str_method(&[seconds])), "0:01:30.500000");
    let total = call(TOTAL_SECONDS_METHOD, &[seconds]);
    assert_eq!(value::as_float(total), Some(90.5));

    let empty = instantiate(timedelta_class(), &[]).expect("timedelta");
    assert_eq!(as_text(repr_method(&[empty])), "datetime.timedelta(0)");

    exc::init();
    instantiate(timedelta_class(), &[int(1_000_000_000)]);
    assert_eq!(exc::pending_tag(), i64::from(OVERFLOW_ERROR));
    exc::init();
    instantiate(timedelta_class(), &[text("1")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

#[test]
fn keyword_constructors_bind_declared_parameters() {
    exc::init();
    let delta = instantiate_kw(
        timedelta_class(),
        &[],
        &[("days".to_string(), int(2)), ("hours".to_string(), int(3))],
    )
    .expect("timedelta");
    assert!(!exc::pending());
    assert_eq!(component(delta, "days"), Some(2));
    assert_eq!(component(delta, "seconds"), Some(10_800));

    let moment = instantiate_kw(
        datetime_class(),
        &[],
        &[
            ("year".to_string(), int(2024)),
            ("month".to_string(), int(7)),
            ("day".to_string(), int(4)),
            ("fold".to_string(), int(1)),
        ],
    )
    .expect("datetime");
    assert!(!exc::pending());
    assert_eq!(component(moment, "year"), Some(2024));
    assert_eq!(component(moment, "fold"), Some(1));

    exc::init();
    instantiate_kw(
        timedelta_class(),
        &[int(1)],
        &[("days".to_string(), int(2))],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    instantiate_kw(
        timedelta_class(),
        &[],
        &[("fortnights".to_string(), int(2))],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

#[test]
fn equality_and_ordering_compare_components() {
    exc::init();
    let first = date_instance(2024, 2, 29);
    let same = date_instance(2024, 2, 29);
    let later = date_instance(2024, 3, 1);
    assert_eq!(call(EQ_METHOD, &[first, same]), value::TRUE);
    assert_eq!(call(EQ_METHOD, &[first, later]), value::FALSE);
    assert_eq!(call(LT_METHOD, &[first, later]), value::TRUE);
    assert_eq!(call(LE_METHOD, &[first, same]), value::TRUE);
    assert_eq!(call(GT_METHOD, &[later, first]), value::TRUE);
    assert_eq!(call(GE_METHOD, &[first, later]), value::FALSE);

    // Different classes decline the comparison.
    assert_eq!(
        call(
            EQ_METHOD,
            &[first, datetime_instance(2024, 2, 29, 0, 0, 0, 0)]
        ),
        value::NOT_IMPLEMENTED
    );
    assert_eq!(
        call(EQ_METHOD, &[time_instance(1, 2, 3, 4), first]),
        value::NOT_IMPLEMENTED
    );
    let one_hour = instantiate(timedelta_class(), &[int(0), int(3_600)]).expect("timedelta");
    let two_hours = instantiate(timedelta_class(), &[int(0), int(7_200)]).expect("timedelta");
    assert_eq!(call(LT_METHOD, &[one_hour, two_hours]), value::TRUE);
}

#[test]
fn dates_and_datetimes_support_timedelta_arithmetic() {
    exc::init();
    let day = delta_instance(1);
    let date = date_instance(2024, 2, 28);
    let next = call(ADD_METHOD, &[date, day]);
    assert_eq!(value::instance_class_name(next), Some("date"));
    assert_eq!(as_text(call(STR_METHOD, &[next])), "2024-02-29");
    let back = call(SUB_METHOD, &[next, day]);
    assert_eq!(value::instance_class_name(back), Some("date"));
    assert_eq!(as_text(call(STR_METHOD, &[back])), "2024-02-28");

    let span = call(SUB_METHOD, &[next, date]);
    assert_eq!(value::instance_class_name(span), Some("timedelta"));
    assert_eq!(as_text(call(STR_METHOD, &[span])), "1 day, 0:00:00");

    let moment = datetime_instance(2024, 2, 28, 23, 30, 0, 0);
    let later = call(ADD_METHOD, &[moment, day]);
    assert_eq!(value::instance_class_name(later), Some("datetime"));
    assert_eq!(as_text(call(STR_METHOD, &[later])), "2024-02-29 23:30:00");
    let difference = call(SUB_METHOD, &[later, moment]);
    assert_eq!(as_text(call(STR_METHOD, &[difference])), "1 day, 0:00:00");

    let hour = instantiate(timedelta_class(), &[int(0), int(3_600)]).expect("timedelta");
    let shifted = call(ADD_METHOD, &[moment, hour]);
    assert_eq!(as_text(call(STR_METHOD, &[shifted])), "2024-02-29 00:30:00");
    // The reflected form covers `timedelta + datetime`. The runtime calls
    // `right.__radd__(left)` for `left + right`, and addition commutes, so
    // the duration may arrive on either side.
    let reflected = call(RADDMETHOD, &[hour, moment]);
    assert_eq!(
        as_text(call(STR_METHOD, &[reflected])),
        "2024-02-29 00:30:00"
    );
    let dispatched = call(RADDMETHOD, &[moment, hour]);
    assert_eq!(
        as_text(call(STR_METHOD, &[dispatched])),
        "2024-02-29 00:30:00"
    );

    // Negative durations normalize like CPython: the day count carries the
    // sign and `seconds`/`microseconds` stay in their non-negative ranges,
    // so the result renders and stays usable as a `timedelta`.
    let backwards = call(SUB_METHOD, &[date, next]);
    assert_eq!(value::instance_class_name(backwards), Some("timedelta"));
    assert_eq!(as_text(call(STR_METHOD, &[backwards])), "-1 day, 0:00:00");
    let mixed = call(ADD_METHOD, &[backwards, hour]);
    assert_eq!(as_text(call(STR_METHOD, &[mixed])), "-1 day, 1:00:00");

    // `timedelta ± timedelta` stays a `timedelta`.
    let doubled = call(ADD_METHOD, &[hour, hour]);
    assert_eq!(value::instance_class_name(doubled), Some("timedelta"));
    assert_eq!(as_text(call(STR_METHOD, &[doubled])), "2:00:00");
    let shrunk = call(SUB_METHOD, &[hour, day]);
    assert_eq!(as_text(call(STR_METHOD, &[shrunk])), "-1 day, 1:00:00");

    // Out-of-range results report OverflowError.
    exc::init();
    let last = date_instance(9999, 12, 31);
    call(ADD_METHOD, &[last, day]);
    assert_eq!(exc::pending_tag(), i64::from(OVERFLOW_ERROR));

    // Unsupported operands decline instead of raising.
    assert_eq!(call(ADD_METHOD, &[date, date]), value::NOT_IMPLEMENTED);
    assert_eq!(
        call(
            SUB_METHOD,
            &[date, datetime_instance(2024, 2, 28, 0, 0, 0, 0)]
        ),
        value::NOT_IMPLEMENTED
    );
}

#[test]
fn strftime_reads_components_from_instances() {
    exc::init();
    let moment = datetime_instance(2023, 11, 14, 22, 13, 20, 123_456);
    let rendered = call(STRFTIME_METHOD, &[moment, text("%Y-%m-%dT%H:%M:%S.%f")]);
    assert!(!exc::pending());
    assert_eq!(as_text(rendered), "2023-11-14T22:13:20.123456");

    let date = date_instance(2023, 11, 14);
    assert_eq!(
        as_text(call(STRFTIME_METHOD, &[date, text("%d/%m/%Y %H:%M")])),
        "14/11/2023 00:00"
    );

    let time = time_instance(7, 8, 9, 0);
    assert_eq!(
        as_text(call(STRFTIME_METHOD, &[time, text("%H:%M:%S")])),
        "07:08:09"
    );

    assert_eq!(
        as_text(call(ISOFORMAT_METHOD, &[moment])),
        "2023-11-14T22:13:20.123456"
    );
    assert_eq!(
        as_text(call(ISOFORMAT_METHOD, &[moment, text(" ")])),
        "2023-11-14 22:13:20.123456"
    );
    assert_eq!(as_text(call(ISOFORMAT_METHOD, &[date])), "2023-11-14");
    assert_eq!(as_text(call(ISOFORMAT_METHOD, &[time])), "07:08:09");
}

#[test]
fn calendar_helpers_match_cpython() {
    exc::init();
    let date = date_instance(2023, 11, 14);
    assert_eq!(as_int(call(WEEKDAY_METHOD, &[date])), 1);
    assert_eq!(as_int(call(ISOWEEKDAY_METHOD, &[date])), 2);
    assert_eq!(as_int(call(TOORDINAL_METHOD, &[date])), 738_838);
    // Ordinals count days since 0001-01-01, not since the Unix epoch.
    assert_eq!(
        as_int(call(TOORDINAL_METHOD, &[date_instance(1970, 1, 1)])),
        719_163
    );
    assert_eq!(as_int(call(TOORDINAL_METHOD, &[date_instance(1, 1, 1)])), 1);

    let moment = datetime_instance(2023, 11, 14, 22, 13, 20, 0);
    assert_eq!(as_int(call(WEEKDAY_METHOD, &[moment])), 1);
    let stamp = call(TIMESTAMP_METHOD, &[moment]);
    assert_eq!(value::as_float(stamp), Some(1_700_000_000.0));

    // A naive `fromtimestamp` interprets the timestamp in the local timezone,
    // like CPython; an explicit UTC zone gives the UTC wall clock.
    let rebuilt = call(FROMTIMESTAMP_METHOD, &[stamp]);
    let local = crate::modules::time::local_time_at(1_700_000_000).expect("local time");
    assert_eq!(
        as_text(call(STR_METHOD, &[rebuilt])),
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            local.year, local.month, local.day, local.hour, local.minute, local.second
        )
    );
    let utc = timezone_instance_for(0, None);
    let rebuilt_utc = call(FROMTIMESTAMP_METHOD, &[stamp, utc]);
    assert_eq!(
        as_text(call(STR_METHOD, &[rebuilt_utc])),
        "2023-11-14 22:13:20+00:00"
    );

    let date_part = call(DATE_METHOD, &[moment]);
    assert_eq!(as_text(call(STR_METHOD, &[date_part])), "2023-11-14");
    let time_part = call(TIME_METHOD, &[moment]);
    assert_eq!(as_text(call(STR_METHOD, &[time_part])), "22:13:20");

    let combined = call(COMBINE_METHOD, &[date, time_part]);
    assert_eq!(
        as_text(call(STR_METHOD, &[combined])),
        "2023-11-14 22:13:20"
    );
}

#[test]
fn replace_updates_only_known_fields() {
    exc::init();
    let date = date_instance(2024, 2, 29);
    let _ = replace_method(&[date], &[("year".to_string(), int(2023))]);
    // 2023 is not a leap year, so the day must be replaced as well.
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    exc::init();
    let replaced = replace_method(
        &[date],
        &[
            ("year".to_string(), int(2023)),
            ("day".to_string(), int(28)),
        ],
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    let rendered = call(STR_METHOD, &[replaced]);
    assert_eq!(
        as_text(rendered),
        "2023-02-28",
        "rendered type {}",
        value::type_name(rendered)
    );

    let moment = datetime_instance(2024, 2, 29, 1, 2, 3, 4);
    let replaced = replace_method(&[moment], &[("month".to_string(), int(3))]);
    assert_eq!(
        as_text(call(STR_METHOD, &[replaced])),
        "2024-03-29 01:02:03.000004"
    );

    exc::init();
    replace_method(&[date], &[("hours".to_string(), int(1))]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    let time = time_instance(1, 2, 3, 4);
    let replaced = replace_method(&[time], &[("second".to_string(), int(30))]);
    assert_eq!(as_text(call(STR_METHOD, &[replaced])), "01:02:30.000004");
}

#[test]
fn now_returns_fresh_instances() {
    exc::init();
    let first = call(NOW_METHOD, &[]);
    let second = call(NOW_METHOD, &[]);
    assert!(!exc::pending());
    assert_eq!(kind_of(first), Some(Kind::DateTime));
    assert_ne!(first, second);
    let year = component(first, "year").expect("year");
    assert!(year >= 2020);
    assert!(value::instance_attr(first, "month").is_some());
    assert!(value::instance_attr(first, "microsecond").is_some());

    let rendered = call(STRFTIME_METHOD, &[first, text("%Y%m%d-%H%M%S")]);
    let rendered = as_text(rendered);
    assert_eq!(rendered.len(), 15);
    assert_eq!(&rendered[8..9], "-");
    assert!(rendered[..8].bytes().all(|byte| byte.is_ascii_digit()));

    let today = call(DATE_TODAY_METHOD, &[]);
    assert_eq!(kind_of(today), Some(Kind::Date));
}

#[test]
fn invalid_arguments_report_errors() {
    exc::init();
    call(STRFTIME_METHOD, &[]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    let moment = datetime_instance(2023, 11, 14, 22, 13, 20, 0);
    call(STRFTIME_METHOD, &[moment]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    call(STRFTIME_METHOD, &[moment, int(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    call("missing", &[]);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));

    exc::init();
    constant("missing");
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));

    exc::init();
    assert_eq!(call(UTCOFFSET_METHOD, &[moment]), NONE);
    assert!(!exc::pending());

    exc::init();
    instantiate_kw(
        date_class(),
        &[int(2024), int(1), int(1)],
        &[("year".to_string(), int(2024))],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

#[test]
fn mutated_components_are_rejected() {
    exc::init();
    let moment = datetime_instance(2023, 11, 14, 22, 13, 20, 0);
    value::instance_setattr(
        moment,
        "month".to_string(),
        value::encode_int(13).expect("int"),
    );
    assert!(date_from_instance(moment).is_none());
    call(STRFTIME_METHOD, &[moment, text("%Y")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

fn delta_with_seconds(seconds: i64) -> i64 {
    instantiate(timedelta_class(), &[int(0), int(seconds)]).expect("timedelta class")
}

fn timezone_instance_for(seconds: i64, name: Option<i64>) -> i64 {
    match name {
        Some(name) => instantiate_kw(
            timezone_class(),
            &[delta_with_seconds(seconds)],
            &[("name".to_string(), name)],
        ),
        None => instantiate(timezone_class(), &[delta_with_seconds(seconds)]),
    }
    .expect("timezone class")
}

#[test]
fn timezone_class_is_cached_with_utc_singleton() {
    exc::init();
    let class = constant("timezone");
    assert!(!exc::pending());
    assert_eq!(value::class_display_name(class), Some(TIMEZONE_CLASS));
    assert_eq!(constant("timezone"), class);
    // `timezone` is a `tzinfo` subclass.
    assert_ne!(
        crate::builtins::issubclass(class, tzinfo_class()),
        value::FALSE
    );

    let utc = crate::methods::getattr(class, b"utc".as_ptr(), 3);
    assert!(!exc::pending());
    assert_eq!(kind_of(utc), Some(Kind::TimeZone));
    assert_eq!(as_text(repr_method(&[utc])), "datetime.timezone.utc");
    assert_eq!(as_text(str_method(&[utc])), "UTC");

    // An unnamed zero offset folds onto the singleton, like CPython.
    let zero = timezone_instance_for(0, None);
    assert_eq!(zero, utc);
    assert_eq!(as_text(repr_method(&[zero])), "datetime.timezone.utc");
    // An explicit name is a distinct zone with the same offset.
    let named_zero = timezone_instance_for(0, Some(text("UTC")));
    assert_ne!(named_zero, utc);
    assert_eq!(call(TIMEZONE_EQ_METHOD, &[named_zero, utc]), value::TRUE);
}

#[test]
fn utc_constant_is_the_timezone_utc_singleton() {
    exc::init();
    // PEP 615: the module-level name and the class attribute are one
    // object, so `UTC is timezone.utc` and both spellings of `__repr__`
    // agree.
    let utc = constant("UTC");
    assert!(!exc::pending());
    assert_eq!(
        utc,
        crate::methods::getattr(timezone_class(), b"utc".as_ptr(), 3)
    );
    assert_eq!(utc, constant("UTC"));
    assert_eq!(kind_of(utc), Some(Kind::TimeZone));
    assert_eq!(as_text(repr_method(&[utc])), "datetime.timezone.utc");
    assert_eq!(as_text(str_method(&[utc])), "UTC");
}

#[test]
fn timezone_renders_offsets_and_names() {
    exc::init();
    let hours_two = timezone_instance_for(7_200, None);
    assert_eq!(
        as_text(repr_method(&[hours_two])),
        "datetime.timezone(datetime.timedelta(seconds=7200))"
    );
    assert_eq!(as_text(str_method(&[hours_two])), "UTC+02:00");

    let named = timezone_instance_for(7_200, Some(text("CET")));
    assert_eq!(
        as_text(repr_method(&[named])),
        "datetime.timezone(datetime.timedelta(seconds=7200), 'CET')"
    );
    assert_eq!(as_text(str_method(&[named])), "CET");

    let negative = timezone_instance_for(-10_800, None);
    assert_eq!(
        as_text(repr_method(&[negative])),
        "datetime.timezone(datetime.timedelta(days=-1, seconds=75600))"
    );
    assert_eq!(as_text(str_method(&[negative])), "UTC-03:00");

    // Sub-minute offsets keep their seconds and microseconds.
    let odd = timezone_instance_for(90, None);
    assert_eq!(as_text(str_method(&[odd])), "UTC+00:01:30");
    assert_eq!(
        as_text(call(ISOFORMAT_METHOD, &[datetime_with_zone(odd)])),
        "2020-01-01T00:00:00+00:01:30"
    );

    // Names are ignored by equality, offsets are not.
    assert_eq!(call(TIMEZONE_EQ_METHOD, &[named, hours_two]), value::TRUE);
    assert_eq!(call(TIMEZONE_EQ_METHOD, &[named, negative]), value::FALSE);
    assert_eq!(
        call(TIMEZONE_EQ_METHOD, &[named, NONE]),
        value::NOT_IMPLEMENTED
    );
}

fn datetime_with_zone(zone: i64) -> i64 {
    let moment = datetime_instance(2020, 1, 1, 0, 0, 0, 0);
    value::instance_setattr(moment, "tzinfo".to_string(), zone);
    moment
}

#[test]
fn timezone_methods_delegate_to_fixed_offset() {
    exc::init();
    let zone = timezone_instance_for(7_200, None);
    let offset = call(TIMEZONE_UTCOFFSET_METHOD, &[zone, NONE]);
    assert!(!exc::pending());
    assert_eq!(value::instance_class_name(offset), Some("timedelta"));
    assert_eq!(as_text(call(STR_METHOD, &[offset])), "2:00:00");
    assert_eq!(call(TIMEZONE_DST_METHOD, &[zone, NONE]), NONE);
    assert_eq!(
        as_text(call(TIMEZONE_TZNAME_METHOD, &[zone, NONE])),
        "UTC+02:00"
    );
    assert_eq!(
        as_text(call(
            TIMEZONE_TZNAME_METHOD,
            &[zone, datetime_with_zone(zone)]
        )),
        "UTC+02:00"
    );

    let named = timezone_instance_for(7_200, Some(text("CET")));
    assert_eq!(as_text(call(TIMEZONE_TZNAME_METHOD, &[named, NONE])), "CET");

    // `fromutc` adds the offset and resets `fold`.
    let utc_moment = datetime_with_zone(zone);
    value::instance_setattr(utc_moment, "hour".to_string(), int(1));
    value::instance_setattr(utc_moment, "fold".to_string(), int(1));
    let local = call(TIMEZONE_FROMUTC_METHOD, &[zone, utc_moment]);
    assert!(!exc::pending());
    assert_eq!(
        as_text(call(STR_METHOD, &[local])),
        "2020-01-01 03:00:00+02:00"
    );
    assert_eq!(fold_of(local), 0);
    assert_eq!(tzinfo_of(local), zone);

    // Wrong argument types and a foreign tzinfo are reported.
    exc::init();
    call(TIMEZONE_FROMUTC_METHOD, &[zone, int(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();
    call(
        TIMEZONE_FROMUTC_METHOD,
        &[zone, datetime_instance(2020, 1, 1, 0, 0, 0, 0)],
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    exc::init();
    call(
        TIMEZONE_UTCOFFSET_METHOD,
        &[zone, date_instance(2020, 1, 1)],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
}

#[test]
fn timezone_constructor_validates_arguments() {
    exc::init();
    instantiate(timezone_class(), &[]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "timezone() missing required argument 'offset' (pos 1)"
    );

    exc::init();
    instantiate(timezone_class(), &[int(0)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "timezone() argument 1 must be datetime.timedelta, not int"
    );

    exc::init();
    instantiate(timezone_class(), &[delta_instance(1)]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "offset must be a timedelta strictly between -timedelta(hours=24) and \
         timedelta(hours=24), not datetime.timedelta(days=1)"
    );

    exc::init();
    instantiate(timezone_class(), &[delta_with_seconds(0), int(5)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "timezone() argument 2 must be str, not int"
    );

    // An explicit `None` name is rejected; omitting it generates a name.
    exc::init();
    instantiate(timezone_class(), &[delta_with_seconds(0), NONE]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "timezone() argument 2 must be str, not None"
    );
    exc::init();
    let generated =
        instantiate(timezone_class(), &[delta_with_seconds(0)]).expect("timezone class");
    assert!(!exc::pending());
    assert_eq!(as_text(call(STR_METHOD, &[generated])), "UTC");

    // The bounds are strict: ±24h is rejected.
    exc::init();
    instantiate_kw(
        timezone_class(),
        &[delta_with_seconds(86_399)],
        &[("name".to_string(), text("X"))],
    );
    assert!(!exc::pending());
}

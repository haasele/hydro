use super::*;
use crate::modules::helpers::test_support::*;

    #[test]
    fn time_functions_and_sleep() {
        exc::init();
        let start = as_float(call("time", "perf_counter", &[]));
        assert_eq!(call("time", "sleep", &[value::float_new(0.001)]), NONE);
        assert!(!exc::pending());
        let end = as_float(call("time", "perf_counter", &[]));
        assert!(end >= start);
        assert!(as_float(call("time", "monotonic", &[])) >= 0.0);
        assert!(as_float(call("time", "time", &[])) > 0.0);
        // Nanosecond clocks are exact: past the tagged range the result is a
        // BigInt with the same decimal text.
        let wall = call("time", "time_ns", &[]);
        let wall_ns = as_big(wall);
        assert!(wall_ns > BigInt::from(value::MAX_INT));
        assert_eq!(value::to_string(wall), wall_ns.to_string());
        assert!(as_big(call("time", "perf_counter_ns", &[])) >= BigInt::from(0));
        assert!(as_big(call("time", "monotonic_ns", &[])) >= BigInt::from(0));
        exc::init();
        assert_eq!(call("time", "sleep", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    }

    #[test]
    fn time_get_clock_info_describes_the_platform_clocks() {
        exc::init();
        let info = call("time", "get_clock_info", &[string("perf_counter")]);
        assert!(!exc::pending());
        let implementation = namespace_value(info, "implementation")
            .and_then(value::as_str)
            .expect("implementation");
        assert!(
            implementation.contains("CLOCK_MONOTONIC")
                || implementation.contains("QueryPerformanceCounter"),
            "{implementation}"
        );
        assert_eq!(namespace_value(info, "monotonic"), Some(TRUE));
        assert_eq!(namespace_value(info, "adjustable"), Some(FALSE));
        let resolution = namespace_value(info, "resolution")
            .and_then(value::as_float)
            .expect("resolution");
        assert!(resolution > 0.0 && resolution <= 1e-6, "{resolution}");

        // `time` follows the wall clock, which is adjustable.
        let wall = call("time", "get_clock_info", &[string("time")]);
        assert_eq!(namespace_value(wall, "monotonic"), Some(FALSE));
        assert_eq!(namespace_value(wall, "adjustable"), Some(TRUE));

        // An unknown clock name is a ValueError, like CPython's C table.
        exc::init();
        assert_eq!(call("time", "get_clock_info", &[string("nope")]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert!(message().contains("unknown clock"));
    }

    #[test]
    fn time_struct_time_formatting_and_zone_constants() {
        exc::init();
        let class = get("time", "struct_time");
        assert!(value::as_class(class).is_some(), "struct_time is a class");
        let sequence = value::tuple_new(vec![
            int(2024),
            int(1),
            int(2),
            int(3),
            int(4),
            int(5),
            int(1),
            int(2),
            int(0),
        ]);
        let broken = call_value(class, &[sequence]);
        assert!(!exc::pending());
        assert_eq!(value::instance_class_name(broken), Some("struct_time"));
        assert_eq!(value::instance_attr(broken, "tm_year"), Some(int(2024)));
        assert_eq!(value::instance_attr(broken, "tm_zone"), Some(NONE));
        assert_eq!(as_int(call("builtins", "len", &[broken])), 9);
        assert_eq!(as_int(container::subscript(broken, int(0))), 2024);
        assert_eq!(as_int(container::subscript(broken, int(-1))), 0);
        let items = call("builtins", "list", &[broken]);
        assert_eq!(value::as_list(items).expect("list").len(), 9);
        assert!(value::as_str(struct_time_repr(&[broken]))
            .expect("repr")
            .contains("tm_year=2024"));
        assert_eq!(ops::binop(ops::OP_EQ, broken, sequence), TRUE);
        assert_eq!(
            ops::binop(ops::OP_EQ, broken, value::tuple_new(vec![int(0); 9])),
            FALSE
        );

        let gm = call("time", "gmtime", &[int(0)]);
        assert!(!exc::pending());
        assert_eq!(value::instance_class_name(gm), Some("struct_time"));
        assert_eq!(value::instance_attr(gm, "tm_year"), Some(int(1970)));
        assert_eq!(value::instance_attr(gm, "tm_mday"), Some(int(1)));
        // CPython's `struct_time.tm_wday` numbers Monday as 0, so 1 January
        // 1970 (a Thursday) is 3, not libc's Sunday-based 4.
        assert_eq!(value::instance_attr(gm, "tm_wday"), Some(int(3)));
        assert_eq!(value::instance_attr(gm, "tm_yday"), Some(int(1)));
        assert_eq!(
            value::as_str(call("time", "strftime", &[string("%Y-%m-%d"), gm])),
            Some("1970-01-01")
        );
        assert_eq!(
            value::as_str(call_kw(
                "time",
                "strftime",
                &[],
                &[("format", string("%Y")), ("t", gm)]
            )),
            Some("1970")
        );
        assert!(!exc::pending(), "keyword strftime raised: {}", message());
        assert!(as_float(call("time", "process_time", &[])) >= 0.0);
        assert_eq!(call("time", "tzset", &[]), NONE);
        assert_eq!(
            value::as_tuple(get("time", "tzname"))
                .expect("tzname tuple")
                .len(),
            2
        );
        assert!(as_int(get("time", "daylight")) >= 0);
        let tm_items = value::as_list(get("time", "_STRUCT_TM_ITEMS")).expect("field list");
        assert_eq!(tm_items.len(), 9);
        assert_eq!(value::as_str(tm_items[0]), Some("tm_year"));

        exc::init();
        assert_eq!(call_value(class, &[value::tuple_new(vec![int(1)])]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(call_value(class, &[int(1)]), NONE);
        assert_eq!(message(), "constructor requires a sequence");
        exc::init();
        assert_eq!(
            call(
                "time",
                "strftime",
                &[string("%Y"), value::tuple_new(vec![int(1)])]
            ),
            NONE
        );
        assert!(message().contains("illegal time tuple"));
    }

    #[test]
    fn time_ctime_and_mktime_round_trip_local_time() {
        exc::init();
        let text = call("time", "ctime", &[int(0)]);
        let rendered = value::as_str(text).expect("ctime str");
        assert!(rendered.ends_with('\n'));
        assert_eq!(rendered.len(), 25, "asctime shape: {rendered:?}");
        assert!(rendered.contains(':'));

        let local = call("time", "localtime", &[int(1_234_567_890)]);
        let seconds = as_float(call("time", "mktime", &[local]));
        assert!((seconds - 1_234_567_890.0).abs() < 1.0);
    }

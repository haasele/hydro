//! `datetime` stdlib module spec.

use super::super::prelude::*;

/// `datetime`: the `date`/`time`/`datetime`/`timedelta`/`tzinfo` classes plus
/// the constructors and methods the runtime exposes as native functions.
///
/// The class names are constants (`Type::Any`); the internal entries are the
/// `FunctionBody::Native` names their method tables carry, so the runtime's
/// arity validation knows every one of them. `_datetime_replace` takes
/// arbitrary keyword names (`replace(year=..., tzinfo=...)`), which is why it
/// is the one `kw_dynamic` entry.
pub(crate) static DATETIME_FUNCTIONS: [FunctionSpec; 63] = [
        // Class-level constructors (`@staticmethod`s in CPython).
        kw("_datetime_now", 0, 1, Type::Any, &["tz"]),
        f("_datetime_utcnow", 0, 0, Type::Any),
        f("_date_today", 0, 0, Type::Any),
        f("_datetime_today", 0, 0, Type::Any),
        kw(
            "_datetime_fromtimestamp",
            1,
            2,
            Type::Any,
            &["timestamp", "tz"],
        ),
        f("_datetime_combine", 2, 2, Type::Any),
        // Classmethod bodies landed for the date/datetime API.
        f("_date_fromordinal", 1, 1, Type::Any),
        f("_datetime_fromordinal", 1, 1, Type::Any),
        f("_date_fromisocalendar", 3, 3, Type::Any),
        f("_datetime_fromisocalendar", 3, 3, Type::Any),
        f("_date_strptime", 2, 2, Type::Any),
        f("_datetime_strptime", 2, 2, Type::Any),
        f("_date_fromisoformat", 1, 1, Type::Any),
        f("_datetime_fromisoformat", 1, 1, Type::Any),
        f("_time_fromisoformat", 1, 1, Type::Any),
        f("_datetime_isocalendar", 1, 1, Type::Any),
        f("IsoCalendarDate.__repr__", 1, 1, Type::Str),
        f("IsoCalendarDate.__str__", 1, 1, Type::Str),
        // Instance methods.
        f("_datetime_strftime", 2, 2, Type::Str),
        f("_datetime_isoformat", 1, 2, Type::Str),
        f("_datetime_date", 1, 1, Type::Any),
        f("_datetime_time", 1, 1, Type::Any),
        f("_datetime_timetz", 1, 1, Type::Any),
        f("_datetime_timestamp", 1, 1, Type::Float),
        f("_datetime_astimezone", 1, 2, Type::Any),
        f("_datetime_weekday", 1, 1, Type::Int),
        f("_datetime_isoweekday", 1, 1, Type::Int),
        f("_datetime_timetuple", 1, 1, Type::Any),
        f("_datetime_toordinal", 1, 1, Type::Int),
        f("_datetime_total_seconds", 1, 1, Type::Float),
        kw_dynamic("_datetime_replace", 1, 1, Type::Any, &[]),
        f("_datetime_utcoffset", 1, 1, Type::Any),
        f("_datetime_dst", 1, 1, Type::Any),
        f("_datetime_tzname", 1, 1, Type::Any),
        f("_datetime_tzinfo_utcoffset", 1, 2, Type::Any),
        f("_datetime_tzinfo_dst", 1, 2, Type::Any),
        f("_datetime_tzinfo_tzname", 1, 2, Type::Any),
        f("_datetime_tzinfo_fromutc", 2, 2, Type::Any),
        f("_datetime_repr", 1, 1, Type::Str),
        f("_datetime_str", 1, 1, Type::Str),
        // Rich comparisons and arithmetic.
        f("_datetime_eq", 2, 2, Type::Any),
        f("_datetime_hash", 1, 1, Type::Int),
        f("_datetime_lt", 2, 2, Type::Any),
        f("_datetime_le", 2, 2, Type::Any),
        f("_datetime_gt", 2, 2, Type::Any),
        f("_datetime_ge", 2, 2, Type::Any),
        f("_datetime_add", 2, 2, Type::Any),
        f("_datetime_radd", 2, 2, Type::Any),
        f("_datetime_sub", 2, 2, Type::Any),
        // `timedelta` unary and mixed arithmetic. The method table carries the
        // same names, so the runtime's arity validation must know them.
        f("_datetime_td_neg", 1, 1, Type::Any),
        f("_datetime_td_pos", 1, 1, Type::Any),
        f("_datetime_td_abs", 1, 1, Type::Any),
        f("_datetime_td_rsub", 2, 2, Type::Any),
        f("_datetime_td_mul", 2, 2, Type::Any),
        f("_datetime_td_truediv", 2, 2, Type::Any),
        f("_datetime_td_floordiv", 2, 2, Type::Any),
        f("_datetime_td_mod", 2, 2, Type::Any),
        f("_datetime_td_divmod", 2, 2, Type::Any),
        // `datetime.timezone` instance methods (receiver first).
        f("_datetime_timezone_utcoffset", 2, 2, Type::Any),
        f("_datetime_timezone_dst", 2, 2, Type::Any),
        f("_datetime_timezone_tzname", 2, 2, Type::Any),
        f("_datetime_timezone_fromutc", 2, 2, Type::Any),
        f("_datetime_timezone_eq", 2, 2, Type::Any),
];

pub(crate) static DATETIME_CONSTANTS: [ConstantSpec; 10] = [
        c("date", Type::Any),
        c("time", Type::Any),
        c("datetime", Type::Any),
        c("timedelta", Type::Any),
        c("tzinfo", Type::Any),
        // `datetime.timezone`: the fixed-offset `tzinfo` subclass.
        c("timezone", Type::Any),
        // `datetime.UTC` (PEP 615): the very same object as
        // `datetime.timezone.utc`, so `UTC is timezone.utc` holds.
        c("UTC", Type::Any),
        c("MINYEAR", Type::Int),
        c("MAXYEAR", Type::Int),
        c("datetime_CAPI", Type::Any),
];

pub static DATETIME: ModuleSpec = ModuleSpec {
    name: "datetime",
    functions: &DATETIME_FUNCTIONS,
    constants: &DATETIME_CONSTANTS,
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn datetime_value_classes_and_methods_are_registered() {
        for name in ["date", "time", "datetime", "timedelta", "tzinfo"] {
            assert_eq!(
                constant("datetime", name).expect(name).ty,
                Type::Any,
                "datetime.{name} is a class value"
            );
        }
        // Static constructors take no receiver.
        for name in [
            "_datetime_now",
            "_datetime_utcnow",
            "_date_today",
            "_datetime_today",
        ] {
            let spec = function("datetime", name).expect(name);
            assert_eq!(spec.min_args, 0, "{name} is static");
        }
        assert_eq!(
            function("datetime", "_datetime_fromtimestamp")
                .expect("fromtimestamp")
                .max_args,
            2
        );
        assert_eq!(
            function("datetime", "_datetime_combine")
                .expect("combine")
                .min_args,
            2
        );
        // `replace()` is keyword-only and forwards arbitrary names.
        let replace = function("datetime", "_datetime_replace").expect("replace");
        assert_eq!((replace.min_args, replace.max_args), (1, 1));
        assert!(replace.dynamic_keywords);
        // Comparisons/arithmetic take both operands.
        for name in [
            "_datetime_eq",
            "_datetime_lt",
            "_datetime_le",
            "_datetime_gt",
            "_datetime_ge",
            "_datetime_add",
            "_datetime_radd",
            "_datetime_sub",
        ] {
            let spec = function("datetime", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (2, 2), "{name}");
        }
    }
}

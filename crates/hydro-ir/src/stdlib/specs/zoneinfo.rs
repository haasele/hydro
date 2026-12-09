//! `zoneinfo` stdlib module spec.

use super::super::prelude::*;

/// `zoneinfo`: system tzdata-backed `ZoneInfo`.
pub(crate) static ZONEINFO_FUNCTIONS: [FunctionSpec; 10] = [
        f("available_timezones", 0, 0, Type::Set),
        f("reset_tzpath", 0, 1, Type::None),
        f("_zoneinfo_init", 1, 3, Type::None),
        f("_zoneinfo_get_key", 1, 1, Type::Any),
        f("_zoneinfo_utcoffset", 2, 2, Type::Any),
        f("_zoneinfo_dst", 2, 2, Type::Any),
        f("_zoneinfo_tzname", 2, 2, Type::Any),
        f("_zoneinfo_fromutc", 2, 2, Type::Any),
        f("_zoneinfo_str", 1, 1, Type::Str),
        f("_zoneinfo_repr", 1, 1, Type::Str),
];

pub(crate) static ZONEINFO_CONSTANTS: [ConstantSpec; 3] = [
        c("ZoneInfo", Type::Any),
        c("ZoneInfoNotFoundError", Type::Any),
        c("TZPATH", Type::Tuple),
];

pub static ZONEINFO: ModuleSpec = ModuleSpec {
    name: "zoneinfo",
    functions: &ZONEINFO_FUNCTIONS,
    constants: &ZONEINFO_CONSTANTS,
};


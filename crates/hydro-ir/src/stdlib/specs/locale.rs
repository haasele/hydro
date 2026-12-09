//! `locale` stdlib module spec.

use super::super::prelude::*;

/// `locale`: libc-backed locale queries plus the `LC_*` categories.
pub(crate) static LOCALE_FUNCTIONS: [FunctionSpec; 28] = [
        f("setlocale", 1, 2, Type::Str),
        f("getlocale", 0, 1, Type::Tuple),
        f("getpreferredencoding", 0, 1, Type::Str),
        // `localeconv()`: the C locale's numeric/monetary formatting data.
        f("localeconv", 0, 0, Type::Dict),
        f("getencoding", 0, 0, Type::Str),
        f("normalize", 1, 1, Type::Str),
        f("strcoll", 2, 2, Type::Int),
        f("strxfrm", 1, 1, Type::Str),
        // `nl_langinfo(item)`: the locale information string for an item code.
        f("nl_langinfo", 1, 1, Type::Str),
        // `format_string(f, val, grouping=False, monetary=False)`: `%`
        // formatting with the locale's separators.
        kw(
            "format_string",
            2,
            4,
            Type::Str,
            &["f", "val", "grouping", "monetary"],
        ),
        // `currency(val, symbol=True, grouping=False, international=False)`.
        kw(
            "currency",
            1,
            4,
            Type::Str,
            &["val", "symbol", "grouping", "international"],
        ),
        f("bindtextdomain", 1, 2, Type::Any),
        f("textdomain", 0, 1, Type::Any),
        f("gettext", 1, 1, Type::Str),
        f("dgettext", 2, 2, Type::Str),
        f("dcgettext", 2, 3, Type::Str),
        f("_gettext", 1, 1, Type::Str),
        f("_dgettext", 2, 2, Type::Str),
        f("_dcgettext", 2, 3, Type::Str),
        // Numeric/string conversions that honour the current locale.
        kw("atof", 1, 2, Type::Float, &["string", "func"]),
        f("atoi", 1, 1, Type::Int),
        f("str", 1, 1, Type::Str),
        f("delocalize", 1, 1, Type::Str),
        kw(
            "localize",
            1,
            3,
            Type::Str,
            &["string", "grouping", "monetary"],
        ),
        // Locale-name/default resolution helpers.
        kw("getdefaultlocale", 0, 1, Type::Tuple, &["envvars"]),
        kw("_getdefaultlocale", 0, 1, Type::Tuple, &["envvars"]),
        f("_parse_localename", 1, 1, Type::Tuple),
        f("_build_localename", 1, 1, Type::Any),
];

pub(crate) static LOCALE_CONSTANTS: [ConstantSpec; 66] = [
        c("LC_CTYPE", Type::Int),
        c("LC_NUMERIC", Type::Int),
        c("LC_TIME", Type::Int),
        c("LC_COLLATE", Type::Int),
        c("LC_MONETARY", Type::Int),
        c("LC_MESSAGES", Type::Int),
        c("LC_ALL", Type::Int),
        c("Error", Type::Any),
        c("CHAR_MAX", Type::Int),
        // `locale_alias`: the locale-name normalization table.
        c("locale_alias", Type::Any),
        // `locale.ALT_DIGITS`: the `nl_langinfo` item code for the
        // locale-specific alternative digit symbols.
        c("ALT_DIGITS", Type::Int),
        // `nl_langinfo` item codes exported by `_locale` and re-exported by
        // `locale` (`from _locale import *`).
        c("DAY_1", Type::Int),
        c("DAY_2", Type::Int),
        c("DAY_3", Type::Int),
        c("DAY_4", Type::Int),
        c("DAY_5", Type::Int),
        c("DAY_6", Type::Int),
        c("DAY_7", Type::Int),
        c("ABDAY_1", Type::Int),
        c("ABDAY_2", Type::Int),
        c("ABDAY_3", Type::Int),
        c("ABDAY_4", Type::Int),
        c("ABDAY_5", Type::Int),
        c("ABDAY_6", Type::Int),
        c("ABDAY_7", Type::Int),
        c("MON_1", Type::Int),
        c("MON_2", Type::Int),
        c("MON_3", Type::Int),
        c("MON_4", Type::Int),
        c("MON_5", Type::Int),
        c("MON_6", Type::Int),
        c("MON_7", Type::Int),
        c("MON_8", Type::Int),
        c("MON_9", Type::Int),
        c("MON_10", Type::Int),
        c("MON_11", Type::Int),
        c("MON_12", Type::Int),
        c("ABMON_1", Type::Int),
        c("ABMON_2", Type::Int),
        c("ABMON_3", Type::Int),
        c("ABMON_4", Type::Int),
        c("ABMON_5", Type::Int),
        c("ABMON_6", Type::Int),
        c("ABMON_7", Type::Int),
        c("ABMON_8", Type::Int),
        c("ABMON_9", Type::Int),
        c("ABMON_10", Type::Int),
        c("ABMON_11", Type::Int),
        c("ABMON_12", Type::Int),
        c("RADIXCHAR", Type::Int),
        c("THOUSEP", Type::Int),
        c("CRNCYSTR", Type::Int),
        c("D_T_FMT", Type::Int),
        c("D_FMT", Type::Int),
        c("T_FMT", Type::Int),
        c("AM_STR", Type::Int),
        c("PM_STR", Type::Int),
        c("CODESET", Type::Int),
        c("T_FMT_AMPM", Type::Int),
        c("ERA", Type::Int),
        c("ERA_D_FMT", Type::Int),
        c("ERA_D_T_FMT", Type::Int),
        c("ERA_T_FMT", Type::Int),
        c("YESEXPR", Type::Int),
        c("NOEXPR", Type::Int),
        c("_DATE_FMT", Type::Int),
];

pub static LOCALE: ModuleSpec = ModuleSpec {
    name: "locale",
    functions: &LOCALE_FUNCTIONS,
    constants: &LOCALE_CONSTANTS,
};

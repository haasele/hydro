#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn normalized(name: &str) -> String {
    let result = normalize(&[value::str_alloc(name.to_string())]);
    assert!(!exc::pending(), "normalize({name:?}) raised");
    value::as_str(result)
        .map(str::to_string)
        .unwrap_or_else(|| panic!("normalize({name:?}) did not return a str"))
}

#[test]
fn normalize_resolves_alias_encoding_and_modifier_tables() {
    // `test_locale.NormalizeTest`: full alias lookups, `_replace_encoding`
    // through the `encodings.aliases` table, and the `euro` modifier.
    for (input, expected) in [
        ("en", "en_US.ISO8859-1"),
        ("EN", "en_US.ISO8859-1"),
        ("en_US", "en_US.ISO8859-1"),
        ("en_US.UTF-8", "en_US.UTF-8"),
        ("en_US:UTF-8", "en_US.UTF-8"),
        ("en_US.US-ASCII", "en_US.ISO8859-1"),
        ("en_US.885915", "en_US.ISO8859-15"),
        ("english_uk.ascii", "en_GB.ISO8859-1"),
        ("az_AZ.ISO8859-9E", "az_AZ.ISO8859-9E"),
        ("tt_RU.koi8c", "tt_RU.KOI8-C"),
        ("tt_RU.KOI8-C", "tt_RU.KOI8-C"),
        ("lo_LA.ibmcp1133", "lo_LA.IBM-CP1133"),
        ("uk_ua.microsoft-cp1251", "uk_UA.CP1251"),
        ("ka_GE.GEORGIAN-ACADEMY", "ka_GE.GEORGIAN-ACADEMY"),
        ("cs_CZ.ISO8859-2", "cs_CZ.ISO8859-2"),
        ("de_DE@euro", "de_DE.ISO8859-15"),
        ("en_US.ISO8859-15@euro", "en_US.ISO8859-15"),
        ("de_DE.utf8@euro", "de_DE.UTF-8"),
        ("sr_RS.UTF-8@latn", "sr_RS.UTF-8@latin"),
    ] {
        assert_eq!(normalized(input), expected, "normalize({input:?})");
    }
}

#[test]
fn normalize_returns_every_alias_entry_unchanged() {
    for (alias, expected) in LOCALE_ALIASES {
        assert_eq!(normalized(alias), *expected, "normalize({alias:?})");
    }
}

fn en_us_fields() -> ConvFields {
    ConvFields {
        decimal_point: ".".to_string(),
        thousands_sep: ",".to_string(),
        mon_decimal_point: ".".to_string(),
        mon_thousands_sep: ",".to_string(),
        grouping: vec![3, 0],
        mon_grouping: vec![3, 0],
    }
}

fn fr_fr_fields() -> ConvFields {
    ConvFields {
        decimal_point: ",".to_string(),
        thousands_sep: " ".to_string(),
        mon_decimal_point: ",".to_string(),
        mon_thousands_sep: " ".to_string(),
        grouping: vec![3, 0],
        mon_grouping: vec![3, 0],
    }
}

fn localized(input: &str, grouping: bool, fields: &ConvFields) -> String {
    let result = localize_number(input, grouping, false, fields);
    assert!(!exc::pending(), "localize_number({input:?}) raised");
    result.expect("localize_number returns Ok")
}

#[test]
fn grouping_decoding_keeps_cpython_terminators() {
    // CPython's `copy_grouping` includes the `0`/`CHAR_MAX` terminator in the
    // list; `1000000` grouped by `[3]` loses the "repeat" marker.
    assert_eq!(decode_grouping(&[3, 0]), vec![3, 0]);
    assert_eq!(decode_grouping(&[3, 3, 0]), vec![3, 3, 0]);
    assert_eq!(decode_grouping(&[3, 127, 0]), vec![3, 127]);
    assert_eq!(decode_grouping(&[127]), vec![127]);
    assert_eq!(decode_grouping(&[0]), Vec::<i64>::new());
}

#[test]
fn grouping_repeats_the_last_interval_for_en_us() {
    let fields = en_us_fields();
    // Right-to-left groups of three, separated by the locale's
    // `thousands_sep`; the `0` terminator repeats the interval.
    for (input, expected) in [
        ("1000000", "1,000,000"),
        ("4200", "4,200"),
        ("-4200", "-4,200"),
        ("0", "0"),
        ("1024.000000", "1,024.000000"),
        ("12345.67", "12,345.67"),
        ("1000000000", "1,000,000,000"),
    ] {
        assert_eq!(localized(input, true, &fields), expected, "{input}");
    }
    // `grouping=False` keeps the digits untouched.
    assert_eq!(localized("1024.000000", false, &fields), "1024.000000");
}

#[test]
fn grouping_handles_cooked_en_us_and_fixed_interval_lists() {
    // `test_locale.EnUSCookedTest` supplies `[3, 3, 0]` directly through
    // `locale._override_localeconv`; the trailing zero must still repeat.
    let mut fields = en_us_fields();
    fields.grouping = vec![3, 3, 0];
    assert_eq!(localized("1000000", true, &fields), "1,000,000");
    // A `CHAR_MAX` terminator stops grouping instead of repeating, matching
    // `Lib/locale.py:_grouping_intervals`.
    fields.grouping = vec![3, 127];
    assert_eq!(localized("1000000", true, &fields), "1000,000");
    // No grouping data leaves the number as-is.
    fields.grouping = Vec::new();
    assert_eq!(localized("1000000", true, &fields), "1000000");
}

#[test]
fn grouping_uses_locale_decimal_point_and_separator() {
    let fields = fr_fr_fields();
    for (input, expected) in [
        ("12345.67", "12 345,67"),
        ("345.67", "345,67"),
        ("4200", "4 200"),
        ("1234567.89", "1 234 567,89"),
    ] {
        assert_eq!(localized(input, true, &fields), expected, "{input}");
    }
}

#[test]
fn grouping_strips_separator_padding_from_padded_conversions() {
    let fields = en_us_fields();
    // `"%*.*f" % (10, 2, 1000)` pads the integer part before localization;
    // `_localize` removes one padding space per inserted separator.
    assert_eq!(
        localized("   1000.00", true, &fields),
        "  1,000.00",
        "one separator consumes one leading padding space"
    );
}

fn default_locale_parts(envvars: &[&str]) -> (Option<String>, Option<String>) {
    let envvars: Vec<String> = envvars.iter().map(|name| (*name).to_string()).collect();
    let result = default_locale(&envvars);
    assert!(!exc::pending(), "default_locale raised");
    let items = value::as_tuple(result).expect("default_locale returns a tuple");
    assert_eq!(items.len(), 2, "default_locale returns (language, encoding)");
    (
        value::as_str(items[0]).map(str::to_string),
        value::as_str(items[1]).map(str::to_string),
    )
}

#[test]
fn default_locale_reads_env_with_c_and_utf8_coercions() {
    let all = format!("HYDRO_TEST_LOCALE_ALL_{}", std::process::id());
    let ctype = format!("HYDRO_TEST_LOCALE_CTYPE_{}", std::process::id());
    let lang = format!("HYDRO_TEST_LOCALE_LANG_{}", std::process::id());
    for name in [&all, &ctype, &lang] {
        std::env::remove_var(name);
    }
    let vars = [all.as_str(), ctype.as_str(), lang.as_str()];

    // Without any variable the POSIX default is the C locale.
    assert_eq!(default_locale_parts(&vars), (None, None));

    // `LANG` is used when the higher-priority variables are unset.
    std::env::set_var(&lang, "en_US.UTF-8");
    assert_eq!(
        default_locale_parts(&vars),
        (Some("en_US".to_string()), Some("UTF-8".to_string()))
    );

    // `LC_CTYPE` wins over `LANG`, and bare `UTF-8` means language `None`.
    std::env::set_var(&ctype, "UTF-8");
    assert_eq!(
        default_locale_parts(&vars),
        (None, Some("UTF-8".to_string()))
    );

    // `LC_ALL` wins over both; `C` and `POSIX` both report `(None, None)`.
    std::env::set_var(&all, "C");
    assert_eq!(default_locale_parts(&vars), (None, None));
    std::env::set_var(&all, "POSIX");
    assert_eq!(default_locale_parts(&vars), (None, None));
    std::env::set_var(&all, "de_DE.UTF-8");
    assert_eq!(
        default_locale_parts(&vars),
        (Some("de_DE".to_string()), Some("UTF-8".to_string()))
    );

    // An empty variable is skipped, falling through to the next one.
    std::env::set_var(&all, "");
    assert_eq!(
        default_locale_parts(&vars),
        (None, Some("UTF-8".to_string()))
    );

    for name in [&all, &ctype, &lang] {
        std::env::remove_var(name);
    }
}

#[test]
fn locale_getdefaultlocale_dispatches_with_explicit_empty_env_list() {
    // `_getdefaultlocale` is reachable through both `locale` and the
    // `_locale` accelerator spelling (the import alias shares the table). An
    // explicit empty search list leaves the POSIX `C` default.
    let empty = value::tuple_new(Vec::new());
    let result = call("_getdefaultlocale", &[empty]);
    assert!(!exc::pending(), "_locale._getdefaultlocale raised");
    let items = value::as_tuple(result).expect("tuple result");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], NONE, "C locale has no language code");
    assert_eq!(items[1], NONE, "C locale has no encoding");
}

#[test]
fn invalid_category_raises_locale_error() {
    let result = category_arg(value::encode_int(12_345).expect("representable"));
    assert!(result.is_err(), "category 12345 must be rejected");
    let error = exc::pending_value();
    exc::clear();
    assert_eq!(
        value::instance_class_value(error),
        Some(error_class()),
        "an invalid category raises locale.Error, not a bare ValueError"
    );
}

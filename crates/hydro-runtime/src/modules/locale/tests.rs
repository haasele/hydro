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

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(raw: &str) -> i64 {
    value::str_alloc(raw.to_string())
}

fn as_text(v: i64) -> String {
    value::as_str(v).expect("string").to_string()
}

fn as_int(v: i64) -> i64 {
    value::as_integer(v).expect("integer")
}

fn ucd(method: &str, args: &[i64]) -> i64 {
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push(ucd_3_2_0());
    full.extend_from_slice(args);
    ucd32_call(method, &full).expect("known UCD method")
}

#[test]
fn ucd_3_2_0_is_a_cached_versioned_object() {
    exc::init();
    let instance = ucd_3_2_0();
    assert!(!exc::pending());
    assert_eq!(ucd_3_2_0(), instance, "the object is cached");
    assert_eq!(value::instance_class_name(instance), Some("UCD"));
    let version = value::instance_attr(instance, "unidata_version").expect("version");
    assert_eq!(as_text(version), "3.2.0");
    assert_eq!(UNIDATA_VERSION_3_2_0, "3.2.0");
    assert_eq!(constant("ucd_3_2_0"), instance);
    assert_eq!(as_text(constant("unidata_version")), "16.0.0");

    // `category` is reachable through the normal class-method protocol.
    let category =
        crate::methods::call(instance, b"category".as_ptr(), 8, 1, [text("A")].as_ptr());
    assert!(!exc::pending());
    assert_eq!(as_text(category), "Lu");
}

#[test]
fn ucd_3_2_0_uses_the_frozen_3_2_database() {
    exc::init();
    // Emoji and later additions are unassigned in 3.2.
    assert_eq!(as_text(ucd(UCD_CATEGORY, &[text("😀")])), "Cn");
    assert_eq!(as_text(ucd(UCD_CATEGORY, &[text("\u{378}")])), "Cn");
    assert_eq!(as_text(ucd(UCD_BIDIRECTIONAL, &[text("\u{378}")])), "");
    assert_eq!(as_text(ucd(UCD_CATEGORY, &[text("A")])), "Lu");
    assert_eq!(as_text(ucd(UCD_CATEGORY, &[text("中")])), "Lo");
    assert_eq!(as_text(ucd(UCD_BIDIRECTIONAL, &[text("א")])), "R");
    assert_eq!(as_text(ucd(UCD_EAST_ASIAN_WIDTH, &[text("中")])), "W");
    // Unicode 3.2 also has the CJK compatibility supplement.
    assert_eq!(
        as_text(ucd(UCD_EAST_ASIAN_WIDTH, &[text("\u{2FA1E}")])),
        "W"
    );

    assert_eq!(as_int(ucd(UCD_COMBINING, &[text("\u{301}")])), 230);
    assert_eq!(as_int(ucd(UCD_COMBINING, &[text("A")])), 0);
    assert_eq!(as_int(ucd(UCD_MIRRORED, &[text("(")])), 1);
    assert_eq!(as_int(ucd(UCD_MIRRORED, &[text("A")])), 0);

    assert_eq!(as_text(ucd(UCD_DECOMPOSITION, &[text("é")])), "0065 0301");
    assert_eq!(
        as_text(ucd(UCD_DECOMPOSITION, &[text("\u{FB01}")])),
        "<compat> 0066 0069"
    );
    // Corrigendum #4: `decomposition()` reports the published 3.2.0
    // mapping while normalization uses the corrected one.
    assert_eq!(
        as_text(ucd(UCD_DECOMPOSITION, &[text("\u{2F868}")])),
        "36FC"
    );
    assert_eq!(
        as_text(ucd(UCD_DECOMPOSITION, &[text("\u{AC00}")])),
        "1100 1161"
    );
    assert_eq!(as_text(ucd(UCD_DECOMPOSITION, &[text("A")])), "");
}

#[test]
fn ucd_3_2_0_normalizes_with_the_3_2_tables() {
    exc::init();
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFC"), text("e\u{301}")])),
        "é"
    );
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFD"), text("é")])),
        "e\u{301}"
    );
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFKC"), text("ﬁ")])),
        "fi"
    );
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFKD"), text("\u{FB01}")])),
        "fi"
    );
    // Corrected canonical mapping (Corrigendum #4).
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFD"), text("\u{2F868}")])),
        "\u{2136A}"
    );
    // Hangul algorithmic composition.
    assert_eq!(
        as_text(ucd(UCD_NORMALIZE, &[text("NFC"), text("\u{1100}\u{1161}")])),
        "\u{AC00}"
    );
    assert_eq!(
        ucd(UCD_IS_NORMALIZED, &[text("NFC"), text("é")]),
        value::TRUE
    );
    assert_eq!(
        ucd(UCD_IS_NORMALIZED, &[text("NFD"), text("é")]),
        value::FALSE
    );
}

#[test]
fn ucd_3_2_0_names_and_numbers() {
    assert_eq!(
        as_text(ucd(UCD_NAME, &[text("中")])),
        "CJK UNIFIED IDEOGRAPH-4E2D"
    );
    assert_eq!(as_text(ucd(UCD_NAME, &[text("가")])), "HANGUL SYLLABLE GA");
    assert_eq!(
        as_text(ucd(UCD_LOOKUP, &[text("cjk unified ideograph-4e00")])),
        "一"
    );
    assert_eq!(
        as_text(ucd(UCD_LOOKUP, &[text("Hangul Syllable GA")])),
        "가"
    );

    exc::init();
    ucd(UCD_NAME, &[text("\u{378}")]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    exc::init();
    assert_eq!(
        as_text(ucd(UCD_NAME, &[text("\u{378}"), text("fallback")])),
        "fallback"
    );
    assert!(!exc::pending());

    let half = ucd(UCD_NUMERIC, &[text("½")]);
    assert_eq!(value::as_float(half), Some(0.5));
    // CJK numerals are present in 3.2 even though UnicodeData records
    // only the ideograph range; 垓 exceeds the rational representation.
    assert_eq!(value::as_float(ucd(UCD_NUMERIC, &[text("一")])), Some(1.0));
    assert_eq!(
        value::as_float(ucd(UCD_NUMERIC, &[text("\u{5793}")])),
        Some(1e20)
    );
    assert_eq!(as_int(ucd(UCD_DIGIT, &[text("7")])), 7);
    assert_eq!(as_int(ucd(UCD_DECIMAL, &[text("7")])), 7);
    assert_eq!(as_text(ucd(UCD_DIGIT, &[text("A"), text("none")])), "none");

    exc::init();
    ucd(UCD_NUMERIC, &[text("A")]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));

    exc::init();
    ucd(UCD_LOOKUP, &[text("NO SUCH NAME")]);
    assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
}

#[test]
fn ucd_3_2_0_rejects_invalid_arguments() {
    exc::init();
    ucd(UCD_CATEGORY, &[value::encode_int(1).expect("int")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    ucd(UCD_CATEGORY, &[text("ab")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    ucd(UCD_NORMALIZE, &[text("XX"), text("a")]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));

    exc::init();
    ucd(
        UCD_NORMALIZE,
        &[value::encode_int(1).expect("int"), text("a")],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    ucd(UCD_CATEGORY, &[]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    exc::init();
    assert!(ucd32_call("_ucd32_unknown", &[ucd_3_2_0()]).is_none());
}

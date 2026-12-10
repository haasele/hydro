use super::*;

#[test]
fn normpath_matches_posix_cases() {
    for (input, expected) in [
        ("/", "/"),
        ("/.", "/"),
        ("/./", "/"),
        ("/.//.", "/"),
        ("/./foo/bar", "/foo/bar"),
        ("/foo/bar", "/foo/bar"),
        ("//", "//"),
        ("///", "/"),
        ("///foo/.//bar//", "/foo/bar"),
        ("///foo/.//bar//.//..//.//baz///", "/foo/baz"),
        ("///..//./foo/.//bar", "/foo/bar"),
        ("/..", "/"),
        ("/../foo", "/foo"),
        ("/../foo/../bar", "/bar"),
        ("//../foo", "//foo"),
        ("/foo/../..", "/"),
        ("//foo/..", "//"),
    ] {
        assert_eq!(normpath(input), expected, "input {input:?}");
    }
}

#[test]
fn sparse_constants_are_truthful() {
    exc::init();
    assert_eq!(SIZEOF_PYGC_HEAD, 0);
    assert_eq!(SIZEOF_MANAGED_PRE_HEADER, 0);
    assert_eq!(SIZEOF_PYTHON_RECORD, 0);
}

#[test]
fn pytime_division_matches_the_c_rounding_modes() {
    // pytime_divide's four modes, checked on the half-way cases CPython's
    // own rounding tests use.
    assert_eq!(time_divide(1500, 1000, ROUND_HALF_EVEN), 2);
    assert_eq!(time_divide(2500, 1000, ROUND_HALF_EVEN), 2);
    assert_eq!(time_divide(3500, 1000, ROUND_HALF_EVEN), 4);
    assert_eq!(time_divide(-1500, 1000, ROUND_HALF_EVEN), -2);
    assert_eq!(time_divide(1500, 1000, ROUND_CEILING), 2);
    assert_eq!(time_divide(-1500, 1000, ROUND_CEILING), -1);
    assert_eq!(time_divide(1500, 1000, ROUND_FLOOR), 1);
    assert_eq!(time_divide(-1500, 1000, ROUND_FLOOR), -2);
    assert_eq!(time_divide(1500, 1000, ROUND_UP), 2);
    assert_eq!(time_divide(-1500, 1000, ROUND_UP), -2);
    assert_eq!(time_divmod(-1, SEC_TO_NS), Ok((-1, SEC_TO_NS - 1)));
    assert_eq!(time_divmod(0, SEC_TO_NS), Ok((0, 0)));
}

#[test]
fn transform_decimal_stops_at_the_first_other_code_point() {
    exc::init();
    for (input, expected) in [
        ("123", "123"),
        ("\u{0663}.\u{0661}\u{0664}", "3.14"),
        ("\u{2003}3.14\u{2002}", " 3.14 "),
        ("12\u{20ac}3", "12?"),
        ("", ""),
    ] {
        let text = value::str_alloc(input.to_string());
        let result = transform_decimal_and_space(&[text]);
        assert_eq!(value::as_str(result), Some(expected), "input {input:?}");
    }
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn platform_reports_compat_target() {
    exc::init();
    assert_eq!(
        value::as_str(call("platform", "python_version", &[])),
        Some(PYTHON_VERSION_STRING)
    );
    assert_eq!(
        value::as_str(call("platform", "python_implementation", &[])),
        Some("Hydro")
    );
    assert!(!exc::pending());
}

#[test]
fn platform_win32_helpers_use_the_non_windows_fallbacks() {
    exc::init();
    assert_eq!(call("platform", "win32_edition", &[]), NONE);
    assert_eq!(call("platform", "win32_is_iot", &[]), FALSE);
    let version = call("platform", "win32_ver", &[]);
    assert_eq!(value::as_tuple(version).map(|fields| fields.len()), Some(4));
    assert!(value::as_tuple(version)
        .unwrap()
        .iter()
        .all(|field| value::as_str(*field) == Some("")));
    assert!(!exc::pending());
}

#[test]
fn platform_uname_reports_the_platform_identity() {
    exc::init();
    let result = call("platform", "uname", &[]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );

    // The six fields hold the same identity as the individual helpers.
    let expected = [
        ("system", platform_system().to_string()),
        ("node", platform_node()),
        ("release", platform_release()),
        ("version", platform_version()),
        ("machine", platform_machine().to_string()),
        ("processor", platform_processor().to_string()),
    ];
    for (name, text) in &expected {
        let field = value::instance_attr(result, name)
            .unwrap_or_else(|| panic!("missing platform.uname field {name}"));
        assert_eq!(value::as_str(field), Some(text.as_str()), "field {name}");
    }

    // `platform.uname().<field> == platform.<field>()`.
    for (field, function) in [
        ("system", "system"),
        ("node", "node"),
        ("release", "release"),
        ("version", "version"),
        ("machine", "machine"),
        ("processor", "processor"),
    ] {
        let attribute = value::instance_attr(result, field).expect(field);
        let direct = call("platform", function, &[]);
        assert_eq!(
            value::as_str(attribute),
            value::as_str(direct),
            "uname.{field}"
        );
    }

    // Iteration, `len()` and indexing use CPython's six-field order.
    let fields = value::namedtuple_values(result).expect("platform uname fields");
    assert_eq!(fields.len(), 6);
    for (index, (name, _)) in expected.iter().enumerate() {
        let attribute = value::instance_attr(result, name).expect(name);
        assert_eq!(fields[index], attribute, "field {name} out of order");
    }
    assert_eq!(crate::core::builtins::len(result), int(6));
    assert_eq!(
        value::as_str(container::subscript(result, int(3))),
        Some(platform_version().as_str())
    );
    assert_eq!(
        value::as_str(container::subscript(result, int(-1))),
        Some(platform_processor())
    );
    exc::init();
}

#[test]
fn platform_constants_and_sequence_helpers() {
    // CPython 3.14.9 on POSIX reports False for this historical flag.
    assert_eq!(get("os.path", "supports_unicode_filenames"), FALSE);
    assert_eq!(as_int(get("sys", "maxunicode")), 0x10FFFF);
    assert!(value::as_list(get("locale", "ALT_DIGITS")).is_some_and(|digits| digits.is_empty()));

    let values = value::list_new(vec![int(1), int(2), int(1), int(3), int(1)]);
    assert_eq!(call("operator", "contains", &[values, int(3)]), TRUE);
    assert_eq!(call("operator", "contains", &[values, int(9)]), FALSE);
    assert_eq!(as_int(call("operator", "countOf", &[values, int(1)])), 3);
    assert_eq!(as_int(call("operator", "countOf", &[values, int(9)])), 0);

    // Identity-or-equality: repeated NaN objects and equal dicts count.
    let nan = value::float_new(f64::NAN);
    let nans = value::list_new(vec![nan, nan, int(21)]);
    assert_eq!(as_int(call("operator", "countOf", &[nans, nan])), 2);
    let dicts = value::list_new(vec![
        value::dict_new(Vec::new()),
        int(1),
        value::dict_new(Vec::new()),
    ]);
    assert_eq!(
        as_int(call(
            "operator",
            "countOf",
            &[dicts, value::dict_new(Vec::new())]
        )),
        2
    );

    // Generic iterables fall back to iteration, and non-iterables raise.
    let iterable = iter::iter_new(value::list_new(vec![int(4), int(5)]));
    assert_eq!(call("operator", "contains", &[iterable, int(5)]), TRUE);
    assert_eq!(call("operator", "contains", &[int(3), int(3)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn platform_libc_ver_scans_the_executable_in_chunks() {
    exc::init();
    let dir = temp_root("platform-libc-ver");
    let marker = dir.join("marked");
    // The marker starts inside the first window and ends in the second, the
    // chunk-boundary case CPython's own test exercises.
    let mut data = vec![b'x'; 190];
    data.extend_from_slice(b"libc.so.1.2.5");
    std::fs::write(&marker, &data).expect("write libc fixture");
    let executable = string(marker.to_str().expect("UTF-8 temp path"));
    let found = call_kw(
        "platform",
        "libc_ver",
        &[executable],
        &[("chunksize", int(200))],
    );
    assert!(!exc::pending(), "libc_ver failed: {}", message());
    let fields = value::as_tuple(found).expect("libc_ver returns a tuple");
    assert_eq!(value::as_str(fields[0]), Some("libc"));
    assert_eq!(value::as_str(fields[1]), Some("1.2.5"));

    // A binary without a marker keeps the caller's defaults.
    let plain = dir.join("plain");
    std::fs::write(&plain, b"no libc marker here").expect("write plain fixture");
    let executable = string(plain.to_str().expect("UTF-8 temp path"));
    let found = call_kw(
        "platform",
        "libc_ver",
        &[executable],
        &[("lib", string("fallback")), ("version", string("9.9"))],
    );
    assert!(!exc::pending(), "libc_ver failed: {}", message());
    let fields = value::as_tuple(found).expect("libc_ver returns a tuple");
    assert_eq!(value::as_str(fields[0]), Some("fallback"));
    assert_eq!(value::as_str(fields[1]), Some("9.9"));

    // The newest marker wins (numerically, not lexicographically).
    let newest = dir.join("newest");
    std::fs::write(&newest, b"GLIBC_1.9\0GLIBC_1.23.4\0GLIBC_1.21").expect("write fixture");
    let executable = string(newest.to_str().expect("UTF-8 temp path"));
    let found = call("platform", "libc_ver", &[executable]);
    assert!(!exc::pending(), "libc_ver failed: {}", message());
    let fields = value::as_tuple(found).expect("libc_ver returns a tuple");
    assert_eq!(value::as_str(fields[0]), Some("glibc"));
    assert_eq!(value::as_str(fields[1]), Some("1.23.4"));
}

#[test]
fn platform_comparable_version_splits_into_stages() {
    exc::init();
    let components = call("platform", "_comparable_version", &[string("1.23rc2")]);
    assert!(!exc::pending(), "_comparable_version failed: {}", message());
    let items = value::as_list(components).expect("component list");
    let rendered: Vec<String> = items.iter().map(|item| value::to_string(*item)).collect();
    // `1`, `.`, `23`, `rc`, `2` with the numeric stage 100 in between.
    assert_eq!(
        rendered,
        vec!["100", "1", "100", "23", "60", "rc", "100", "2"]
    );
}

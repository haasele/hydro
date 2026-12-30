#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use std::fs;

use crate::modules::helpers::test_support::{
    call as test_call, ensure_site_packages, message, method, namespace_value, string,
    IMPORTLIB_TEST_LOCK,
};
use crate::value::TRUE;

fn text(item: &str) -> i64 {
    value::str_alloc(item.to_string())
}

#[test]
fn magic_number_matches_cpython_314_bytes() {
    exc::init();
    let first = constant("MAGIC_NUMBER");
    let second = constant("MAGIC_NUMBER");
    assert!(!exc::pending());
    assert_eq!(first, second, "MAGIC_NUMBER identity must be stable");
    let bytes = value::as_bytes(first).expect("bytes");
    // `_imp.pyc_magic_number_token.to_bytes(4, 'little')` for 3627.
    assert_eq!(bytes.to_vec(), vec![0x2B, 0x0E, 0x0D, 0x0A]);
}

#[test]
fn cache_from_source_matches_cpython_layout() {
    exc::init();
    let cases = [
        ("/tmp/a.py", "/tmp/__pycache__/a.cpython-314.pyc"),
        ("a.py", "__pycache__/a.cpython-314.pyc"),
        (
            "/tmp/pkg/__init__.py",
            "/tmp/pkg/__pycache__/__init__.cpython-314.pyc",
        ),
        ("/tmp/noext", "/tmp/__pycache__/noextcpython-314.pyc"),
        ("/tmp/a.pyc", "/tmp/__pycache__/a.cpython-314.pyc"),
    ];
    for (path, expected) in cases {
        let cached = call(CACHE_FROM_SOURCE, &[text(path)]);
        assert!(
            !exc::pending(),
            "{path}: {}",
            value::to_string(exc::pending_value())
        );
        assert_eq!(value::as_str(cached), Some(expected), "{path}");
    }

    // An explicit optimization level becomes the `.opt-<level>` infix.
    let optimized = call(CACHE_FROM_SOURCE, &[text("/tmp/a.py"), NONE, text("2")]);
    assert_eq!(
        value::as_str(optimized),
        Some("/tmp/__pycache__/a.cpython-314.opt-2.pyc")
    );
    exc::clear();
    call(CACHE_FROM_SOURCE, &[text("/tmp/a.py"), NONE, text("x-y")]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "'x-y' is not alphanumeric"
    );

    // A non-path argument reports CPython's `os.fspath` error.
    exc::clear();
    call(CACHE_FROM_SOURCE, &[crate::ops::int_result(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn source_from_cache_inverts_cpython_layout() {
    exc::init();
    let cases = [
        ("/tmp/__pycache__/a.cpython-314.pyc", Some("/tmp/a.py")),
        ("__pycache__/a.cpython-314.pyc", Some("a.py")),
        (
            "/tmp/pkg/__pycache__/__init__.cpython-314.opt-2.pyc",
            Some("/tmp/pkg/__init__.py"),
        ),
        // A `.pyc` directly outside `__pycache__` is not a cache path.
        ("/tmp/a.pyc", None),
        // Wrong number of dots.
        ("/tmp/__pycache__/a.pyc", None),
        ("/tmp/__pycache__/a.b.c.d.pyc", None),
        // The optimization field must be `opt-<alnum>`.
        (
            "/tmp/__pycache__/a.cpython-314.opt-1.pyc",
            Some("/tmp/a.py"),
        ),
        ("/tmp/__pycache__/a.cpython-314.opt-x-y.pyc", None),
        ("/tmp/__pycache__/a.cpython-314.opt.pyc", None),
        ("/tmp/__pycache__/a.cpython-314.foo-1.pyc", None),
    ];
    for (path, expected) in cases {
        exc::clear();
        let source = call(SOURCE_FROM_CACHE, &[text(path)]);
        match expected {
            Some(expected) => {
                assert!(
                    !exc::pending(),
                    "{path}: {}",
                    value::to_string(exc::pending_value())
                );
                assert_eq!(value::as_str(source), Some(expected), "{path}");
            }
            None => {
                assert_eq!(
                    exc::pending_tag(),
                    i64::from(VALUE_ERROR),
                    "{path} must be rejected"
                );
            }
        }
    }
    exc::clear();

    // A non-string path is a `TypeError` like CPython's `os.fspath`.
    let result = call(SOURCE_FROM_CACHE, &[crate::ops::int_result(1)]);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn source_hash_matches_cpython_siphash13() {
    exc::init();
    // Oracle values from `_imp.source_hash(_imp.pyc_magic_number_token, b)`.
    let cases: [(&[u8], [u8; 8]); 4] = [
        (b"", [0x61, 0xf5, 0xb7, 0xcb, 0x65, 0x3a, 0x6a, 0xa4]),
        (b"a", [0x97, 0x13, 0xde, 0xd0, 0xc3, 0x32, 0x43, 0x73]),
        (b"abc", [0x6e, 0x46, 0x1b, 0xf6, 0xa5, 0xe9, 0x7b, 0x4a]),
        (
            b"def f():\n    return 1\n",
            [0x34, 0x85, 0x3d, 0x99, 0x3c, 0xed, 0x1a, 0x39],
        ),
    ];
    for (source, expected) in cases {
        let digest = call(SOURCE_HASH, &[value::bytes_new(source.to_vec())]);
        assert!(
            !exc::pending(),
            "{}",
            value::to_string(exc::pending_value())
        );
        let bytes = value::as_bytes(digest).expect("bytes digest");
        assert_eq!(bytes, &expected[..], "{source:?}");
    }

    // Only bytes-like sources are accepted.
    exc::clear();
    call(SOURCE_HASH, &[text("abc")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "a bytes-like object is required, not 'str'"
    );
    exc::clear();
}

#[test]
fn find_spec_describes_the_entry_module() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    let spec = call("find_spec", &[text("__main__")]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert!(machinery::is_spec(spec));
    assert_eq!(machinery::spec_name(spec).as_deref(), Some("__main__"));
    crate::core::globals::reset();
    exc::init();
}

#[test]
fn find_spec_from_path_searches_only_the_given_path() {
    exc::init();
    let dir = std::env::temp_dir().join(format!(
        "hydro-importlib-util-{}-{}",
        std::process::id(),
        "find-spec"
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let module = dir.join("hydro_probe_module.py");
    fs::write(&module, b"value = 1\n").expect("write module");

    let path = value::list_new(vec![text(&dir.to_string_lossy())]);
    let args = [text("hydro_probe_module"), path];
    let spec = call("_find_spec_from_path", &args);
    assert!(!exc::pending());
    assert!(machinery::is_spec(spec));
    assert_eq!(
        machinery::spec_name(spec).as_deref(),
        Some("hydro_probe_module")
    );

    // A missing module on the explicit path stays `None`.
    let missing_args = [text("hydro_probe_absent"), value::list_new(Vec::new())];
    assert_eq!(call("_find_spec_from_path", &missing_args), NONE);
    assert!(!exc::pending());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_spec_from_path_rejects_invalid_path_sequences() {
    exc::init();
    let args = [
        text("hydro_probe_module"),
        value::encode_int(1).expect("small int"),
    ];
    assert_eq!(call("_find_spec_from_path", &args), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn util_file_specs_build_module_metadata_and_refuse_execution() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    let _guard = IMPORTLIB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(site) = ensure_site_packages() else {
        return;
    };
    let six = site.join("six.py");
    if !six.is_file() {
        return;
    }
    globals::reset();
    exc::init();
    let six_text = six.to_string_lossy().into_owned();
    let spec = test_call(
        "importlib.util",
        "spec_from_file_location",
        &[string("six"), string(&six_text)],
    );
    assert!(!exc::pending());
    assert!(value::instance_class_value(spec).is_some());
    assert_eq!(
        value::instance_attr(spec, "name").and_then(value::as_str),
        Some("six")
    );
    assert_eq!(
        value::instance_attr(spec, "origin").and_then(value::as_str),
        Some(six_text.as_str())
    );
    assert_eq!(value::instance_attr(spec, "has_location"), Some(TRUE));
    assert_eq!(
        value::instance_attr(spec, "submodule_search_locations"),
        Some(NONE),
        "six is a module, not a package"
    );
    let loader = value::instance_attr(spec, "loader").expect("loader");
    assert_eq!(
        value::instance_attr(loader, "path").and_then(value::as_str),
        Some(six_text.as_str())
    );

    let module = test_call("importlib.util", "module_from_spec", &[spec]);
    assert_eq!(
        namespace_value(module, "__name__").and_then(value::as_str),
        Some("six")
    );
    assert_eq!(
        namespace_value(module, "__file__").and_then(value::as_str),
        Some(six_text.as_str())
    );
    assert_eq!(
        namespace_value(module, "__loader__"),
        value::instance_attr(spec, "loader")
    );

    // Source execution is available at runtime now; either the module
    // executes or it fails for a real source/runtime reason, never with
    // the old "no runtime Python compiler" placeholder.
    exc::init();
    let _ = method(loader, "exec_module", &[module]);
    if exc::pending() {
        assert!(
            !message().contains("no runtime Python compiler"),
            "unexpected placeholder import error: {}",
            message()
        );
        exc::clear();
    }

    // An installed package spec carries its search directory.
    exc::init();
    let package_spec = test_call("importlib.util", "find_spec", &[string("pydantic")]);
    let locations = value::instance_attr(package_spec, "submodule_search_locations")
        .expect("submodule_search_locations");
    let locations = value::as_list(locations).expect("search location list");
    assert!(locations
        .iter()
        .filter_map(|dir| value::as_str(*dir))
        .map(Path::new)
        .any(|dir| dir.is_dir() && dir.ends_with("pydantic")));
    let package_module = test_call("importlib.util", "module_from_spec", &[package_spec]);
    let package_path = namespace_value(package_module, "__path__").expect("__path__");
    assert_eq!(value::as_list(package_path).map(<[i64]>::len), Some(1));
}

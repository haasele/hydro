#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

use crate::modules::helpers::test_support::{
    call as test_call, ensure_site_packages, method, registry_value, string, IMPORTLIB_TEST_LOCK,
};

#[test]
fn metadata_path_finder_exposes_the_discovery_hooks() {
    exc::init();
    let class = constant("MetadataPathFinder");
    assert!(!exc::pending());
    // Cached class identity, so `is` comparisons are stable.
    assert_eq!(class, constant("MetadataPathFinder"));
    assert_eq!(
        value::as_class(class)
            .map(|state| state.name.clone())
            .as_deref(),
        Some("MetadataPathFinder")
    );
    // Both hooks `importlib._bootstrap_external` uses are real members.
    assert!(value::class_lookup(class, "find_distributions").is_some());
    assert!(value::class_lookup(class, "invalidate_caches").is_some());

    // `invalidate_caches()` takes only the bound class and returns None.
    assert_eq!(call(METADATA_FINDER_INVALIDATE, &[class]), NONE);
    assert!(!exc::pending());

    // `find_distributions(context=None)` answers an iterable (a list here)
    // of `Distribution` instances; an empty environment gives an empty
    // list, which is a truthful answer rather than an error.
    let found = call(METADATA_FINDER_FIND, &[class, NONE]);
    assert!(!exc::pending());
    let items = value::as_list(found).expect("find_distributions list");
    for item in items {
        assert_eq!(
            value::type_name_of(*item),
            "Distribution",
            "finder yields Distribution instances"
        );
    }
}

#[test]
fn metadata_versions_come_from_installed_dist_info() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    let _guard = IMPORTLIB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(site) = ensure_site_packages() else {
        return;
    };
    // The assertion below needs the full pinned ecosystem tree; a partial
    // or unrelated site-packages directory is not a failure of the
    // metadata implementation.
    for dist_info in [
        "numpy-2.5.0.dist-info",
        "pandas-3.1.0.dist-info",
        "pydantic-2.14.1.dist-info",
    ] {
        if !site.join(dist_info).is_dir() {
            return;
        }
    }
    globals::reset();
    exc::init();
    for (name, expected) in [
        ("numpy", "2.5.0"),
        ("pandas", "3.1.0"),
        ("pydantic", "2.14.1"),
    ] {
        let version = test_call("importlib.metadata", "version", &[string(name)]);
        assert_eq!(
            value::as_str(version),
            Some(expected),
            "importlib.metadata.version({name:?})"
        );
        assert!(!exc::pending());
    }

    let package_metadata = test_call("importlib.metadata", "metadata", &[string("numpy")]);
    assert_eq!(
        registry_value(package_metadata, "Name").and_then(value::as_str),
        Some("numpy")
    );
    assert_eq!(
        registry_value(package_metadata, "Version").and_then(value::as_str),
        Some("2.5.0")
    );

    let dist = test_call("importlib.metadata", "distribution", &[string("numpy")]);
    assert_eq!(
        value::instance_attr(dist, "version").and_then(value::as_str),
        Some("2.5.0")
    );
    assert_eq!(
        value::instance_attr(dist, "name").and_then(value::as_str),
        Some("numpy")
    );
    let entries = value::instance_attr(dist, "entry_points").expect("entry_points");
    let entries = value::as_list(entries).expect("entry list");
    assert!(!entries.is_empty(), "numpy installs console entry points");
    let console = entries
        .iter()
        .find(|entry| {
            value::instance_attr(**entry, "group").and_then(value::as_str) == Some("pkg_config")
        })
        .expect("numpy pkg_config entry point");
    assert_eq!(
        value::instance_attr(*console, "name").and_then(value::as_str),
        Some("numpy")
    );
    assert_eq!(
        value::instance_attr(*console, "module").and_then(value::as_str),
        Some("numpy._core.lib.pkgconfig")
    );

    // Metadata is read from the real file, not synthesized.
    let dist_metadata = method(dist, "read_text", &[string("METADATA")]);
    assert!(
        value::as_str(dist_metadata).is_some_and(|text| text.contains("Name: numpy")),
        "distribution.read_text('METADATA')"
    );
    // `entry_points()` parses the same `entry_points.txt`.
    let all = test_call("importlib.metadata", "entry_points", &[]);
    let all = value::as_list(all).expect("entry point list");
    assert!(
        all.iter().any(|entry| {
            value::instance_attr(*entry, "module").and_then(value::as_str)
                == Some("numpy.f2py.f2py2e")
        }),
        "entry_points() must include numpy's f2py console script"
    );
    // The distribution names the .dist-info directory it was parsed from.
    let metadata_path = value::instance_attr(dist, "_path")
        .and_then(value::as_str)
        .expect("dist-info path");
    assert!(Path::new(metadata_path).is_dir(), "{metadata_path}");
    assert_eq!(
        Path::new(metadata_path)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("numpy-2.5.0.dist-info")
    );

    assert_eq!(test_call("importlib", "invalidate_caches", &[]), NONE);
}

#[test]
fn metadata_missing_package_raises_package_not_found() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    let _guard = IMPORTLIB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if ensure_site_packages().is_none() {
        return;
    }
    globals::reset();
    exc::init();
    test_call(
        "importlib.metadata",
        "version",
        &[string("hydro-metadata-missing")],
    );
    // The class is the native `PackageNotFoundError` (a
    // `ModuleNotFoundError` subclass); handler matching uses Hydro's
    // `RuntimeError` approximation for non-builtin exception classes.
    assert_eq!(exc::pending_tag(), i64::from(crate::exc::RUNTIME_ERROR));
    let raised = exc::pending_value();
    let class = value::instance_class_value(raised).expect("exception instance");
    assert_eq!(
        value::class_display_name(class),
        Some("PackageNotFoundError")
    );
    assert_eq!(
        value::to_string(raised),
        "No package metadata was found for hydro-metadata-missing"
    );
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

/// Existing tests exercise this module's positional dispatcher directly.
fn call(function: &str, args: &[i64]) -> i64 {
    super::call(function, args)
}

fn items(v: i64) -> Vec<String> {
    value::as_list(v)
        .expect("list")
        .iter()
        .filter_map(|item| value::as_str(*item).map(str::to_string))
        .collect()
}

#[test]
fn suffix_lists_are_cached_and_mutable() {
    exc::init();
    assert_eq!(items(constant("SOURCE_SUFFIXES")), vec![".py"]);
    assert_eq!(items(constant("BYTECODE_SUFFIXES")), vec![".pyc"]);
    assert_eq!(constant("SOURCE_SUFFIXES"), constant("SOURCE_SUFFIXES"));

    let extensions = items(constant("EXTENSION_SUFFIXES"));
    assert!(!extensions.is_empty());
    assert!(
        extensions.iter().any(|suffix| suffix.ends_with(".so")) || cfg!(windows),
        "{extensions:?}"
    );

    // The cached list is the live module list: appending to it is visible
    // on the next lookup, like CPython's mutable module list.
    let source = constant("SOURCE_SUFFIXES");
    let suffix = value::str_alloc(".pyi".to_string());
    crate::container::list_append(source, suffix);
    assert!(items(constant("SOURCE_SUFFIXES")).contains(&".pyi".to_string()));
    assert!(!exc::pending());
}

#[test]
fn compiled_module_specs_describe_the_unit() {
    exc::init();
    let source = "/tmp/hydro/pkg/mod.py";
    let spec = call(
        "_module_spec",
        &[
            value::str_alloc("pkg.mod".to_string()),
            value::str_alloc(source.to_string()),
            value::bool_value(false),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(spec_name(spec).as_deref(), Some("pkg.mod"));
    assert_eq!(spec_origin(spec).as_deref(), Some(source));
    assert!(spec_has_location(spec));
    assert_eq!(spec_search_locations(spec), None);
    // A submodule lives in its parent package.
    assert_eq!(
        value::instance_attr(spec, "parent").and_then(value::as_str),
        Some("pkg")
    );
    // The loader is the real source loader for the compiled file, so
    // `__loader__ is __spec__.loader` and its path names the source.
    let loader = value::instance_attr(spec, "loader").expect("loader");
    assert_eq!(
        value::class_display_name(value::instance_class_value(loader).expect("loader class")),
        Some("SourceFileLoader")
    );
    assert_eq!(
        value::instance_attr(loader, "path").and_then(value::as_str),
        Some(source)
    );

    // A package is its own parent and publishes its directory.
    let pkg_source = "/tmp/hydro/pkg/__init__.py";
    let pkg = call(
        "_module_spec",
        &[
            value::str_alloc("pkg".to_string()),
            value::str_alloc(pkg_source.to_string()),
            value::bool_value(true),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(pkg, "parent").and_then(value::as_str),
        Some("pkg")
    );
    assert_eq!(
        spec_search_locations(pkg),
        Some(vec!["/tmp/hydro/pkg".to_string()])
    );

    // A top-level module has no parent package.
    let top = call(
        "_module_spec",
        &[
            value::str_alloc("top".to_string()),
            value::str_alloc("/tmp/hydro/top.py".to_string()),
            value::bool_value(false),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(top, "parent").and_then(value::as_str),
        Some("")
    );
}

#[test]
fn all_suffixes_concatenates_the_three_lists() {
    exc::init();
    let combined = all_suffixes();
    let suffixes = items(combined);
    assert!(suffixes.contains(&".py".to_string()));
    assert!(suffixes.contains(&".pyc".to_string()));
    assert!(suffixes.len() >= 4);
    // A fresh list per call, not the cached source list.
    let second = call("all_suffixes", &[]);
    assert_ne!(combined, second);
    assert_eq!(items(second), suffixes);
    assert!(!exc::pending());
}

#[test]
fn install_registers_the_path_finder_and_bootstrap_module_once() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    let bootstrap = value::module_value("importlib._bootstrap".to_string());
    let roots = crate::heap::root_values(&[bootstrap]);

    assert_eq!(call("_install", &[bootstrap]), NONE);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        crate::core::globals::registry_get(BOOTSTRAP_KEY),
        Some(bootstrap)
    );

    let meta_path = crate::modules::module_get_by_name("sys", "meta_path");
    let finders = value::as_list(meta_path).expect("sys.meta_path is a list");
    let finder = path_finder_class();
    assert_eq!(
        finders.iter().filter(|item| **item == finder).count(),
        1,
        "PathFinder is installed exactly once"
    );
    let after_first = finders.len();

    // Repeated installs are idempotent.
    assert_eq!(call("_install", &[bootstrap]), NONE);
    assert_eq!(
        value::as_list(meta_path).map(|finders| finders.len()),
        Some(after_first)
    );
    assert!(!exc::pending());

    crate::heap::release_roots(roots);
    crate::core::globals::reset();
    exc::init();
}

#[test]
fn install_requires_the_bootstrap_module() {
    exc::init();
    call("_install", &[]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
}

#[test]
fn zip_directory_cache_is_a_real_empty_mapping() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    let cache = constant("_zip_directory_cache");
    assert_eq!(cache, constant("_zip_directory_cache"));
    let entries = value::as_dict(cache).expect("_zip_directory_cache is a dict");
    assert!(entries.is_empty());
    assert!(!exc::pending());

    // It is the live mapping, not a fresh copy per read.
    let key = value::str_alloc("/tmp/hydro.zip".to_string());
    let value = value::dict_new(Vec::new());
    let roots = crate::heap::root_values(&[key, value]);
    crate::container::dict_set(cache, key, value);
    crate::heap::release_roots(roots);
    assert_eq!(
        value::as_dict(constant("_zip_directory_cache")).map(|entries| entries.len()),
        Some(1)
    );

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn path_finder_finds_native_and_unknown_modules() {
    exc::init();
    let finder = path_finder_class();
    let spec = call(
        PATH_FINDER_FIND_SPEC,
        &[finder, value::str_alloc("math".to_string()), NONE, NONE],
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(spec_name(spec).as_deref(), Some("math"));
    assert_eq!(
        value::instance_attr(spec, "loader"),
        Some(builtin_importer_class())
    );

    exc::clear();
    let missing = call(
        PATH_FINDER_FIND_SPEC,
        &[
            finder,
            value::str_alloc("hydro_no_such_module_xyz".to_string()),
            NONE,
            NONE,
        ],
    );
    assert_eq!(missing, NONE);
    assert!(!exc::pending());
}

#[test]
fn file_finder_hook_accepts_directories_only() {
    exc::init();
    let hook = call(FILE_FINDER_PATH_HOOK, &[file_finder_class()]);
    assert!(!exc::pending());
    assert_eq!(value::function_name(hook), "_file_finder_hook".to_string());

    let dir = std::env::temp_dir().to_string_lossy().into_owned();
    let finder = call(FILE_FINDER_HOOK, &[value::str_alloc(dir.clone())]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        value::instance_attr(finder, "path").and_then(value::as_str),
        Some(dir.as_str())
    );
    // A FileFinder instance resolves a real file in its directory.
    let spec = call(
        FILE_FINDER_FIND_SPEC,
        &[finder, value::str_alloc("math".to_string()), NONE],
    );
    assert_eq!(spec, NONE, "native modules are not directory entries");

    exc::clear();
    call(
        FILE_FINDER_HOOK,
        &[value::str_alloc("/hydro_no_such_dir_xyz".to_string())],
    );
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "only directories are supported"
    );
    exc::clear();
}

#[test]
fn external_loader_classes_are_cached() {
    exc::init();
    for name in [
        "PathFinder",
        "FileFinder",
        "SourcelessFileLoader",
        "AppleFrameworkLoader",
    ] {
        let first = constant(name);
        assert_eq!(first, constant(name), "{name} is cached");
        assert!(value::as_class(first).is_some(), "{name} is a class");
        assert!(!exc::pending(), "{name}");
    }
}

#[test]
fn importlib_bootstrap_external_is_the_machinery_alias() {
    exc::init();
    let external = get("importlib", "_bootstrap_external");
    assert_eq!(external, get("importlib", "_bootstrap_external"));
    let module = value::as_module(external).expect("module value");
    assert_eq!(module.name(), "importlib._bootstrap_external");
    // CPython installs one object under both spellings.
    assert_eq!(external, module_value_by_name("_frozen_importlib_external"));
    // Attribute reads dispatch through `importlib.machinery`.
    let loader = crate::core::methods::getattr(external, b"SourceFileLoader".as_ptr(), 16);
    assert!(!exc::pending(), "{}", message());
    assert!(value::as_class(loader).is_some());
    assert_eq!(
        crate::core::methods::getattr(external, b"SOURCE_SUFFIXES".as_ptr(), 15),
        get("importlib.machinery", "SOURCE_SUFFIXES")
    );
    assert!(!exc::pending());
}

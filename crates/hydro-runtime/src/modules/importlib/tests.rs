use super::*;
use crate::exc::MODULE_NOT_FOUND_ERROR;
use crate::value::{as_dict, as_module, as_namespace, encode_int, str_alloc};

fn text(s: &str) -> i64 {
    str_alloc(s.to_string())
}

/// `dict[key]` for a string key, without raising.
fn dict_field(dict: i64, name: &str) -> Option<i64> {
    as_dict(dict)?
        .iter()
        .find_map(|(key, value)| (value::as_str(*key) == Some(name)).then_some(*value))
}

#[test]
fn registered_modules_are_returned_as_module_values() {
    exc::init();
    let math = call("import_module", &[text("math")]);
    let module = as_module(math).expect("module value");
    assert_eq!(module.name(), "math");
    assert!(!exc::pending());
}

#[test]
fn registered_modules_share_sys_modules_identity() {
    exc::init();
    let first = call("import_module", &[text("sys")]);
    let second = call("import_module", &[text("sys")]);
    assert_eq!(first, second);
    assert_eq!(
        Some(first),
        crate::modules::registry_lookup("sys"),
        "import_module must return the sys.modules entry"
    );
    assert_eq!(as_module(first).map(|module| module.name()), Some("sys"));
    assert!(!exc::pending());
}

#[test]
fn unknown_modules_raise_module_not_found() {
    exc::init();
    let missing = call("import_module", &[text("definitely_not_a_module")]);
    assert_eq!(
        exc::pending_tag(),
        i64::from(MODULE_NOT_FOUND_ERROR),
        "unknown imports must fail instead of returning a namespace"
    );
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No module named 'definitely_not_a_module'"
    );
    assert!(as_namespace(missing).is_none());
    assert!(as_module(missing).is_none());

    exc::init();
    call("import_module", &[text("rich.not_a_width_table")]);
    assert_eq!(exc::pending_tag(), i64::from(MODULE_NOT_FOUND_ERROR));
}

#[test]
fn dotted_user_submodules_and_relative_names_resolve() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    // Compiled modules register themselves through the `__name__` global
    // their initializer stores, dotted submodules included.
    crate::core::globals::set("pkg", "__name__", text("pkg"));
    crate::core::globals::set("pkg.sub", "__name__", text("pkg.sub"));
    crate::core::globals::set("pkg.sub", "value", encode_int(7).expect("small integer"));

    let submodule = call("import_module", &[text("pkg.sub")]);
    assert!(!exc::pending());
    assert_eq!(
        as_module(submodule).map(|module| module.name()),
        Some("pkg.sub")
    );

    // A relative name resolves against the explicit package first.
    let relative = call("import_module", &[text(".sub"), text("pkg")]);
    assert!(!exc::pending());
    assert_eq!(relative, submodule, "relative import must use the registry");

    // A missing dotted submodule reports the exact requested name.
    exc::clear();
    call("import_module", &[text("pkg.missing")]);
    assert_eq!(exc::pending_tag(), i64::from(MODULE_NOT_FOUND_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No module named 'pkg.missing'; 'pkg' is not a package"
    );

    // A relative name without a package is a `TypeError`, like CPython.
    exc::clear();
    call("import_module", &[text(".sub")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn unicode_tables_get_an_empty_cell_table() {
    exc::init();
    let loaded = call("import_module", &[text("rich._unicode_data.unicode15_0_0")]);
    let pairs = as_namespace(loaded).expect("placeholder namespace");
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, "cell_table");
    let table = as_namespace(pairs[0].1).expect("cell table namespace");
    assert_eq!(table.len(), 3);
    assert!(!exc::pending());
}

#[test]
fn invalid_names_are_rejected() {
    exc::init();
    call("import_module", &[encode_int(1).expect("small integer")]);
    assert!(exc::pending());
    exc::clear();
    call("import_module", &[text("")]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn native_submodules_and_cache_invalidation_are_reachable() {
    exc::init();
    for name in [
        "importlib.util",
        "importlib.machinery",
        "importlib.metadata",
        "importlib.resources",
    ] {
        let module = call("import_module", &[text(name)]);
        assert_eq!(
            as_module(module).map(|module| module.name()),
            Some(name),
            "{name} must resolve to the native module"
        );
        assert!(!exc::pending(), "{name}");
    }
    // Reloading a built-in module is the documented no-op.
    let math = call("import_module", &[text("math")]);
    assert_eq!(call("reload", &[math]), math);
    assert_eq!(call("invalidate_caches", &[]), value::NONE);
    assert!(!exc::pending());
}

#[test]
fn reloading_a_compiled_module_reports_the_missing_executor() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    crate::core::globals::set("pkg.reloadable", "__name__", text("pkg.reloadable"));
    let module = call("import_module", &[text("pkg.reloadable")]);
    exc::clear();
    call("reload", &[module]);
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert!(
        value::to_string(exc::pending_value()).contains("no runtime execution engine"),
        "{}",
        value::to_string(exc::pending_value())
    );

    // A module-like namespace is not a module value.
    exc::clear();
    let namespace = value::namespace_new(vec![("__name__".to_string(), text("ghost"))]);
    call("reload", &[namespace]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn main_module_is_always_importable() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    // The entry program is compiled under `__main__`; expose its module
    // value even before it binds a global.
    let main = call("import_module", &[text("__main__")]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        as_module(main).map(|module| module.name()),
        Some("__main__")
    );
    assert_eq!(crate::modules::registry_lookup("__main__"), Some(main));

    // Bindings of the entry module stay visible through the same value.
    crate::core::globals::set("__main__", "entry", encode_int(11).expect("small int"));
    let again = call("import_module", &[text("__main__")]);
    assert_eq!(again, main);
    assert_eq!(
        crate::modules::module_get_by_name("__main__", "entry"),
        encode_int(11).expect("small int")
    );

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn run_module_returns_the_compiled_module_namespace() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    crate::core::globals::set("rmod", "__name__", text("rmod"));
    crate::core::globals::set("rmod", "__file__", text("/tmp/hydro-rmod.py"));
    crate::core::globals::set("rmod", "__doc__", text("module doc"));
    crate::core::globals::set("rmod", "x", encode_int(7).expect("small int"));

    let result = run_module(&[text("rmod"), value::NONE, text("__main__")]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert!(as_dict(result).is_some(), "run_module returns a dict");
    assert_eq!(
        dict_field(result, "__name__").and_then(value::as_str),
        Some("__main__")
    );
    assert_eq!(
        dict_field(result, "x"),
        Some(encode_int(7).expect("small int"))
    );
    assert_eq!(
        dict_field(result, "__package__").and_then(value::as_str),
        Some("")
    );
    assert_eq!(
        dict_field(result, "__file__").and_then(value::as_str),
        Some("/tmp/hydro-rmod.py")
    );
    assert_eq!(
        dict_field(result, "__doc__").and_then(value::as_str),
        Some("module doc")
    );
    let spec = dict_field(result, "__spec__").expect("__spec__");
    assert_eq!(machinery::spec_name(spec).as_deref(), Some("rmod"));
    assert_eq!(
        dict_field(result, "__loader__"),
        value::instance_attr(spec, "loader")
    );

    // `run_name=None` defaults to the module name.
    let default = run_module(&[text("rmod")]);
    assert_eq!(
        dict_field(default, "__name__").and_then(value::as_str),
        Some("rmod")
    );

    // `init_globals` is merged first; the metadata attributes win.
    let init = value::dict_new(vec![
        (text("z"), encode_int(5).expect("small int")),
        (text("__name__"), text("ignored")),
    ]);
    let roots = crate::heap::root_values(&[init]);
    let merged = run_module(&[text("rmod"), init]);
    crate::heap::release_roots(roots);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        dict_field(merged, "z"),
        Some(encode_int(5).expect("small int"))
    );
    assert_eq!(
        dict_field(merged, "__name__").and_then(value::as_str),
        Some("rmod")
    );

    // `init_globals` must be a mapping once the module is executable.
    exc::clear();
    run_module(&[text("rmod"), encode_int(1).expect("small int")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "'int' object is not iterable"
    );

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn run_module_binds_keywords_like_the_native_signature() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    crate::core::globals::set("kwmod", "__name__", text("kwmod"));
    crate::core::globals::set("kwmod", "value", encode_int(3).expect("small int"));

    let result = runpy_call_kw(
        "run_module",
        &[text("kwmod")],
        &[
            ("run_name".to_string(), text("__main__")),
            ("alter_sys".to_string(), value::NONE),
        ],
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        dict_field(result, "__name__").and_then(value::as_str),
        Some("__main__")
    );
    assert_eq!(
        dict_field(result, "value"),
        Some(encode_int(3).expect("small int"))
    );

    exc::clear();
    runpy_call_kw(
        "run_module",
        &[text("kwmod")],
        &[("mod_name".to_string(), text("other"))],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert!(
        value::to_string(exc::pending_value()).contains("multiple values"),
        "{}",
        value::to_string(exc::pending_value())
    );

    exc::clear();
    runpy_call_kw(
        "run_module",
        &[text("kwmod")],
        &[("unknown".to_string(), value::NONE)],
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));

    crate::core::globals::reset();
    exc::init();
}

#[test]
fn run_module_reports_native_and_missing_modules_like_cpython() {
    exc::init();
    // A native module has no code object to execute.
    run_module(&[text("sys")]);
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No code object available for sys"
    );

    // An unknown name keeps CPython's exact message (no quotes).
    exc::clear();
    run_module(&[text("definitely_not_a_module")]);
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No module named definitely_not_a_module"
    );

    // Relative names, non-string names and non-mapping init globals.
    exc::clear();
    run_module(&[text(".sibling")]);
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "Relative module names not supported"
    );

    exc::clear();
    run_module(&[encode_int(1).expect("small int")]);
    assert_eq!(exc::pending_tag(), i64::from(exc::ATTRIBUTE_ERROR));
    assert!(
        value::to_string(exc::pending_value()).contains("has no attribute 'startswith'"),
        "{}",
        value::to_string(exc::pending_value())
    );

    exc::clear();
    run_module(&[text("math"), encode_int(1).expect("small int")]);
    // The module check happens first: CPython never reaches `init_globals`
    // for a module with no code object.
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No code object available for math"
    );
    exc::clear();
}

#[test]
fn run_module_redirects_packages_to_main() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    crate::core::globals::set("pkg", "__name__", text("pkg"));
    crate::core::globals::set(
        "pkg",
        "__file__",
        text("/tmp/hydro-pkg-test/pkg/__init__.py"),
    );
    crate::core::globals::set("pkg.__main__", "__name__", text("pkg.__main__"));
    crate::core::globals::set("pkg.__main__", "m", encode_int(9).expect("small int"));

    let main = run_module(&[text("pkg")]);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        dict_field(main, "__name__").and_then(value::as_str),
        Some("pkg.__main__")
    );
    assert_eq!(
        dict_field(main, "m"),
        Some(encode_int(9).expect("small int"))
    );
    assert_eq!(
        dict_field(main, "__package__").and_then(value::as_str),
        Some("pkg")
    );

    // A package without `__main__` reports CPython's exact message.
    crate::core::globals::set("solo", "__name__", text("solo"));
    crate::core::globals::set(
        "solo",
        "__file__",
        text("/tmp/hydro-pkg-test/solo/__init__.py"),
    );
    exc::clear();
    run_module(&[text("solo")]);
    assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No module named solo.__main__; 'solo' is a package and cannot be directly executed"
    );

    crate::core::globals::reset();
    exc::init();
}

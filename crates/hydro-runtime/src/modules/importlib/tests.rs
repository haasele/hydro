#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;
use crate::modules::helpers::test_support::call as test_call;
use crate::exc::MODULE_NOT_FOUND_ERROR;
use crate::value::{as_dict, as_module, as_namespace, encode_int, str_alloc};

/// Existing tests exercise this module's positional dispatcher directly.
fn call(function: &str, args: &[i64]) -> i64 {
    super::call(function, args)
}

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

#[test]
fn importlib_and_fractions_are_reachable() {
    exc::init();
    let table = test_call(
        "importlib",
        "import_module",
        &[string("rich._unicode_data")],
    );
    assert!(value::as_namespace(table).is_some());
    let math = test_call("importlib", "import_module", &[string("math")]);
    assert_eq!(
        value::as_module(math).map(|module| module.name()),
        Some("math")
    );
    let fraction = test_call("fractions", "Fraction", &[int(1), int(4)]);
    assert_eq!(
        value::as_float(test_call(
            "fractions",
            "Fraction.__float__",
            &[fraction]
        )),
        Some(0.25)
    );
    assert!(!exc::pending());
}

#[test]
fn frozen_importlib_gcd_import_resolves_absolute_and_relative_names() {
    exc::init();
    let math = test_call("_frozen_importlib", "_gcd_import", &[string("math")]);
    assert_eq!(
        value::as_module(math).map(|module| module.name()),
        Some("math")
    );
    // A non-zero level resolves against the package; an empty relative
    // name resolves to the package itself, and the entry module always
    // exists, so this needs no registry fixture.
    let main = test_call(
        "_frozen_importlib",
        "_gcd_import",
        &[string(""), string("__main__"), int(1)],
    );
    assert_eq!(
        value::as_module(main).map(|module| module.name()),
        Some("__main__")
    );
    assert!(!exc::pending());

    // `_sanity_check` errors.
    exc::init();
    assert_eq!(
        test_call("_frozen_importlib", "_gcd_import", &[string("")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    assert_eq!(
        test_call(
            "_frozen_importlib",
            "_gcd_import",
            &[string("math"), NONE, int(-1)]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    assert_eq!(
        test_call(
            "_frozen_importlib",
            "_gcd_import",
            &[string("math"), NONE, int(1)]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "__package__ not set to a string");
    exc::clear();

    // More levels than the package has segments.
    assert_eq!(
        test_call(
            "_frozen_importlib",
            "_gcd_import",
            &[string(""), string("__main__"), int(2)]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), IMPORT_ERROR as i64);
    exc::clear();
}

#[test]
fn importlib_submodules_resolve_to_native_modules() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    globals::reset();
    exc::init();
    for name in [
        "importlib.util",
        "importlib.machinery",
        "importlib.metadata",
        "importlib.resources",
    ] {
        let module = test_call("importlib", "import_module", &[string(name)]);
        assert_eq!(
            value::as_module(module).map(|module| module.name()),
            Some(name),
            "{name}"
        );
        // Importing the CPython package would surface its files as origin.
        let spec = get(name, "__spec__");
        assert_eq!(
            value::instance_attr(spec, "origin"),
            Some(NONE),
            "{name} must be native, not a package file"
        );
        assert_eq!(value::as_str(get(name, "__name__")), Some(name));
        assert_eq!(
            get(name, "__loader__"),
            get("importlib.machinery", "BuiltinImporter")
        );
        assert!(!exc::pending(), "{name}");
    }

    // `importlib.util` and friends are attributes of the parent module.
    for short in ["util", "machinery", "metadata", "resources"] {
        let expected = format!("importlib.{short}");
        let module = get("importlib", short);
        assert_eq!(
            value::as_module(module).map(|module| module.name()),
            Some(expected.as_str()),
            "{expected}"
        );
        assert_eq!(Some(module), crate::modules::registry_lookup(&expected));
    }
    assert_eq!(
        value::as_str(get("importlib", "__package__")),
        Some("importlib")
    );
    assert_eq!(
        value::as_str(get("importlib.util", "__package__")),
        Some("importlib")
    );
}


#[test]
fn importlib_decode_source_honours_bom_cookies_and_errors() {
    exc::init();
    let bytes = |data: &[u8]| value::bytes_new(data.to_vec());

    let plain = test_call("importlib.util", "decode_source", &[bytes(b"x = 1\n")]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(plain), Some("x = 1\n"));

    // A UTF-8 BOM is stripped before decoding.
    let bom = test_call(
        "importlib.util",
        "decode_source",
        &[bytes(b"\xef\xbb\xbfx = 1\n")],
    );
    assert_eq!(value::as_str(bom), Some("x = 1\n"));

    // Universal newlines are translated.
    let newlines = test_call("importlib.util", "decode_source", &[bytes(b"a\r\nb\rc\n")]);
    assert_eq!(value::as_str(newlines), Some("a\nb\nc\n"));

    // A coding cookie on the first or second line selects the codec.
    let latin1 = test_call(
        "importlib.util",
        "decode_source",
        &[bytes(b"# -*- coding: latin-1 -*-\nname = '\xe9'\n")],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(latin1),
        Some("# -*- coding: latin-1 -*-\nname = '\u{e9}'\n")
    );
    let second_line = test_call(
        "importlib.util",
        "decode_source",
        &[bytes(b"# comment\n# coding: iso-8859-1\nname = '\xe9'\n")],
    );
    assert!(
        value::as_str(second_line).is_some_and(|text| text.ends_with("'\u{e9}'\n")),
        "{second_line:?}"
    );

    // Unknown codecs are a SyntaxError; bad data is a UnicodeDecodeError.
    assert_eq!(
        test_call(
            "importlib.util",
            "decode_source",
            &[bytes(b"# coding: klingon\n")]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(crate::exc::SYNTAX_ERROR));
    assert_eq!(message(), "unknown encoding: klingon");

    // A BOM contradicting the cookie is rejected, like tokenize.
    exc::init();
    assert_eq!(
        test_call(
            "importlib.util",
            "decode_source",
            &[bytes(b"\xef\xbb\xbf# coding: latin-1\n")]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(crate::exc::SYNTAX_ERROR));
    assert_eq!(message(), "encoding problem: utf-8");

    // Invalid UTF-8 data raises the codec error.
    exc::init();
    assert_eq!(
        test_call("importlib.util", "decode_source", &[bytes(b"\xff")]),
        NONE
    );
    assert_eq!(
        exc::pending_tag(),
        i64::from(crate::exc::UNICODE_DECODE_ERROR)
    );

    // A decodable cookie line followed by invalid UTF-8 propagates the
    // codec error.
    exc::init();
    assert_eq!(
        test_call(
            "importlib.util",
            "decode_source",
            &[bytes(b"# coding: utf-8\n\xff\n")]
        ),
        NONE
    );
    assert_eq!(
        exc::pending_tag(),
        i64::from(crate::exc::UNICODE_DECODE_ERROR)
    );
    assert!(
        message().contains("'utf-8' codec can't decode byte 0xff"),
        "{}",
        message()
    );
}

#[test]
fn importlib_frozen_surface_and_textwrap_keywords_are_wired() {
    exc::init();
    // `sys.path_hooks` is a real, identity-stable empty list.
    let hooks = get("sys", "path_hooks");
    assert!(value::as_list(hooks).is_some());
    assert!(value::as_list(hooks).expect("list").is_empty());
    assert_eq!(get("sys", "path_hooks"), hooks);

    // `importlib._bootstrap` is a module-like value.
    let bootstrap = get("importlib", "_bootstrap");
    assert_eq!(
        value::as_module(bootstrap).map(|module| module.name()),
        Some("importlib._bootstrap")
    );
    assert_eq!(get("importlib", "_bootstrap"), bootstrap);

    // Machinery loader/finder classes and the zip cache resolve, also
    // through the accelerator alias spellings.
    for name in ["PathFinder", "FileFinder", "SourcelessFileLoader"] {
        assert!(
            value::as_class(get("importlib.machinery", name)).is_some(),
            "{name}"
        );
    }
    let cache = get("importlib.machinery", "_zip_directory_cache");
    assert!(value::as_dict(cache).is_some());
    assert_eq!(
        get("_frozen_importlib_external", "_zip_directory_cache"),
        cache
    );

    // `textwrap` accepts the wrapper keywords through dispatch_kw.
    let text = string("one two three four five");
    let keyword_call = call_kw("textwrap", "wrap", &[text], &[("width", int(10))]);
    let positional = test_call("textwrap", "wrap", &[text, int(10)]);
    assert_eq!(
        value::repr(keyword_call),
        value::repr(positional),
        "keyword and positional wrap differ"
    );

    // `runpy` calls reach the importlib runner (missing module surfaces as
    // an import failure, not an AttributeError for the function name).
    let _ = test_call(
        "runpy",
        "run_module",
        &[string("hydro_no_such_runpy_module")],
    );
    assert!(exc::pending());
    exc::clear();
}

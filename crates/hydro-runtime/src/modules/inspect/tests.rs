#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn number(value_in: i64) -> i64 {
    value::as_integer(value_in).expect("integer")
}

fn string(value_in: i64) -> String {
    value::as_str(value_in).expect("string").to_string()
}

fn attr(obj: i64, name: &str) -> i64 {
    let result = methods::getattr(obj, name.as_ptr(), name.len());
    assert!(!exc::pending(), "attribute {name} raised");
    result
}

fn user_function(name: &str, params: Vec<ParamMeta>, flags: u32) -> i64 {
    let arity = params
        .iter()
        .filter(|param| param.kind.is_positional())
        .count();
    let function = value::function_new_with_flags(1, arity, name.to_string(), flags);
    value::function_set_signature(function, params);
    function
}

#[test]
fn getmodulename_strips_import_suffixes() {
    exc::init();
    let cases = [
        ("/a/b/mod.py", Some("mod")),
        ("mod.py", Some("mod")),
        ("/a/b/mod.pyc", Some("mod")),
        ("dir/mod.abi3.so", Some("mod")),
        ("mod.txt", None),
        ("", None),
        ("dir/", None),
    ];
    for (path, expected) in cases {
        let argument = value::str_alloc(path.to_string());
        let result = call("getmodulename", &[argument]);
        assert!(!exc::pending(), "{path} raised");
        assert_eq!(value::as_str(result), expected, "{path}");
    }
    // The result is a plain `str`, and a real extension suffix (`.so`) is
    // recognized too.
    assert_eq!(
        value::as_str(call(
            "getmodulename",
            &[value::str_alloc("x.so".to_string())]
        )),
        Some("x")
    );
    exc::init();
    let _ = call("getmodulename", &[value::encode_int(3).unwrap_or(NONE)]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("expected str, bytes or os.PathLike object, not int"));
    exc::clear();
}

fn signature_of(obj: i64) -> i64 {
    let result = call("signature", &[obj]);
    assert!(!exc::pending(), "signature() raised");
    result
}

fn parameter_names(signature: i64) -> Vec<String> {
    dict_pairs(attr(signature, "parameters"))
        .into_iter()
        .map(|(key, _)| string(key))
        .collect()
}

fn parameter_at(signature: i64, name: &str) -> i64 {
    dict_lookup_name(attr(signature, "parameters"), name).expect("parameter")
}

#[test]
fn cleandoc_dedents_and_trims() {
    exc::init();
    assert_eq!(
        string(call("cleandoc", &[text("  hello\n    world\n\n")])),
        "hello\nworld"
    );
    assert_eq!(
        string(call("cleandoc", &[text("\n\n  a\n\tb\n")])),
        "a\n      b"
    );
    let error = call("cleandoc", &[integer(1)]);
    assert_eq!(error, NONE);
    assert!(exc::pending());
    let _ = exc::clear();
}

#[test]
fn user_function_signature_has_kinds_and_defaults() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::PosOnly, None),
            param("b", ParamKind::Positional, Some(integer(2))),
            param("args", ParamKind::VarArg, None),
            param("c", ParamKind::KwOnly, Some(integer(5))),
            param("kw", ParamKind::KwArg, None),
        ],
        0,
    );
    let signature = signature_of(function);
    assert_eq!(
        parameter_names(signature),
        vec!["a", "b", "args", "c", "kw"]
    );
    let a = parameter_at(signature, "a");
    assert_eq!(string(attr(a, "name")), "a");
    assert_eq!(number(attr(attr(a, "kind"), "value")), POSITIONAL_ONLY);
    assert_eq!(attr(a, "default"), empty_class());
    let b = parameter_at(signature, "b");
    assert_eq!(number(attr(b, "default")), 2);
    let c = parameter_at(signature, "c");
    assert_eq!(number(attr(attr(c, "kind"), "value")), KEYWORD_ONLY);
    assert_eq!(number(attr(c, "default")), 5);
    assert_eq!(value::to_string(signature), "(a, /, b=2, *args, c=5, **kw)");
}

#[test]
fn parameter_constructor_validates_and_exposes_fields() {
    exc::init();
    let kind = kind_member(POSITIONAL_OR_KEYWORD).expect("kind");
    // CPython keeps `default` and `annotation` keyword-only:
    // `Parameter(name, kind, *, default=..., annotation=...)`.
    let parameter = crate::builtins::call_kw(
        parameter_class(),
        2,
        [text("value"), kind].as_ptr(),
        2,
        [
            text("default"),
            integer(3),
            text("annotation"),
            empty_class(),
        ]
        .as_ptr(),
    );
    assert!(!exc::pending());
    assert_eq!(string(attr(parameter, "name")), "value");
    assert_eq!(attr(parameter, "kind"), kind);
    assert_eq!(number(attr(parameter, "default")), 3);
    assert_eq!(attr(parameter, "annotation"), empty_class());

    let too_many = crate::builtins::call(
        parameter_class(),
        4,
        [text("value"), kind, integer(3), empty_class()].as_ptr(),
    );
    assert_eq!(too_many, NONE);
    assert!(exc::pending());
    let _ = exc::clear();

    let invalid = crate::builtins::call(parameter_class(), 2, [text("1bad"), kind].as_ptr());
    assert_eq!(invalid, NONE);
    assert!(exc::pending());
    let _ = exc::clear();

    let renamed = methods::call(parameter, b"replace".as_ptr(), 7, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(string(attr(renamed, "name")), "value");
}

#[test]
fn parameter_constructor_stores_the_kind_member() {
    exc::init();
    // `Parameter("x", Parameter.KEYWORD_ONLY).kind is Parameter.KEYWORD_ONLY`
    let keyword_only = kind_member(KEYWORD_ONLY).expect("kind");
    let parameter =
        crate::builtins::call(parameter_class(), 2, [text("x"), keyword_only].as_ptr());
    assert!(!exc::pending());
    let kind = attr(parameter, "kind");
    assert!(is_instance_of(kind, parameter_kind_class()));
    assert_eq!(kind, keyword_only);
    assert_eq!(number(attr(kind, "value")), KEYWORD_ONLY);
    // The module-level constant and the stored field are the same member.
    assert_eq!(attr(parameter_class(), "KEYWORD_ONLY"), kind);
    // `parameter_kind_index` reads the stored member, not a raw integer.
    assert_eq!(parameter_kind_index(parameter), KEYWORD_ONLY);

    // Integer kinds are coerced to their member, as CPython does.
    let from_integer = crate::builtins::call(
        parameter_class(),
        2,
        [text("y"), integer(VAR_POSITIONAL)].as_ptr(),
    );
    assert!(!exc::pending());
    assert_eq!(
        attr(from_integer, "kind"),
        kind_member(VAR_POSITIONAL).expect("kind")
    );

    // Out-of-range integers are still rejected.
    let invalid = crate::builtins::call(
        parameter_class(),
        2,
        [text("z"), integer(KIND_DESCRIPTIONS.len() as i64)].as_ptr(),
    );
    assert_eq!(invalid, NONE);
    assert!(exc::pending());
    let _ = exc::clear();

    // Variadic kinds reject defaults; this check only works when the
    // constructor compares against the right kind index.
    let with_default = crate::builtins::call_kw(
        parameter_class(),
        2,
        [text("args"), kind_member(VAR_KEYWORD).expect("kind")].as_ptr(),
        2,
        [text("default"), integer(1)].as_ptr(),
    );
    assert_eq!(with_default, NONE);
    assert!(exc::pending());
    let _ = exc::clear();

    // `replace` re-runs the constructor and keeps the stored kind a member.
    let replaced = methods::call(from_integer, b"replace".as_ptr(), 7, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(
        attr(replaced, "kind"),
        kind_member(VAR_POSITIONAL).expect("kind")
    );
    assert_eq!(parameter_kind_index(replaced), VAR_POSITIONAL);
}

#[test]
fn module_kind_constants_resolve_kind_members() {
    exc::init();
    // Never reset the heap here (or anywhere else in a unit test): the
    // heap, its cached classes and the `inspect` registry are shared with
    // every concurrently running test, so a process-global reset would
    // invalidate class pointers another test is still using.

    // Reading the module attribute must materialize the kind class and its
    // member instead of returning `None`; both are created lazily on first
    // use and then shared for the lifetime of the heap.
    let kind = constant("_POSITIONAL_OR_KEYWORD");
    assert_ne!(kind, NONE);
    assert!(is_instance_of(kind, parameter_kind_class()));
    assert_eq!(string(attr(kind, "name")), "POSITIONAL_OR_KEYWORD");
    assert_eq!(number(attr(kind, "value")), POSITIONAL_OR_KEYWORD);
    assert_eq!(string(attr(kind, "description")), "positional or keyword");

    for (index, (name, description)) in KIND_DESCRIPTIONS.iter().enumerate() {
        let member = constant(&format!("_{name}"));
        assert!(is_instance_of(member, parameter_kind_class()), "{name}");
        assert_eq!(number(attr(member, "value")), index as i64, "{name}");
        assert_eq!(string(attr(member, "description")), *description, "{name}");
        // The lazy accessor, the module constant and the class attribute
        // all resolve to the same cached member.
        assert_eq!(kind_member(index as i64), Some(member), "{name}");
        assert_eq!(attr(parameter_kind_class(), name), member, "{name}");
        assert_eq!(constant(&format!("_{name}")), member, "{name}");
    }

    // Out-of-range indices stay absent rather than materializing anything.
    assert_eq!(kind_member(-1), None);
    assert_eq!(kind_member(KIND_DESCRIPTIONS.len() as i64), None);
}

#[test]
fn signature_bind_maps_arguments_and_defaults() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::Positional, None),
            param("b", ParamKind::Positional, None),
            param("c", ParamKind::Positional, Some(integer(3))),
        ],
        0,
    );
    let signature = signature_of(function);
    let bound = methods::call(
        signature,
        b"bind".as_ptr(),
        4,
        2,
        [integer(1), integer(2)].as_ptr(),
    );
    assert!(!exc::pending());
    let arguments = attr(bound, "arguments");
    assert_eq!(number(dict_lookup_name(arguments, "a").expect("a")), 1);
    assert_eq!(number(dict_lookup_name(arguments, "b").expect("b")), 2);
    assert!(dict_lookup_name(arguments, "c").is_none());

    let defaults = methods::call(bound, b"apply_defaults".as_ptr(), 14, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(defaults, NONE);
    assert_eq!(
        number(dict_lookup_name(attr(bound, "arguments"), "c").expect("c")),
        3
    );
}

#[test]
fn class_signature_uses_init_and_strips_self() {
    exc::init();
    let init = user_function(
        "__init__",
        vec![
            param("self", ParamKind::Positional, None),
            param("x", ParamKind::Positional, None),
            param("y", ParamKind::Positional, Some(integer(7))),
        ],
        0,
    );
    let mut guard = Roots::new();
    guard.keep(&[init]);
    let class = value::class_new_full(
        "C".to_string(),
        NONE,
        vec![("__init__".to_string(), init, MethodKind::Normal)],
        Vec::new(),
    );
    let signature = signature_of(class);
    assert_eq!(parameter_names(signature), vec!["x", "y"]);
    assert_eq!(value::to_string(signature), "(x, y=7)");
}

#[test]
fn native_function_and_builtin_signatures() {
    exc::init();
    let sqrt = value::native_function_new("math", "sqrt", 1);
    let signature = signature_of(sqrt);
    assert_eq!(parameter_names(signature), vec!["arg1"]);
    assert_eq!(
        number(attr(attr(parameter_at(signature, "arg1"), "kind"), "value")),
        POSITIONAL_ONLY
    );

    let len = value::builtin_function_new(hydro_ir::Builtin::Len);
    let signature = signature_of(len);
    assert_eq!(parameter_names(signature), vec!["obj"]);
    assert_eq!(
        number(attr(attr(parameter_at(signature, "obj"), "kind"), "value")),
        POSITIONAL_ONLY
    );

    let int = value::builtin_function_new(hydro_ir::Builtin::Int);
    let error = call("signature", &[int]);
    assert_eq!(error, NONE);
    assert!(exc::pending());
    let _ = exc::clear();
}

#[test]
fn partial_signature_removes_bound_arguments() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::Positional, None),
            param("b", ParamKind::Positional, None),
            param("c", ParamKind::Positional, Some(integer(3))),
        ],
        0,
    );
    let partial = value::partial_new(function, vec![integer(1)]);
    let signature = signature_of(partial);
    assert_eq!(parameter_names(signature), vec!["b", "c"]);
    assert_eq!(number(attr(parameter_at(signature, "c"), "default")), 3);

    let keyword_partial = value::partial_new_with_keywords(
        function,
        Vec::new(),
        vec![("a".to_string(), integer(4))],
    );
    let signature = signature_of(keyword_partial);
    assert_eq!(parameter_names(signature), vec!["a", "b", "c"]);
    assert_eq!(
        number(attr(attr(parameter_at(signature, "a"), "kind"), "value")),
        KEYWORD_ONLY
    );
    assert_eq!(number(attr(parameter_at(signature, "a"), "default")), 4);
}

#[test]
fn getfullargspec_reports_namedtuple_fields() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::PosOnly, None),
            param("b", ParamKind::Positional, Some(integer(2))),
            param("args", ParamKind::VarArg, None),
            param("c", ParamKind::KwOnly, Some(integer(5))),
            param("kw", ParamKind::KwArg, None),
        ],
        0,
    );
    let specification = call("getfullargspec", &[function]);
    assert!(!exc::pending());
    let args: Vec<String> = value::as_list(attr(specification, "args"))
        .expect("args list")
        .iter()
        .map(|item| string(*item))
        .collect();
    assert_eq!(args, vec!["a", "b"]);
    assert_eq!(string(attr(specification, "varargs")), "args");
    assert_eq!(string(attr(specification, "varkw")), "kw");
    let defaults = value::as_tuple(attr(specification, "defaults")).expect("defaults");
    assert_eq!(defaults.len(), 1);
    assert_eq!(number(defaults[0]), 2);
    let kwonly: Vec<String> = value::as_list(attr(specification, "kwonlyargs"))
        .expect("kwonlyargs")
        .iter()
        .map(|item| string(*item))
        .collect();
    assert_eq!(kwonly, vec!["c"]);
    let kwdefaults = attr(specification, "kwonlydefaults");
    assert_eq!(number(dict_lookup_name(kwdefaults, "c").expect("c")), 5);
    let length = methods::call(specification, b"__len__".as_ptr(), 7, 0, std::ptr::null());
    assert_eq!(number(length), 7);
    assert_eq!(
        namedtuple_getitem(specification, integer(1)),
        attr(specification, "varargs")
    );
    assert_eq!(
        namedtuple_getitem(specification, integer(0)),
        attr(specification, "args")
    );
}

#[test]
fn getfullargspec_collects_trailing_positional_defaults() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::Positional, None),
            param("b", ParamKind::Positional, Some(integer(2))),
            param("c", ParamKind::Positional, Some(integer(3))),
            param("d", ParamKind::KwOnly, Some(integer(4))),
        ],
        0,
    );
    let specification = call("getfullargspec", &[function]);
    assert!(!exc::pending());
    let defaults = value::as_tuple(attr(specification, "defaults")).expect("defaults");
    assert_eq!(defaults.len(), 2);
    assert_eq!(number(defaults[0]), 2);
    assert_eq!(number(defaults[1]), 3);
    // The keyword-only default belongs to `kwonlydefaults`, never to
    // `defaults`.
    let kwdefaults = attr(specification, "kwonlydefaults");
    assert_eq!(number(dict_lookup_name(kwdefaults, "d").expect("d")), 4);
    assert!(!defaults.iter().any(|value_in| number(*value_in) == 4));
}

#[test]
fn getfullargspec_reports_empty_defaults_without_positional_defaults() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::PosOnly, None),
            param("b", ParamKind::Positional, None),
        ],
        0,
    );
    let specification = call("getfullargspec", &[function]);
    assert!(!exc::pending());
    let args: Vec<String> = value::as_list(attr(specification, "args"))
        .expect("args list")
        .iter()
        .map(|item| string(*item))
        .collect();
    assert_eq!(args, vec!["a", "b"]);
    let defaults = value::as_tuple(attr(specification, "defaults")).expect("defaults");
    assert_eq!(defaults.len(), 0);
    assert_eq!(attr(specification, "kwonlydefaults"), NONE);
}

#[test]
fn getcallargs_applies_defaults() {
    exc::init();
    let function = user_function(
        "f",
        vec![
            param("a", ParamKind::Positional, None),
            param("b", ParamKind::Positional, Some(integer(9))),
        ],
        0,
    );
    let mapping = call("getcallargs", &[function, integer(1)]);
    assert!(!exc::pending());
    assert_eq!(number(dict_lookup_name(mapping, "a").expect("a")), 1);
    assert_eq!(number(dict_lookup_name(mapping, "b").expect("b")), 9);
}

#[test]
fn predicates_cover_runtime_callables() {
    exc::init();
    let function = user_function("f", vec![param("x", ParamKind::Positional, None)], 0);
    assert_eq!(call("isfunction", &[function]), TRUE);
    assert_eq!(call("ismethod", &[function]), FALSE);
    let generator = user_function(
        "g",
        vec![param("x", ParamKind::Positional, None)],
        value::FUNCTION_FLAG_GENERATOR,
    );
    assert_eq!(call("isgeneratorfunction", &[generator]), TRUE);
    let coroutine = user_function(
        "c",
        vec![param("x", ParamKind::Positional, None)],
        value::FUNCTION_FLAG_ASYNC,
    );
    assert_eq!(call("iscoroutinefunction", &[coroutine]), TRUE);
    let async_generator = user_function(
        "ag",
        vec![param("x", ParamKind::Positional, None)],
        value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR,
    );
    assert_eq!(call("isasyncgenfunction", &[async_generator]), TRUE);
    assert_eq!(call("iscoroutinefunction", &[async_generator]), FALSE);
    let len = value::builtin_function_new(hydro_ir::Builtin::Len);
    assert_eq!(call("isbuiltin", &[len]), TRUE);
    assert_eq!(call("isroutine", &[len]), TRUE);
    assert_eq!(call("isclass", &[parameter_class()]), TRUE);
    assert_eq!(call("isclass", &[function]), FALSE);
    assert_eq!(call("isframe", &[function]), FALSE);
    assert_eq!(call("iscode", &[function]), FALSE);
    // Without a running Hydro activation there is no frame to report;
    // `currentframe` raises the same `ValueError` as `sys._getframe(0)`.
    let _ = call("currentframe", &[]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    let _ = exc::clear();
    assert_eq!(
        value::as_list(call("stack", &[])).map(|frames| frames.len()),
        Some(0)
    );
}

#[test]
fn markcoroutinefunction_marks_without_a_code_object() {
    exc::init();
    let function = user_function("f", vec![param("x", ParamKind::Positional, None)], 0);
    assert_eq!(call("iscoroutinefunction", &[function]), FALSE);
    // The marker is set on the callable and returned as-is.
    assert_eq!(call("markcoroutinefunction", &[function]), function);
    assert_eq!(call("iscoroutinefunction", &[function]), TRUE);
    assert!(!exc::pending());

    // A bound method marks its underlying function, like CPython.
    let class = value::class_new("C".to_string(), NONE, vec![("m".to_string(), function)]);
    let instance = value::instance_new(class);
    let bound = methods::getattr(instance, "m".as_ptr(), 1);
    assert!(!exc::pending());
    assert_eq!(call("markcoroutinefunction", &[bound]), function);
    assert_eq!(call("iscoroutinefunction", &[bound]), TRUE);

    // Native callables have no writable function metadata: the failure is
    // explicit instead of a silent no-op.
    exc::init();
    let len = value::builtin_function_new(hydro_ir::Builtin::Len);
    call("markcoroutinefunction", &[len]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    exc::clear();
}

#[test]
fn getdoc_cleans_class_docstring() {
    exc::init();
    let class = value::class_new_full(
        "Doc".to_string(),
        NONE,
        Vec::new(),
        vec![("__doc__".to_string(), text("  Hello\n    world\n"))],
    );
    assert_eq!(string(call("getdoc", &[class])), "Hello\nworld");
    let function = user_function("f", Vec::new(), 0);
    assert_eq!(call("getdoc", &[function]), NONE);
}

#[test]
fn getmembers_filters_and_sorts() {
    exc::init();
    let method = user_function(
        "method",
        vec![param("self", ParamKind::Positional, None)],
        0,
    );
    let mut guard = Roots::new();
    guard.keep(&[method]);
    let class = value::class_new_full(
        "Members".to_string(),
        NONE,
        vec![("method".to_string(), method, MethodKind::Normal)],
        vec![("constant".to_string(), integer(4))],
    );
    let members = call("getmembers", &[class]);
    assert!(!exc::pending());
    let names: Vec<String> = value::as_list(members)
        .expect("members")
        .iter()
        .map(|pair| string(value::as_tuple(*pair).expect("pair")[0]))
        .collect();
    assert!(names.contains(&"constant".to_string()));
    assert!(names.contains(&"method".to_string()));
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);

    let functions = call(
        "getmembers",
        &[
            class,
            value::native_function_new("inspect", "isfunction", 1),
        ],
    );
    assert!(!exc::pending());
    let function_names: Vec<String> = value::as_list(functions)
        .expect("members")
        .iter()
        .map(|pair| string(value::as_tuple(*pair).expect("pair")[0]))
        .collect();
    assert!(function_names.contains(&"method".to_string()));
    assert!(!function_names.contains(&"constant".to_string()));
}

#[test]
fn getattr_static_does_not_invoke_descriptors() {
    exc::init();
    let init = user_function(
        "__init__",
        vec![param("self", ParamKind::Positional, None)],
        0,
    );
    let getter = user_function(
        "getter",
        vec![param("self", ParamKind::Positional, None)],
        0,
    );
    let mut guard = Roots::new();
    guard.keep(&[init, getter]);
    let class = value::class_new_full(
        "Static".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, MethodKind::Normal),
            ("value".to_string(), getter, MethodKind::Property),
        ],
        Vec::new(),
    );
    let instance = value::instance_new(class);
    guard.keep(&[instance]);
    let raw = call("getattr_static", &[instance, text("value")]);
    assert!(!exc::pending());
    assert_eq!(raw, getter);
    let missing = call("getattr_static", &[instance, text("absent"), integer(11)]);
    assert_eq!(number(missing), 11);
    let error = call("getattr_static", &[instance, text("absent")]);
    assert_eq!(error, NONE);
    assert!(exc::pending());
    let _ = exc::clear();
}

#[test]
fn getfile_and_getmodule_use_module_metadata() {
    exc::init();
    globals::set(
        "inspect_test_module",
        "__file__",
        text("/tmp/inspect_test.py"),
    );
    let module = value::module_value("inspect_test_module".to_string());
    assert_eq!(string(call("getfile", &[module])), "/tmp/inspect_test.py");
    assert_eq!(
        value::as_module(call("getmodule", &[module])).map(|state| state.name().to_string()),
        Some("inspect_test_module".to_string())
    );
    let cleandoc = value::native_function_new("inspect", "cleandoc", 1);
    assert_eq!(
        value::as_module(call("getmodule", &[cleandoc])).map(|state| state.name().to_string()),
        Some("inspect".to_string())
    );
}

/// `inspect.getmodule` and `__globals__` recover a Python function's owner
/// so `doctest.DocTestFinder` can decide module membership without
/// `'function' object has no attribute '__globals__'`.
#[test]
fn getmodule_tracks_python_function_owner() {
    exc::init();
    let module_name = "inspect_test_function_owner";
    let function = user_function("probe", Vec::new(), 0);
    globals::set(module_name, "probe", function);

    let module = call("getmodule", &[function]);
    assert!(!exc::pending(), "getmodule raised");
    assert_eq!(
        value::as_module(module).map(|state| state.name().to_string()),
        Some(module_name.to_string())
    );
    // The module object must be the one `sys.modules` holds: doctest
    // compares with `is`, so a freshly allocated module value would not do.
    assert_eq!(
        module,
        crate::modules::registry_lookup(module_name).expect("registered")
    );
    // The recovered namespace is the same live mapping as `module.__dict__`.
    assert_eq!(
        attr(function, "__globals__"),
        crate::modules::module_dict(module_name)
    );
    assert_eq!(
        call("getattr_static", &[function, text("__globals__")]),
        crate::modules::module_dict(module_name)
    );

    // A method is not bound in module globals; its owner is found through
    // the class namespace and the class's `__module__`.
    let method = user_function("method", Vec::new(), 0);
    crate::heap::add_global_root(method);
    let class = value::class_new_full(
        "Probe".to_string(),
        NONE,
        vec![("method".to_string(), method, MethodKind::Normal)],
        vec![("__module__".to_string(), text(module_name))],
    );
    globals::set(module_name, "Probe", class);
    assert_eq!(
        value::as_module(call("getmodule", &[method])).map(|state| state.name().to_string()),
        Some(module_name.to_string())
    );
    assert_eq!(
        attr(method, "__globals__"),
        crate::modules::module_dict(module_name)
    );

    // Classes answer from `__module__`; a function with no reachable owner
    // reports `None` instead of guessing.
    assert_eq!(
        value::as_module(call("getmodule", &[class])).map(|state| state.name().to_string()),
        Some(module_name.to_string())
    );
    let lone = user_function("lone", Vec::new(), 0);
    assert_eq!(call("getmodule", &[lone]), NONE);
    assert!(!exc::pending());
}

#[test]
fn private_mro_and_class_namespace_helpers() {
    exc::init();
    // `_sentinel` is one stable object: `find_name_in_mro` compares it
    // with `is` to detect an omitted default.
    let marker = constant("_sentinel");
    assert_eq!(marker, constant("_sentinel"));
    assert_ne!(marker, NONE);
    assert!(value::instance_class_value(marker).is_some());

    let attribute = value::str_alloc("shared".to_string());
    let base = value::class_new_full(
        "Base".to_string(),
        NONE,
        Vec::new(),
        vec![("shared".to_string(), attribute)],
    );
    let derived = value::class_new("Derived".to_string(), base, Vec::new());
    let roots = heap::root_values(&[base, derived, attribute]);
    assert!(!exc::pending());

    // `_static_getmro` is `type.__dict__['__mro__'].__get__(cls)`.
    let mro = call("_static_getmro", &[derived]);
    assert!(!exc::pending());
    let mro = value::as_tuple(mro).expect("mro tuple");
    assert_eq!(mro.first().copied(), Some(derived));
    assert!(mro.contains(&base));

    // The class namespace mapping exposes the class's own attributes and
    // no inherited ones.
    let namespace = call("_get_dunder_dict_of_class", &[derived]);
    assert!(!exc::pending());
    assert_eq!(dict_lookup_name(namespace, "shared"), None);
    let base_namespace = call("_get_dunder_dict_of_class", &[base]);
    assert!(!exc::pending());
    assert_eq!(dict_lookup_name(base_namespace, "shared"), Some(attribute));

    // Both helpers reject a non-class operand the way the `type`
    // descriptors do.
    exc::init();
    let _ = call("_static_getmro", &[integer(3)]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    exc::init();
    let _ = call("_get_dunder_dict_of_class", &[integer(3)]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    heap::release_roots(roots);
}

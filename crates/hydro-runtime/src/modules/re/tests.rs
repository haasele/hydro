use super::*;

fn text(raw: &str) -> i64 {
    value::str_alloc(raw.to_string())
}

#[test]
fn pattern_and_match_classes_describe_compiled_values() {
    exc::init();
    let compiled = call("compile", &[text("a+")]);
    assert!(!exc::pending());
    assert!(value::as_pattern(compiled).is_some());

    // `re.Pattern`/`re.Match` are the classes `type()` reports, so
    // identity and `isinstance` agree.
    let pattern_class = constant("Pattern");
    let match_class = constant("Match");
    assert_eq!(value::class_display_name(pattern_class), Some("Pattern"));
    assert_eq!(value::class_display_name(match_class), Some("Match"));
    assert_eq!(value::type_class(compiled), pattern_class);
    assert!(value::truthy(crate::builtins::isinstance(
        compiled,
        pattern_class
    )));
    assert!(!value::truthy(crate::builtins::isinstance(
        compiled,
        match_class
    )));

    let found = call("search", &[compiled, text("caa")]);
    assert!(!exc::pending());
    assert!(value::as_match(found).is_some());
    assert_eq!(value::type_class(found), match_class);
    assert!(value::truthy(crate::builtins::isinstance(
        found,
        match_class
    )));
    assert!(!value::truthy(crate::builtins::isinstance(
        found,
        pattern_class
    )));

    // Both classes are abstract: calling them reports TypeError.
    crate::builtins::call(pattern_class, 1, [text("a")].as_ptr());
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();
}

#[test]
fn invalid_pattern_reports_cpython_pattern_error() {
    exc::init();
    // CPython words this `PatternError: missing ), unterminated subpattern at
    // position 0`, with `msg` excluding the position suffix and `pattern`
    // naming the source.
    call("compile", &[text("(")]);
    let instance = exc::pending_value();
    assert_eq!(value::type_class(instance), pattern_error_class());
    assert_eq!(
        value::instance_attr(instance, "msg").and_then(value::as_str),
        Some("missing ), unterminated subpattern")
    );
    assert_eq!(
        value::instance_attr(instance, "pattern").and_then(value::as_str),
        Some("(")
    );
    assert_eq!(
        value::instance_attr(instance, "pos").and_then(value::as_integer),
        Some(0)
    );
    // The rendered exception text carries the `at position N` suffix.
    assert_eq!(
        message(),
        "missing ), unterminated subpattern at position 0"
    );
    // A traceback renders the module-qualified class name, like CPython's
    // `TracebackException.exc_type_str`.
    let data = value::exception_data(instance).expect("exception payload");
    assert_eq!(
        exc::exception_display_name_for(instance, data),
        "re.PatternError"
    );
    // `repr` keeps the bare class name.
    assert!(value::repr(instance).starts_with("PatternError("));
    exc::init();
}

#[test]
fn atomic_groups_compile_as_non_capturing_groups() {
    exc::init();
    // CPython 3.14's `fnmatch.translate` emits atomic groups; the engine
    // has no atomic groups, so they compile as plain groups.
    let compiled = call("compile", &[text(r"(?s:(?>.*?a).*a)\z")]);
    assert!(!exc::pending());
    assert!(value::as_match(call("match", &[compiled, text("aa")])).is_some());
    assert_eq!(call("match", &[compiled, text("ab")]), NONE);
    assert!(!exc::pending());
}

fn bytes_value(raw: &[u8]) -> i64 {
    value::bytes_new(raw.to_vec())
}

fn bytearray_value(raw: &[u8]) -> i64 {
    value::bytearray_new(raw.to_vec())
}

fn int(raw: i64) -> i64 {
    value::encode_int(raw).expect("int result")
}

fn as_bytes(actual: i64) -> Vec<u8> {
    value::as_bytes(actual)
        .unwrap_or_else(|| panic!("expected bytes, got {}", value::type_name(actual)))
        .to_vec()
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

/// Drains an iterator produced by `finditer` into a `Vec`, matching the
/// element sequence CPython's lazy iterator yields.
fn collect_iter(iter: i64) -> Vec<i64> {
    let mut items = Vec::new();
    let mut out = NONE;
    while crate::core::iter::iter_next(iter, &mut out) == 1 {
        items.push(out);
        out = NONE;
    }
    assert!(!exc::pending(), "finditer iterator raised");
    items
}

#[test]
fn str_patterns_keep_str_semantics() {
    exc::init();

    let found = call("search", &[text("a+"), text("caa")]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(match_method(found, "group", &[])), Some("aa"));
    let span = value::as_tuple(match_method(found, "span", &[])).unwrap();
    assert_eq!(
        span.iter()
            .map(|&v| value::as_integer(v).unwrap())
            .collect::<Vec<_>>(),
        vec![1, 3]
    );

    let all = call("findall", &[text("(a)(b)"), text("abab")]);
    let items = value::as_list(all).unwrap();
    assert_eq!(items.len(), 2);
    let pair = value::as_tuple(items[0]).unwrap();
    assert_eq!(value::as_str(pair[0]), Some("a"));
    assert_eq!(value::as_str(pair[1]), Some("b"));

    let pieces = call("split", &[text("\r\n"), text("a\r\nb\r\n")]);
    let pieces: Vec<_> = value::as_list(pieces)
        .unwrap()
        .iter()
        .map(|&v| value::as_str(v).unwrap().to_string())
        .collect();
    assert_eq!(
        pieces,
        vec!["a".to_string(), "b".to_string(), String::new()]
    );

    let replaced = call("sub", &[text("b+"), text("-"), text("abbbc")]);
    assert_eq!(value::as_str(replaced), Some("a-c"));
}

#[test]
fn compile_accepts_bytes_and_bytearray_patterns() {
    exc::init();
    for pattern in [bytes_value(b"a+"), bytearray_value(b"a+")] {
        let compiled = call("compile", &[pattern]);
        assert!(!exc::pending());
        let state = value::as_pattern(compiled).expect("Pattern");
        assert!(is_bytes_pattern(state));
        let attr = pattern_attr(compiled, "pattern").expect("pattern attribute");
        assert_eq!(as_bytes(attr), b"a+");
        let flags = pattern_attr(compiled, "flags").expect("flags attribute");
        assert_eq!(value::as_integer(flags), Some(0));
        // The internal marker never leaks into the public attribute.
        assert!(!value::repr(compiled).is_empty());
    }
    // Compiled patterns compare by identity, like CPython.
    let first = call("compile", &[bytes_value(b"a+")]);
    let second = call("compile", &[bytes_value(b"a+")]);
    assert!(crate::core::container::equals(first, first));
    assert!(!crate::core::container::equals(first, second));

    // User flags survive; the internal bytes marker is masked out.
    let ascii_pattern = call("compile", &[bytes_value(b"a+"), int(ASCII)]);
    let flags = pattern_attr(ascii_pattern, "flags").expect("flags attribute");
    assert_eq!(value::as_integer(flags), Some(ASCII));
    assert!(is_bytes_pattern(value::as_pattern(ascii_pattern).unwrap()));
    exc::init();
}

#[test]
fn bytes_search_match_and_fullmatch() {
    exc::init();
    let found = call("search", &[bytes_value(b"a(b+)"), bytes_value(b"xabbby")]);
    assert!(!exc::pending());
    assert!(value::as_match(found).is_some());
    assert_eq!(as_bytes(match_method(found, "group", &[])), b"abbb");
    assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"bbb");
    let span = value::as_tuple(match_method(found, "span", &[])).unwrap();
    assert_eq!(
        span.iter()
            .map(|&v| value::as_integer(v).unwrap())
            .collect::<Vec<_>>(),
        vec![1, 5]
    );

    let anchored = call("match", &[bytes_value(b"a+"), bytes_value(b"aaab")]);
    assert_eq!(as_bytes(match_method(anchored, "group", &[])), b"aaa");
    assert_eq!(
        call("match", &[bytes_value(b"a+"), bytes_value(b"baaa")]),
        NONE
    );

    let full = call("fullmatch", &[bytes_value(b"a+"), bytes_value(b"aaa")]);
    assert!(value::as_match(full).is_some());
    assert_eq!(
        call("fullmatch", &[bytes_value(b"a+"), bytes_value(b"aaab")]),
        NONE
    );

    // Case folding stays ASCII for byte patterns.
    let folded = call(
        "search",
        &[bytes_value(b"abc"), bytes_value(b"xABCy"), int(IGNORECASE)],
    );
    assert_eq!(as_bytes(match_method(folded, "group", &[])), b"ABC");
    exc::init();
}

#[test]
fn bytes_finditer_and_groups() {
    exc::init();
    let matches = call("finditer", &[bytes_value(b"a."), bytes_value(b"abac")]);
    assert!(!exc::pending());
    let items = collect_iter(matches);
    assert_eq!(items.len(), 2);
    assert_eq!(as_bytes(match_method(items[0], "group", &[])), b"ab");
    assert_eq!(as_bytes(match_method(items[1], "group", &[])), b"ac");
    let first_span = value::as_tuple(match_method(items[0], "span", &[])).unwrap();
    assert_eq!(value::as_integer(first_span[0]), Some(0));
    assert_eq!(value::as_integer(first_span[1]), Some(2));

    // An optional group that did not participate is None in groups(),
    // while findall substitutes the empty bytes object.
    let optional = call("fullmatch", &[bytes_value(b"(a)(b)?"), bytes_value(b"a")]);
    let groups = value::as_tuple(match_method(optional, "groups", &[])).unwrap();
    assert_eq!(as_bytes(groups[0]), b"a");
    assert_eq!(groups[1], NONE);

    let found = call("findall", &[bytes_value(b"(a)(b)?"), bytes_value(b"a")]);
    let items = value::as_list(found).unwrap();
    let pair = value::as_tuple(items[0]).unwrap();
    assert_eq!(as_bytes(pair[0]), b"a");
    assert_eq!(as_bytes(pair[1]), b"");
    exc::init();
}

#[test]
fn bytes_findall_shapes() {
    exc::init();
    let whole = call("findall", &[bytes_value(b"a."), bytes_value(b"abac")]);
    let whole: Vec<Vec<u8>> = value::as_list(whole)
        .unwrap()
        .iter()
        .map(|&v| as_bytes(v))
        .collect();
    assert_eq!(whole, vec![b"ab".to_vec(), b"ac".to_vec()]);

    let single = call("findall", &[bytes_value(b"a(b)"), bytes_value(b"abx")]);
    let single = value::as_list(single).unwrap();
    assert_eq!(as_bytes(single[0]), b"b");
    exc::init();
}

#[test]
fn bytes_split_on_crlf() {
    exc::init();
    let pieces = call("split", &[bytes_value(b"\r\n"), bytes_value(b"a\r\nb\r\n")]);
    let pieces: Vec<Vec<u8>> = value::as_list(pieces)
        .unwrap()
        .iter()
        .map(|&v| as_bytes(v))
        .collect();
    assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec(), Vec::new()]);

    let limited = call(
        "split",
        &[bytes_value(b"\r\n"), bytes_value(b"a\r\nb\r\nc"), int(1)],
    );
    let limited: Vec<Vec<u8>> = value::as_list(limited)
        .unwrap()
        .iter()
        .map(|&v| as_bytes(v))
        .collect();
    assert_eq!(limited, vec![b"a".to_vec(), b"b\r\nc".to_vec()]);

    let compiled = call("compile", &[bytes_value(b"\r\n")]);
    let pieces = pattern_method(compiled, "split", &[bytes_value(b"a\r\nb")]);
    let pieces: Vec<Vec<u8>> = value::as_list(pieces)
        .unwrap()
        .iter()
        .map(|&v| as_bytes(v))
        .collect();
    assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec()]);
    exc::init();
}

#[test]
fn bytes_sub_and_subn() {
    exc::init();
    let replaced = call(
        "sub",
        &[bytes_value(b"b+"), bytes_value(b"-"), bytes_value(b"abbbc")],
    );
    assert_eq!(as_bytes(replaced), b"a-c");

    let backrefs = call(
        "sub",
        &[
            bytes_value(b"(a)(b)"),
            bytes_value(b"\\2\\1"),
            bytes_value(b"ab"),
        ],
    );
    assert_eq!(as_bytes(backrefs), b"ba");

    let counted = call(
        "sub",
        &[
            bytes_value(b"a"),
            bytes_value(b"x"),
            bytes_value(b"aaa"),
            int(2),
        ],
    );
    assert_eq!(as_bytes(counted), b"xxa");

    let (result, count) = {
        let pair = call(
            "subn",
            &[bytes_value(b"a"), bytes_value(b"x"), bytes_value(b"aaa")],
        );
        let pair = value::as_tuple(pair).expect("subn tuple");
        (as_bytes(pair[0]), value::as_integer(pair[1]).unwrap())
    };
    assert_eq!(result, b"xxx");
    assert_eq!(count, 3);

    // bytearray replacement templates and subjects work like bytes.
    let replaced = call(
        "sub",
        &[
            bytearray_value(b"b+"),
            bytearray_value(b"-"),
            bytearray_value(b"abbbc"),
        ],
    );
    assert_eq!(as_bytes(replaced), b"a-c");
    exc::init();
}

#[test]
fn mixed_domains_raise_type_error() {
    exc::init();
    call("search", &[text("a"), bytes_value(b"a")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        message(),
        "cannot use a string pattern on a bytes-like object"
    );
    exc::init();

    call("search", &[bytes_value(b"a"), text("a")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        message(),
        "cannot use a bytes pattern on a string-like object"
    );
    exc::init();

    let compiled = call("compile", &[bytes_value(b"a")]);
    pattern_method(compiled, "match", &[text("a")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    call("compile", &[int(3)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    call("sub", &[bytes_value(b"a"), text("x"), bytes_value(b"a")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(message(), "replacement must be bytes or callable, not str");
    exc::init();
}

#[test]
fn bytearray_subjects_stay_in_the_bytes_domain() {
    exc::init();
    let found = call("search", &[bytearray_value(b"a+"), bytearray_value(b"caa")]);
    assert!(!exc::pending());
    assert_eq!(as_bytes(match_method(found, "group", &[])), b"aa");
    let pieces = call("split", &[bytes_value(b","), bytearray_value(b"a,b")]);
    let pieces: Vec<Vec<u8>> = value::as_list(pieces)
        .unwrap()
        .iter()
        .map(|&v| as_bytes(v))
        .collect();
    assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec()]);
    exc::init();
}

#[test]
fn bytes_patterns_handle_non_ascii_bytes() {
    exc::init();
    let compiled = call("compile", &[bytes_value(b"(\xff)")]);
    let found = call("search", &[compiled, bytes_value(b"x\xffy")]);
    assert!(!exc::pending());
    assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"\xff");
    let span = value::as_tuple(match_method(found, "span", &[int(1)])).unwrap();
    assert_eq!(value::as_integer(span[0]), Some(1));
    assert_eq!(value::as_integer(span[1]), Some(2));

    // `repr` must not split an encoded character or panic.
    assert!(value::repr(found).contains("re.Match"));
    assert!(value::repr(compiled).contains("re.compile"));

    // Invalid bytes patterns raise `re.PatternError`, never panic.
    call("compile", &[bytes_value(b"(")]);
    assert_eq!(
        value::type_class(exc::pending_value()),
        pattern_error_class()
    );
    exc::init();
}

#[test]
fn sre_facade_namespaces_expose_the_engine_surface() {
    exc::init();
    // `from re import _compiler as _` (the body of the deprecated
    // `sre_compile`, `sre_constants` and `sre_parse` wrappers) binds a
    // module value; repeated reads keep their identity, so `vars(_)` and
    // `is` agree.
    for name in ["_compiler", "_constants", "_parser"] {
        let module = constant(name);
        assert!(!exc::pending(), "re.{name}");
        assert_eq!(value::type_name(module), "module", "re.{name}");
        assert_eq!(module, constant(name), "re.{name} identity");
        let dotted = format!("re.{name}");
        assert_eq!(
            value::as_str(crate::modules::module_get_by_name(&dotted, "__name__")),
            Some(dotted.as_str())
        );
    }

    // The SRE limits are 3.14's: `SRE_CODE` is `Py_UCS4`, and groups are
    // limited to `INT32_MAX / 2`.
    let magic = submodule_constant("re._constants", "MAGIC");
    assert!(!exc::pending());
    assert_eq!(value::as_integer(magic), Some(20_230_612));
    assert_eq!(
        value::as_integer(submodule_constant("re._constants", "MAXREPEAT")),
        Some(u32::MAX as i64)
    );
    assert_eq!(
        value::as_integer(submodule_constant("re._constants", "MAXGROUPS")),
        Some(i32::MAX as i64 / 2)
    );
    // `from ._constants import *` puts the flag bits in all three.
    assert_eq!(
        value::as_integer(submodule_constant("re._compiler", "SRE_FLAG_IGNORECASE")),
        Some(IGNORECASE)
    );
    assert_eq!(
        value::as_integer(submodule_constant("re._parser", "SRE_FLAG_ASCII")),
        Some(ASCII)
    );
    assert_eq!(
        value::as_integer(submodule_constant("re._constants", "SRE_INFO_CHARSET")),
        Some(4)
    );
    // One error class everywhere, and it is the class the engine raises.
    let error = submodule_constant("re._constants", "PatternError");
    assert_eq!(error, submodule_constant("re._constants", "error"));
    assert_eq!(error, submodule_constant("re._compiler", "PatternError"));
    assert_eq!(error, submodule_constant("re._parser", "error"));
    // `re.PatternError` (and its 3.13 alias `re.error`) is the module-level
    // class; CPython's spelling is `class PatternError(Exception)`.
    assert_eq!(error, constant("PatternError"));
    assert_eq!(error, constant("error"));
    assert_eq!(value::class_display_name(error), Some("PatternError"));
    call("compile", &[text("(")]);
    assert_eq!(value::type_class(exc::pending_value()), error);
    exc::init();

    // `_compiler.compile` is the same engine `re.compile` uses.
    let compiled = submodule_call("re._compiler", "compile", &[text("a+")]);
    assert!(!exc::pending());
    assert!(value::as_pattern(compiled).is_some());
    let found = call("search", &[compiled, text("caa")]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(match_method(found, "group", &[])), Some("aa"));

    // `isstring` is exactly `isinstance(obj, (str, bytes))`.
    assert_eq!(
        submodule_call("re._compiler", "isstring", &[text("x")]),
        value::TRUE
    );
    assert_eq!(
        submodule_call("re._compiler", "isstring", &[bytes_value(b"x")]),
        value::TRUE
    );
    assert_eq!(
        submodule_call("re._compiler", "isstring", &[bytearray_value(b"x")]),
        value::FALSE
    );
    assert_eq!(
        submodule_call("re._compiler", "isstring", &[int(1)]),
        value::FALSE
    );
    submodule_call("re._compiler", "isstring", &[]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // No SRE parse trees exist in this engine, so `_parser.parse` is
    // absent instead of fabricated, and `OPCODES` is not invented.
    submodule_constant("re._parser", "parse");
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
    submodule_constant("re._constants", "OPCODES");
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
    submodule_call("re._parser", "parse_template", &[]);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();
}

/// `groupdict()` result as `(key, value)` strings (values render like
/// `str()`, so `None` shows as `None` and bytes show their repr).
fn dict_entries(v: i64) -> Vec<(String, String)> {
    value::as_dict(v)
        .unwrap_or_else(|| panic!("expected dict, got {}", value::type_name(v)))
        .iter()
        .map(|&(key, item)| (value::to_string(key), value::to_string(item)))
        .collect()
}

fn span_numbers(v: i64) -> Vec<i64> {
    value::as_tuple(v)
        .expect("span tuple")
        .iter()
        .map(|&item| value::as_integer(item).expect("int offset"))
        .collect()
}

#[test]
fn named_groups_resolve_on_str_matches() {
    exc::init();
    // Group 1 is anonymous; `epoch` is 2 and the optional `opt` is 3.
    let pattern = text(r"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
    let found = call("search", &[pattern, text("7-12-")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(found, "group", &[text("epoch")])),
        Some("12")
    );
    // The whole-match spelling keeps working, including by number.
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("7-12-")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(2)])),
        Some("12")
    );

    assert_eq!(
        value::as_integer(match_method(found, "start", &[text("epoch")])),
        Some(2)
    );
    assert_eq!(
        value::as_integer(match_method(found, "end", &[text("epoch")])),
        Some(4)
    );
    assert_eq!(
        span_numbers(match_method(found, "span", &[text("epoch")])),
        vec![2, 4]
    );

    // An optional named group that did not participate.
    assert_eq!(match_method(found, "group", &[text("opt")]), NONE);
    assert_eq!(
        value::as_integer(match_method(found, "start", &[text("opt")])),
        Some(-1)
    );
    assert_eq!(
        value::as_integer(match_method(found, "end", &[text("opt")])),
        Some(-1)
    );
    assert_eq!(
        span_numbers(match_method(found, "span", &[text("opt")])),
        vec![-1, -1]
    );

    // Unknown names are CPython's `IndexError: no such group`.
    match_method(found, "group", &[text("nope")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    assert_eq!(message(), "no such group");
    exc::init();
    match_method(found, "start", &[text("nope")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    exc::init();
    match_method(found, "end", &[text("nope")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    exc::init();
    match_method(found, "span", &[text("nope")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    exc::init();
    // A pattern without names has no lookup table at all.
    let plain = call("search", &[text(r"(\d+)"), text("12")]);
    match_method(plain, "group", &[text("epoch")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    exc::init();
}

#[test]
fn groupdict_builds_named_groups_with_default() {
    exc::init();
    let pattern = text(r"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
    let found = call("search", &[pattern, text("7-12-")]);
    assert!(!exc::pending());
    assert_eq!(
        dict_entries(match_method(found, "groupdict", &[])),
        vec![
            ("epoch".to_string(), "12".to_string()),
            ("opt".to_string(), "None".to_string()),
        ]
    );
    assert_eq!(
        dict_entries(match_method(found, "groupdict", &[text("D")])),
        vec![
            ("epoch".to_string(), "12".to_string()),
            ("opt".to_string(), "D".to_string()),
        ]
    );
    // Matched groups ignore the default.
    let full = call("search", &[pattern, text("7-12-a")]);
    assert_eq!(
        dict_entries(match_method(full, "groupdict", &[text("D")])),
        vec![
            ("epoch".to_string(), "12".to_string()),
            ("opt".to_string(), "a".to_string()),
        ]
    );
    // CPython's arity error, without a `Match.` prefix.
    match_method(found, "groupdict", &[text("x"), text("y")]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(message(), "groupdict() takes at most 1 argument (2 given)");
    exc::init();

    // A pattern with no named groups yields an empty dict.
    let plain = call("search", &[text(r"(\d+)"), text("12")]);
    assert_eq!(
        dict_entries(match_method(plain, "groupdict", &[])),
        Vec::new()
    );
    assert_eq!(
        dict_entries(match_method(plain, "groupdict", &[text("D")])),
        Vec::new()
    );
    exc::init();
}

#[test]
fn named_groups_resolve_on_bytes_matches() {
    exc::init();
    let pattern = bytes_value(br"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
    let found = call("search", &[pattern, bytes_value(b"7-12-")]);
    assert!(!exc::pending());
    // Names are `str` even for a bytes pattern; values stay bytes.
    assert_eq!(
        as_bytes(match_method(found, "group", &[text("epoch")])),
        b"12"
    );
    assert_eq!(
        value::as_integer(match_method(found, "start", &[text("epoch")])),
        Some(2)
    );
    assert_eq!(
        value::as_integer(match_method(found, "end", &[text("epoch")])),
        Some(4)
    );
    assert_eq!(
        span_numbers(match_method(found, "span", &[text("epoch")])),
        vec![2, 4]
    );
    assert_eq!(match_method(found, "group", &[text("opt")]), NONE);
    assert_eq!(
        span_numbers(match_method(found, "span", &[text("opt")])),
        vec![-1, -1]
    );
    assert_eq!(
        dict_entries(match_method(found, "groupdict", &[])),
        vec![
            ("epoch".to_string(), "b'12'".to_string()),
            ("opt".to_string(), "None".to_string()),
        ]
    );
    assert_eq!(
        dict_entries(match_method(found, "groupdict", &[bytes_value(b"d")])),
        vec![
            ("epoch".to_string(), "b'12'".to_string()),
            ("opt".to_string(), "b'd'".to_string()),
        ]
    );
    match_method(found, "group", &[text("nope")]);
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    assert_eq!(message(), "no such group");
    exc::init();
    // A bytes subject still carries the names when reached through a
    // compiled pattern and an explicit `endpos`.
    let compiled = call("compile", &[bytes_value(br"(?P<epoch>\d+)")]);
    let sliced = pattern_method(
        compiled,
        "search",
        &[bytes_value(b"xx12yy"), int(2), int(4)],
    );
    assert_eq!(
        as_bytes(match_method(sliced, "group", &[text("epoch")])),
        b"12"
    );
    assert_eq!(
        span_numbers(match_method(sliced, "span", &[text("epoch")])),
        vec![2, 4]
    );
    exc::init();
}

#[test]
fn finditer_matches_keep_capture_names() {
    exc::init();
    let items = call(
        "finditer",
        &[text(r"(?P<key>\w+)=(?P<value>\d+)"), text("a=1 b=2")],
    );
    let items = collect_iter(items);
    assert_eq!(items.len(), 2);
    assert_eq!(
        value::as_str(match_method(items[1], "group", &[text("key")])),
        Some("b")
    );
    assert_eq!(
        dict_entries(match_method(items[0], "groupdict", &[])),
        vec![
            ("key".to_string(), "a".to_string()),
            ("value".to_string(), "1".to_string()),
        ]
    );

    // The compiled-pattern path (`Pattern.search`) keeps them too.
    let compiled = call("compile", &[text(r"(?P<key>\w+)=\d+")]);
    let found = pattern_method(compiled, "search", &[text("xy a=1")]);
    assert_eq!(
        value::as_str(match_method(found, "group", &[text("key")])),
        Some("a")
    );
    exc::init();
}

#[test]
fn octal_escapes_compile_and_match() {
    // Python's `\041`/`\176` are octal (`!`/`~`); the Rust parser rejects
    // them, so they are translated to `\x21`/`\x7E` first.
    exc::init();
    let compiled = call("compile", &[text(r"[\041-\176]+:$")]);
    assert!(!exc::pending(), "octal class failed to compile");
    let matched = pattern_method(compiled, "search", &[text("hello:")]);
    assert!(!exc::pending());
    assert_ne!(matched, NONE);
    assert_eq!(
        translate_octal_escapes(r"[\041-\176]+:$"),
        r"[\x21-\x7E]+:$"
    );
    // `\b` in a class is backspace (json.encoder's ESCAPE pattern); outside a
    // class it stays the word boundary.
    assert_eq!(translate_octal_escapes(r#"[\x00-\x1f\\"\b\f]"#), r#"[\x00-\x1f\\"\x08\f]"#);
    assert_eq!(translate_octal_escapes(r"\bword\b"), r"\bword\b");
    assert_eq!(translate_octal_escapes(r"\0"), r"\x00");
    assert_eq!(translate_octal_escapes(r"\052"), r"\x2A");
    // Inside a character class one/two-digit escapes are octal too.
    assert_eq!(translate_octal_escapes(r"[\1]"), r"[\x01]");
    // Outside a class, `\1` and `\12` stay group backreferences.
    assert_eq!(translate_octal_escapes(r"(a)\1"), r"(a)\1");
    assert_eq!(translate_octal_escapes(r"(a)\12"), r"(a)\12");
}

#[test]
fn literal_braces_are_escaped_but_quantifiers_survive() {
    assert_eq!(escape_literal_braces(r"{\w+}"), r"\{\w+\}");
    assert_eq!(
        escape_literal_braces(r"a{2}b{2,}c{2,3}"),
        r"a{2}b{2,}c{2,3}"
    );
    // Braces inside a character class are already literal; escaping them
    // would change the class contents.
    assert_eq!(escape_literal_braces(r"[{}]"), r"[{}]");
    assert_eq!(escape_literal_braces(r"\{literal\}"), r"\{literal\}");
}

#[test]
fn duplicate_group_names_are_rejected_like_cpython() {
    exc::init();
    // CPython raises `PatternError` for a redefinition; the Rust engine
    // also refuses the duplicate, so no dict can be built.
    call("compile", &[text(r"(?P<a>x)(?P<a>y)")]);
    assert_eq!(
        value::type_class(exc::pending_value()),
        pattern_error_class()
    );
    exc::init();
}

#[test]
fn backreferences_expand_urllib_basic_auth_pattern() {
    exc::init();
    // CPython's `urllib.request.AbstractBasicAuthHandler.rx`: the optional
    // quote group makes the realm end with the same quote it opened with.
    let pattern = r#"(?:^|,)[ \t]*([^ \t,]+)[ \t]+realm=(["']?)([^"']*)\2"#;
    for (header, quote) in [
        (r#"Basic realm="secret""#, "\""),
        ("Basic realm='secret'", "'"),
        ("Basic realm=secret", ""),
    ] {
        let found = call("search", &[text(pattern), text(header)]);
        assert!(!exc::pending(), "{header}");
        assert_ne!(found, NONE, "{header}");
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(0)])),
            Some(header)
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(1)])),
            Some("Basic")
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(2)])),
            Some(quote),
            "{header}"
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(3)])),
            Some("secret")
        );

        // The same expansion is reached through a compiled Pattern and
        // through `finditer`.
        let compiled = call("compile", &[text(pattern), int(IGNORECASE)]);
        assert!(!exc::pending(), "{header}");
        let found = pattern_method(compiled, "search", &[text(header)]);
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(2)])),
            Some(quote),
            "{header}"
        );
        let items = call("finditer", &[text(pattern), text(header)]);
        let items = collect_iter(items);
        assert_eq!(items.len(), 1, "{header}");
    }
    exc::init();
}

#[test]
fn numeric_backreferences_preserve_group_numbering() {
    exc::init();
    let found = call("search", &[text(r"(a)(b)\2\1"), text("abba")]);
    assert!(!exc::pending());
    assert_ne!(found, NONE);
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("abba")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("a")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(2)])),
        Some("b")
    );

    // Group numbering also survives `findall` and `sub`.
    let all = call("findall", &[text(r"(a)(b)\2\1"), text("abba")]);
    let items = value::as_list(all).expect("findall list");
    assert_eq!(items.len(), 1);
    let pair = value::as_tuple(items[0]).expect("group tuple");
    assert_eq!(value::as_str(pair[0]), Some("a"));
    assert_eq!(value::as_str(pair[1]), Some("b"));
    let replaced = call("sub", &[text(r"(a)(b)\2\1"), text(r"\2\1"), text("abba")]);
    assert_eq!(value::as_str(replaced), Some("ba"));

    // `.` is enumerated from the subject's alphabet.
    let repeated = call("search", &[text(r"(.)\1"), text("xayy")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(repeated, "group", &[int(1)])),
        Some("y")
    );
    assert_eq!(
        span_numbers(match_method(repeated, "span", &[])),
        vec![2, 4]
    );
    exc::init();
}

#[test]
fn bytes_patterns_expand_simple_backreferences() {
    exc::init();
    let found = call("search", &[bytes_value(br"(.)\1"), bytes_value(b"abb")]);
    assert!(!exc::pending());
    assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"b");

    // Without a scheme group, the quote is group 1 and the realm is
    // group 2, so the backreference is `\1`.
    let quoted = call(
        "search",
        &[
            bytes_value(br#"realm=(["']?)([^"']*)\1"#),
            bytes_value(br#"realm="secret""#),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(as_bytes(match_method(quoted, "group", &[int(1)])), b"\"");
    assert_eq!(
        as_bytes(match_method(quoted, "group", &[int(2)])),
        b"secret"
    );
    exc::init();
}

#[test]
fn verbose_mode_strips_comments_before_bracket_normalization() {
    exc::init();
    // A `[` inside a `#` comment used to be mistaken for a character class,
    // corrupting the rest of the pattern. This is configparser's SECTCRE.
    let section = compile_source(
        r"
        \[                                 # [
        (?P<header>.+)                     # very permissive!
        \]                                 # ]
        ",
        VERBOSE,
    )
    .expect("verbose pattern compiles");
    assert!(section.is_match("[one]"));

    // CPython allows a comment to end at end-of-pattern, without a newline.
    let trailing = compile_source("a  # trailing comment", VERBOSE).expect("compiles");
    assert!(trailing.is_match("a"));

    // `match`/`fullmatch` wrap the source; the wrapper must not be swallowed
    // by a trailing comment.
    let anchored =
        compile_source(&anchored_pattern("a  # trailing comment", true, VERBOSE), VERBOSE)
            .expect("compiles");
    assert!(anchored.is_match("a"));

    // `#` inside a character class stays literal in verbose mode.
    let class_hash = compile_source("[#]", VERBOSE).expect("compiles");
    assert!(class_hash.is_match("#"));
    exc::init();
}

#[test]
fn match_group_accepts_multiple_indices() {
    exc::init();
    let compiled = call("compile", &[text(r"(?P<key>\w+)=(\w+)")]);
    let found = call("match", &[compiled, text("key=value")]);
    let groups = match_method(found, "group", &[text("key"), int(2)]);
    let items = value::as_tuple(groups).expect("group() returns a tuple");
    assert_eq!(value::as_str(items[0]), Some("key"));
    assert_eq!(value::as_str(items[1]), Some("value"));

    // An unknown name among several still reports IndexError.
    let missing = match_method(found, "group", &[text("key"), text("nope")]);
    assert!(value::as_tuple(missing).is_none());
    assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
    exc::init();
}

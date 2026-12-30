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

// ---------------------------------------------------------------------------
// Backreference compatibility tests
// ---------------------------------------------------------------------------

extern "C" fn uppercase_match(argv: *const i64) -> i64 {
    // SAFETY: `re.sub`/`re.subn` invoke a callable replacement with one Match.
    let matched = unsafe { *argv };
    let whole = match_method(matched, "group", &[]);
    let replacement = value::as_str(whole).unwrap_or("").to_uppercase();
    value::str_alloc(replacement)
}

#[test]
fn required_code_and_wikilink_pattern_supports_matches_and_callable_sub() {
    exc::init();
    let pattern = r"(`+)(?:(?!\1).)*\1|\[\[([^\[\]]+)\]\]";
    let subject = "``code ` here`` and [[Page]]";

    let found = call("search", &[text(pattern), text(subject)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("``code ` here``")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("``")
    );
    assert_eq!(match_method(found, "group", &[int(2)]), NONE);
    assert_eq!(span_numbers(match_method(found, "span", &[])), vec![0, 15]);

    let all = call("findall", &[text(pattern), text(subject)]);
    let items = value::as_list(all).expect("findall list");
    assert_eq!(items.len(), 2);
    let first = value::as_tuple(items[0]).expect("group tuple");
    assert_eq!(value::as_str(first[0]), Some("``"));
    assert_eq!(value::as_str(first[1]), Some(""));
    let second = value::as_tuple(items[1]).expect("group tuple");
    assert_eq!(value::as_str(second[0]), Some(""));
    assert_eq!(value::as_str(second[1]), Some("Page"));

    let matches = collect_iter(call("finditer", &[text(pattern), text(subject)]));
    assert_eq!(matches.len(), 2);
    assert_eq!(
        value::as_str(match_method(matches[1], "group", &[int(2)])),
        Some("Page")
    );
    assert_eq!(
        span_numbers(match_method(matches[1], "span", &[])),
        vec![20, 28]
    );

    // An unclosed backtick run must not match; a single tick can close a
    // later one inside a longer run.
    let missing = call("search", &[text(pattern), text("`a}")]);
    assert_eq!(missing, NONE);
    assert!(!exc::pending());
    let shorter = call("search", &[text(pattern), text("``a`")]);
    assert_ne!(shorter, NONE);
    assert_eq!(
        value::as_str(match_method(shorter, "group", &[])),
        Some("``")
    );

    // Callable substitution over both alternatives, and compiled finditer.
    let upper = value::function_new(
        uppercase_match as *const () as usize,
        1,
        "upper".to_string(),
    );
    let replaced = call(
        "sub",
        &[text(pattern), upper, text("``x`` [[y]]")],
    );
    assert_eq!(value::as_str(replaced), Some("``X`` [[Y]]"));

    let compiled = call("compile", &[text(pattern)]);
    let compiled_matches = collect_iter(pattern_method(compiled, "finditer", &[text(subject)]));
    assert_eq!(compiled_matches.len(), 2);
    assert_eq!(
        value::as_str(match_method(compiled_matches[0], "group", &[])),
        Some("``code ` here``")
    );
    exc::init();
}

#[test]
fn required_fenced_code_pattern_uses_multiline_and_dotall() {
    exc::init();
    let pattern = r"^(`{3,})[^\n]*\n(.*?)^\1`*$";
    let subject = "```\nline1\nline2\n```\ntail";

    let found = call(
        "search",
        &[text(pattern), text(subject), int(MULTILINE | DOTALL)],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("```")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(2)])),
        Some("line1\nline2\n")
    );
    assert_eq!(span_numbers(match_method(found, "span", &[])), vec![0, 19]);

    // Without DOTALL the shortest block cannot cross the inner newlines.
    let without_dotall = call("search", &[text(pattern), text(subject), int(MULTILINE)]);
    assert_eq!(without_dotall, NONE);
    assert!(!exc::pending());

    // The closing fence may be longer than the opening one.
    let longer = call(
        "search",
        &[
            text(pattern),
            text("```\ncode\n````\ntail"),
            int(MULTILINE | DOTALL),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(longer, "group", &[int(2)])),
        Some("code\n")
    );
    assert_eq!(span_numbers(match_method(longer, "span", &[])), vec![0, 13]);

    // Compiled patterns keep their flags across methods.
    let compiled = call("compile", &[text(pattern), int(MULTILINE | DOTALL)]);
    let compiled_found = pattern_method(compiled, "search", &[text(subject)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(compiled_found, "group", &[int(2)])),
        Some("line1\nline2\n")
    );
    exc::init();
}

#[test]
fn required_quote_backreference_pattern_covers_operations_and_offsets() {
    exc::init();
    let pattern = r#"(['\"])(.*?)\1"#;
    let subject = "He said \"hi\" and 'bye'";

    let found = call("search", &[text(pattern), text(subject)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("\"hi\"")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("\"")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(2)])),
        Some("hi")
    );
    assert_eq!(span_numbers(match_method(found, "span", &[])), vec![8, 12]);

    let all = call("findall", &[text(pattern), text(subject)]);
    let items = value::as_list(all).expect("findall list");
    assert_eq!(items.len(), 2);
    let first = value::as_tuple(items[0]).expect("quote tuple");
    assert_eq!(value::as_str(first[0]), Some("\""));
    assert_eq!(value::as_str(first[1]), Some("hi"));
    let second = value::as_tuple(items[1]).expect("quote tuple");
    assert_eq!(value::as_str(second[0]), Some("'"));
    assert_eq!(value::as_str(second[1]), Some("bye"));

    let matched = call("match", &[text(pattern), text("\"a\"b")]);
    assert!(!exc::pending());
    assert_eq!(value::as_str(match_method(matched, "group", &[])), Some("\"a\""));
    assert_eq!(span_numbers(match_method(matched, "span", &[])), vec![0, 3]);
    let full = call("fullmatch", &[text(pattern), text("\"a\"")]);
    assert_ne!(full, NONE);
    let not_full = call("fullmatch", &[text(pattern), text("\"a\"b")]);
    assert_eq!(not_full, NONE);
    assert!(!exc::pending());

    let upper = value::function_new(
        uppercase_match as *const () as usize,
        1,
        "upper".to_string(),
    );
    let replaced = call("sub", &[text(pattern), upper, text(subject)]);
    assert_eq!(
        value::as_str(replaced),
        Some("He said \"HI\" and 'BYE'")
    );

    let counted = call("subn", &[text(pattern), text(r"<\2>"), text(subject)]);
    let counted = value::as_tuple(counted).expect("subn tuple");
    assert_eq!(
        value::as_str(counted[0]),
        Some("He said <hi> and <bye>")
    );
    assert_eq!(value::as_integer(counted[1]), Some(2));

    let pieces = call("split", &[text(pattern), text("a\"x\"b'y'c")]);
    let pieces: Vec<String> = value::as_list(pieces)
        .expect("split list")
        .iter()
        .map(|&part| value::as_str(part).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        pieces,
        vec![
            "a".to_string(),
            "\"".to_string(),
            "x".to_string(),
            "b".to_string(),
            "'".to_string(),
            "y".to_string(),
            "c".to_string(),
        ]
    );

    // Non-ASCII subjects report character offsets, not UTF-8 byte offsets.
    let wide = call("search", &[text(pattern), text("é\"héllo\"")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(wide, "group", &[int(2)])),
        Some("héllo")
    );
    assert_eq!(span_numbers(match_method(wide, "span", &[])), vec![1, 8]);
    assert_eq!(
        value::as_integer(match_method(wide, "start", &[])),
        Some(1)
    );
    assert_eq!(value::as_integer(match_method(wide, "end", &[])), Some(8));
    assert_eq!(
        span_numbers(match_method(wide, "span", &[int(2)])),
        vec![2, 7]
    );

    // Compiled patterns exercise findall and split with the same captures.
    let compiled = call("compile", &[text(pattern)]);
    let compiled_all = call("findall", &[compiled, text(subject)]);
    assert_eq!(value::as_list(compiled_all).expect("findall list").len(), 2);
    let compiled_split = pattern_method(compiled, "split", &[text("a\"x\"b'y'c")]);
    assert_eq!(
        value::as_list(compiled_split).expect("split list").len(),
        7
    );
    exc::init();
}

#[test]
fn required_named_backreference_pattern_covers_operations_and_bounds() {
    exc::init();
    let pattern = r"(?P<q>a+)-(?P=q)";

    let found = call("search", &[text(pattern), text("xxaaa-aaayy")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("aaa-aaa")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("aaa")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[text("q")])),
        Some("aaa")
    );
    assert_eq!(
        dict_entries(match_method(found, "groupdict", &[])),
        vec![("q".to_string(), "aaa".to_string())]
    );
    assert_eq!(span_numbers(match_method(found, "span", &[])), vec![2, 9]);
    assert_eq!(
        value::as_integer(match_method(found, "start", &[])),
        Some(2)
    );
    assert_eq!(value::as_integer(match_method(found, "end", &[])), Some(9));
    assert_eq!(
        span_numbers(match_method(found, "span", &[text("q")])),
        vec![2, 5]
    );
    let groups = value::as_tuple(match_method(found, "groups", &[])).expect("groups tuple");
    assert_eq!(groups.len(), 1);
    assert_eq!(value::as_str(groups[0]), Some("aaa"));

    assert_eq!(
        call("match", &[text(pattern), text("xaaa-aaa")]),
        NONE
    );
    assert!(!exc::pending());
    let matched = call("match", &[text(pattern), text("aaa-aaa")]);
    assert_ne!(matched, NONE);
    let full = call("fullmatch", &[text(pattern), text("aaa-aaa")]);
    assert_ne!(full, NONE);
    assert_eq!(call("fullmatch", &[text(pattern), text("aaa-aa")]), NONE);
    assert!(!exc::pending());

    let all = call("findall", &[text(pattern), text("aaa-aaa aaaa-aaaa")]);
    let all: Vec<String> = value::as_list(all)
        .expect("findall list")
        .iter()
        .map(|&item| value::as_str(item).unwrap_or("").to_string())
        .collect();
    assert_eq!(all, vec!["aaa".to_string(), "aaaa".to_string()]);

    let matches = collect_iter(call(
        "finditer",
        &[text(pattern), text("aaa-aaa aaaa-aaaa")],
    ));
    assert_eq!(matches.len(), 2);
    assert_eq!(
        span_numbers(match_method(matches[0], "span", &[])),
        vec![0, 7]
    );
    assert_eq!(
        span_numbers(match_method(matches[1], "span", &[])),
        vec![8, 17]
    );

    let replaced = call("sub", &[text(pattern), text(r"\1!"), text("xaaa-aaay")]);
    assert_eq!(value::as_str(replaced), Some("xaaa!y"));
    let counted = call(
        "subn",
        &[text(pattern), text(r"\g<q>"), text("xaaa-aaay")],
    );
    let counted = value::as_tuple(counted).expect("subn tuple");
    assert_eq!(value::as_str(counted[0]), Some("xaaay"));
    assert_eq!(value::as_integer(counted[1]), Some(1));

    let upper = value::function_new(
        uppercase_match as *const () as usize,
        1,
        "upper".to_string(),
    );
    let callable_counted = call(
        "subn",
        &[text(pattern), upper, text("aaa-aaa aaaa-aaaa")],
    );
    let callable_counted = value::as_tuple(callable_counted).expect("subn tuple");
    assert_eq!(
        value::as_str(callable_counted[0]),
        Some("AAA-AAA AAAA-AAAA")
    );
    assert_eq!(value::as_integer(callable_counted[1]), Some(2));

    let pieces = call("split", &[text(pattern), text("xaaa-aaay")]);
    let pieces: Vec<String> = value::as_list(pieces)
        .expect("split list")
        .iter()
        .map(|&part| value::as_str(part).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        pieces,
        vec!["x".to_string(), "aaa".to_string(), "y".to_string()]
    );

    // Compiled Pattern methods and pos/endpos bounds.
    let compiled = call("compile", &[text(pattern)]);
    let bounded = pattern_method(
        compiled,
        "search",
        &[text("xxaaa-aaayy"), int(2), int(9)],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(bounded, "group", &[])),
        Some("aaa-aaa")
    );
    assert_eq!(
        span_numbers(match_method(bounded, "span", &[])),
        vec![2, 9]
    );
    let too_early = pattern_method(
        compiled,
        "search",
        &[text("xxaaa-aaayy"), int(5), int(9)],
    );
    assert_eq!(too_early, NONE);
    assert!(!exc::pending());

    let anchored = pattern_method(
        compiled,
        "match",
        &[text("xaaa-aaa"), int(1), int(8)],
    );
    assert!(!exc::pending());
    assert_eq!(
        span_numbers(match_method(anchored, "span", &[])),
        vec![1, 8]
    );
    let full_bounded = pattern_method(
        compiled,
        "fullmatch",
        &[text("aaa-aaa"), int(0), int(7)],
    );
    assert_ne!(full_bounded, NONE);
    let short_full = pattern_method(
        compiled,
        "fullmatch",
        &[text("aaa-aaa"), int(0), int(6)],
    );
    assert_eq!(short_full, NONE);
    assert!(!exc::pending());

    let compiled_all = pattern_method(compiled, "findall", &[text("aaa-aaa aaaa-aaaa")]);
    assert_eq!(
        value::as_list(compiled_all).expect("findall list").len(),
        2
    );
    let compiled_matches =
        collect_iter(pattern_method(compiled, "finditer", &[text("aaa-aaa aaaa-aaaa")]));
    assert_eq!(compiled_matches.len(), 2);
    let compiled_sub = pattern_method(compiled, "sub", &[text(r"\1!"), text("xaaa-aaay")]);
    assert_eq!(value::as_str(compiled_sub), Some("xaaa!y"));
    let compiled_counted = pattern_method(
        compiled,
        "subn",
        &[upper, text("aaa-aaa aaaa-aaaa")],
    );
    let compiled_counted = value::as_tuple(compiled_counted).expect("subn tuple");
    assert_eq!(
        value::as_str(compiled_counted[0]),
        Some("AAA-AAA AAAA-AAAA")
    );
    assert_eq!(value::as_integer(compiled_counted[1]), Some(2));
    let compiled_split = pattern_method(compiled, "split", &[text("xaaa-aaay")]);
    assert_eq!(
        value::as_list(compiled_split).expect("split list").len(),
        3
    );
    exc::init();
}

#[test]
fn required_tag_backreference_pattern_covers_operations() {
    exc::init();
    let pattern = r"<(\w+)>.*?</\1>";
    let subject = "<b>bold</b> and <i>it</i>";

    let all = call("findall", &[text(pattern), text(subject)]);
    let all: Vec<String> = value::as_list(all)
        .expect("findall list")
        .iter()
        .map(|&item| value::as_str(item).unwrap_or("").to_string())
        .collect();
    assert_eq!(all, vec!["b".to_string(), "i".to_string()]);

    let matches = collect_iter(call("finditer", &[text(pattern), text(subject)]));
    assert_eq!(matches.len(), 2);
    assert_eq!(
        value::as_str(match_method(matches[0], "group", &[])),
        Some("<b>bold</b>")
    );
    assert_eq!(
        value::as_str(match_method(matches[0], "group", &[int(1)])),
        Some("b")
    );
    assert_eq!(
        span_numbers(match_method(matches[0], "span", &[])),
        vec![0, 11]
    );

    let matched = call("match", &[text(pattern), text("<b>bold</b>")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(matched, "group", &[])),
        Some("<b>bold</b>")
    );
    let full = call("fullmatch", &[text(pattern), text("<b>bold</b>")]);
    assert_ne!(full, NONE);
    let not_full = call("fullmatch", &[text(pattern), text("<b>x</b>x")]);
    assert_eq!(not_full, NONE);
    assert!(!exc::pending());

    let replaced = call("sub", &[text(pattern), text(r"<\1/>"), text(subject)]);
    assert_eq!(value::as_str(replaced), Some("<b/> and <i/>"));

    let upper = value::function_new(
        uppercase_match as *const () as usize,
        1,
        "upper".to_string(),
    );
    let counted = call("subn", &[text(pattern), upper, text(subject)]);
    let counted = value::as_tuple(counted).expect("subn tuple");
    assert_eq!(
        value::as_str(counted[0]),
        Some("<B>BOLD</B> and <I>IT</I>")
    );
    assert_eq!(value::as_integer(counted[1]), Some(2));

    let pieces = call("split", &[text(pattern), text("a<b>x</b>c")]);
    let pieces: Vec<String> = value::as_list(pieces)
        .expect("split list")
        .iter()
        .map(|&part| value::as_str(part).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        pieces,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );

    // Closing tag must match the opening one, unless IGNORECASE folds it.
    let mismatched = call("search", &[text(pattern), text("<b>x</i>")]);
    assert_eq!(mismatched, NONE);
    assert!(!exc::pending());
    let folded = call(
        "search",
        &[text(pattern), text("<B>x</b>"), int(IGNORECASE)],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(folded, "group", &[])),
        Some("<B>x</b>")
    );

    let compiled = call("compile", &[text(pattern)]);
    let compiled_full = pattern_method(compiled, "fullmatch", &[text("<b>bold</b>")]);
    assert!(!exc::pending());
    assert_eq!(
        span_numbers(match_method(compiled_full, "span", &[])),
        vec![0, 11]
    );
    exc::init();
}

#[test]
fn non_participating_group_backreference_fails() {
    exc::init();
    assert_eq!(call("search", &[text(r"(a+)?\1"), text("b")]), NONE);
    assert!(!exc::pending());
    assert_eq!(call("match", &[text(r"(a+)?\1"), text("")]), NONE);
    assert!(!exc::pending());

    let found = call("fullmatch", &[text(r"(a+)?\1"), text("aa")]);
    assert!(!exc::pending());
    assert_ne!(found, NONE);
    assert_eq!(
        value::as_str(match_method(found, "group", &[])),
        Some("aa")
    );
    assert_eq!(
        value::as_str(match_method(found, "group", &[int(1)])),
        Some("a")
    );
    exc::init();
}

#[test]
fn compiled_pattern_pos_endpos_use_character_offsets() {
    exc::init();
    let compiled = call("compile", &[text(r"(?P<w>\w+)=(?P=w)")]);

    let whole = pattern_method(compiled, "search", &[text("éé=éé")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(whole, "group", &[])),
        Some("éé=éé")
    );
    assert_eq!(
        value::as_str(match_method(whole, "group", &[text("w")])),
        Some("éé")
    );
    assert_eq!(span_numbers(match_method(whole, "span", &[])), vec![0, 5]);
    assert_eq!(
        span_numbers(match_method(whole, "span", &[text("w")])),
        vec![0, 2]
    );

    // `pos` and `endpos` count characters, not UTF-8 bytes.
    let shifted = pattern_method(compiled, "search", &[text("éé=éé"), int(1)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(shifted, "group", &[])),
        Some("é=é")
    );
    assert_eq!(
        span_numbers(match_method(shifted, "span", &[])),
        vec![1, 4]
    );
    assert_eq!(
        span_numbers(match_method(shifted, "span", &[text("w")])),
        vec![1, 2]
    );

    let cut = pattern_method(
        compiled,
        "search",
        &[text("éé=éé"), int(1), int(3)],
    );
    assert_eq!(cut, NONE);
    assert!(!exc::pending());
    let capped = pattern_method(
        compiled,
        "search",
        &[text("éé=éé"), int(1), int(4)],
    );
    assert!(!exc::pending());
    assert_eq!(span_numbers(match_method(capped, "span", &[])), vec![1, 4]);
    exc::init();
}

#[test]
fn empty_matches_cover_finditer_findall_split_and_sub() {
    exc::init();
    let matches = collect_iter(call("finditer", &[text(""), text("ab")]));
    let spans: Vec<Vec<i64>> = matches
        .iter()
        .map(|&found| span_numbers(match_method(found, "span", &[])))
        .collect();
    assert_eq!(spans, vec![vec![0, 0], vec![1, 1], vec![2, 2]]);

    let all = call("findall", &[text(""), text("ab")]);
    let all: Vec<String> = value::as_list(all)
        .expect("findall list")
        .iter()
        .map(|&item| value::as_str(item).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        all,
        vec![String::new(), String::new(), String::new()]
    );

    let pieces = call("split", &[text(""), text("ab")]);
    let pieces: Vec<String> = value::as_list(pieces)
        .expect("split list")
        .iter()
        .map(|&part| value::as_str(part).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        pieces,
        vec![
            String::new(),
            "a".to_string(),
            "b".to_string(),
            String::new(),
        ]
    );

    let replaced = call("sub", &[text(""), text("-"), text("ab")]);
    assert_eq!(value::as_str(replaced), Some("-a-b-"));

    let counted = call("subn", &[text(""), text("-"), text("ab")]);
    let counted = value::as_tuple(counted).expect("subn tuple");
    assert_eq!(value::as_str(counted[0]), Some("-a-b-"));
    assert_eq!(value::as_integer(counted[1]), Some(3));

    // The compiled Pattern path advances on empty matches the same way.
    let compiled = call("compile", &[text("")]);
    let compiled_matches =
        collect_iter(pattern_method(compiled, "finditer", &[text("ab")]));
    assert_eq!(compiled_matches.len(), 3);
    exc::init();
}

#[test]
fn regex_flags_cover_case_multiline_dotall_verbose_and_ascii() {
    exc::init();
    // IGNORECASE applies to backreferences, finite and unbounded.
    let folded = call("search", &[text(r"(a)\1"), text("aA"), int(IGNORECASE)]);
    assert_eq!(value::as_str(match_method(folded, "group", &[])), Some("aA"));
    assert_eq!(call("search", &[text(r"(a)\1"), text("aA")]), NONE);
    assert!(!exc::pending());

    let named_folded = call(
        "search",
        &[
            text(r"(?P<q>a+)-(?P=q)"),
            text("AAA-aaa"),
            int(IGNORECASE),
        ],
    );
    assert_eq!(
        value::as_str(match_method(named_folded, "group", &[text("q")])),
        Some("AAA")
    );

    let tag_folded = call(
        "search",
        &[
            text(r"<(\w+)>.*?</\1>"),
            text("<B>x</b>"),
            int(IGNORECASE),
        ],
    );
    assert_eq!(
        value::as_str(match_method(tag_folded, "group", &[])),
        Some("<B>x</b>")
    );

    // Non-ASCII IGNORECASE folds Unicode, while ASCII | IGNORECASE does not.
    let unicode_folded = call(
        "search",
        &[text(r"(.)\1"), text("Éé"), int(IGNORECASE)],
    );
    assert_eq!(
        value::as_str(match_method(unicode_folded, "group", &[])),
        Some("Éé")
    );
    let ascii_rejected = call(
        "search",
        &[text(r"(.)\1"), text("Éé"), int(ASCII | IGNORECASE)],
    );
    assert_eq!(ascii_rejected, NONE);
    assert!(!exc::pending());
    let ascii_folded = call(
        "search",
        &[text(r"(.)\1"), text("Xx"), int(ASCII | IGNORECASE)],
    );
    assert_eq!(
        value::as_str(match_method(ascii_folded, "group", &[])),
        Some("Xx")
    );

    let unicode_words = call("findall", &[text(r"\w+"), text("aé_1")]);
    let unicode_words: Vec<String> = value::as_list(unicode_words)
        .expect("findall list")
        .iter()
        .map(|&item| value::as_str(item).unwrap_or("").to_string())
        .collect();
    assert_eq!(unicode_words, vec!["aé_1".to_string()]);
    let ascii_words = call("findall", &[text(r"\w+"), text("aé_1"), int(ASCII)]);
    let ascii_words: Vec<String> = value::as_list(ascii_words)
        .expect("findall list")
        .iter()
        .map(|&item| value::as_str(item).unwrap_or("").to_string())
        .collect();
    assert_eq!(
        ascii_words,
        vec!["a".to_string(), "_1".to_string()]
    );

    let ascii_case = call(
        "search",
        &[
            text(r"(?P<q>a+)-(?P=q)"),
            text("AAA-aaa"),
            int(ASCII | IGNORECASE),
        ],
    );
    assert!(!exc::pending());
    assert_ne!(ascii_case, NONE);
    let unicode_named = call(
        "search",
        &[text(r"(?P<q>\w+)-(?P=q)"), text("é-é")],
    );
    assert!(!exc::pending());
    assert_ne!(unicode_named, NONE);
    let ascii_named = call(
        "search",
        &[text(r"(?P<q>\w+)-(?P=q)"), text("é-é"), int(ASCII)],
    );
    assert_eq!(ascii_named, NONE);
    assert!(!exc::pending());

    // MULTILINE makes anchors match line boundaries.
    let multiline = call(
        "search",
        &[
            text(r"^(?P<q>\w+)-(?P=q)$"),
            text("one\nabc-abc\nx"),
            int(MULTILINE),
        ],
    );
    assert_eq!(
        value::as_str(match_method(multiline, "group", &[])),
        Some("abc-abc")
    );
    assert_eq!(
        span_numbers(match_method(multiline, "span", &[])),
        vec![4, 11]
    );
    assert_eq!(
        call(
            "search",
            &[
                text(r"^(?P<q>\w+)-(?P=q)$"),
                text("one\nabc-abc\nx"),
            ],
        ),
        NONE
    );
    assert!(!exc::pending());

    // DOTALL lets `.` cross newlines.
    let dotall = call(
        "search",
        &[text("a.b"), text("a\nb"), int(DOTALL)],
    );
    assert!(!exc::pending());
    assert_ne!(dotall, NONE);
    assert_eq!(call("search", &[text("a.b"), text("a\nb")]), NONE);
    assert!(!exc::pending());

    // VERBOSE ignores whitespace and `#` comments.
    let verbose = call(
        "search",
        &[
            text(r" (?P<q>a+) - (?P=q) # backref"),
            text("xxaaa-aaayy"),
            int(VERBOSE),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(verbose, "group", &[])),
        Some("aaa-aaa")
    );
    assert_eq!(
        span_numbers(match_method(verbose, "span", &[])),
        vec![2, 9]
    );
    assert_eq!(
        call(
            "search",
            &[
                text(r" (?P<q>a+) - (?P=q) # backref"),
                text("xxaaa-aaayy"),
            ],
        ),
        NONE
    );
    assert!(!exc::pending());

    let compiled = call("compile", &[text(r"(?P<q>a+)-(?P=q)"), int(IGNORECASE)]);
    let compiled_found = pattern_method(compiled, "search", &[text("AAA-aaa")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(match_method(compiled_found, "group", &[int(1)])),
        Some("AAA")
    );
    exc::init();
}

#[test]
fn invalid_backreferences_report_unsupported_pattern_error() {
    exc::init();
    for pattern in [r"(a)\2", r"(?P=x)a"] {
        exc::clear();
        call("compile", &[text(pattern)]);
        assert!(exc::pending(), "{pattern}");
        let instance = exc::pending_value();
        assert_eq!(value::type_class(instance), pattern_error_class());
        assert_eq!(
            value::instance_attr(instance, "msg").and_then(value::as_str),
            Some("backreferences are not supported")
        );
        assert_eq!(message(), "backreferences are not supported");
    }

    call("search", &[text(r"(a)\2"), text("aa")]);
    assert!(exc::pending());
    let instance = exc::pending_value();
    assert_eq!(value::type_class(instance), pattern_error_class());
    assert_eq!(
        value::instance_attr(instance, "msg").and_then(value::as_str),
        Some("backreferences are not supported")
    );
    assert_eq!(message(), "backreferences are not supported");
    exc::init();
}

#[test]
fn bytes_nonfinite_backreference_is_still_unsupported() {
    exc::init();
    call("search", &[bytes_value(br"(a+)\1"), bytes_value(b"aa")]);
    assert!(exc::pending());
    let instance = exc::pending_value();
    assert_eq!(value::type_class(instance), pattern_error_class());
    assert_eq!(
        value::instance_attr(instance, "msg").and_then(value::as_str),
        Some("backreferences are not supported")
    );
    assert_eq!(message(), "backreferences are not supported");
    exc::init();
}

#[test]
fn catastrophic_backreference_backtracking_reports_runtime_error() {
    exc::init();
    let subject = format!("{}c", "a".repeat(30));
    let _ = call("search", &[text(r"^(a+)+b\1$"), text(&subject)]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), i64::from(exc::RUNTIME_ERROR));
    exc::init();
}

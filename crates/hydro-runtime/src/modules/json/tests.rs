#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

fn dumps(v: i64) -> String {
    let out = call("json", "dumps", &[v]);
    assert!(!exc::pending(), "dumps raised: {}", message());
    value::as_str(out).expect("str result").to_string()
}

fn loads(source: &str) -> i64 {
    let out = call("json", "loads", &[string(source)]);
    assert!(!exc::pending(), "loads raised: {}", message());
    out
}

/// Bare `msg` attribute of the pending `JSONDecodeError`. Its rendered `str()`
/// adds CPython's `: line L column C (char P)` suffix.
fn decode_msg() -> String {
    let instance = exc::pending_value();
    let msg = value::instance_attr(instance, "msg").expect("JSONDecodeError.msg");
    value::to_string(msg)
}

/// Arbitrary-precision literal through the normalizing constructor.
fn big(text: &str) -> i64 {
    value::bigint_new(text.parse::<num_bigint::BigInt>().expect("big literal"))
}

/// Extracts a `str` result, naming the surface that produced it when the
/// call returned something else (or failed with a pending exception).
fn text_at(surface: &str, v: i64) -> String {
    match value::as_str(v) {
        Some(text) => text.to_string(),
        None => {
            let detail = if exc::pending() {
                value::to_string(exc::pending_value())
            } else {
                "no pending exception".to_string()
            };
            panic!(
                "{surface} returned {} ({detail}), not str",
                value::type_name(v)
            )
        }
    }
}

#[test]
fn json_dumps_scalars() {
    exc::init();
    assert_eq!(dumps(NONE), "null");
    assert_eq!(dumps(TRUE), "true");
    assert_eq!(dumps(FALSE), "false");
    assert_eq!(dumps(int(-7)), "-7");
    assert_eq!(dumps(int(0)), "0");
    assert_eq!(dumps(value::float_new(2.5)), "2.5");
    assert_eq!(dumps(value::float_new(2.0)), "2.0");
    assert_eq!(dumps(value::float_new(1e20)), "1e+20");
    assert_eq!(dumps(value::float_new(1e-5)), "1e-05");
    assert_eq!(dumps(value::float_new(1e16)), "1e+16");
    assert_eq!(dumps(value::float_new(0.0)), "0.0");
    assert_eq!(dumps(value::float_new(-0.0)), "-0.0");
    assert_eq!(dumps(value::float_new(f64::INFINITY)), "Infinity");
    assert_eq!(dumps(value::float_new(f64::NEG_INFINITY)), "-Infinity");
    assert_eq!(dumps(value::float_new(f64::NAN)), "NaN");
    assert_eq!(dumps(string("")), "\"\"");
    assert_eq!(dumps(string("plain")), "\"plain\"");
}

#[test]
fn json_bigint_round_trip() {
    exc::init();
    let two_100 = big("1267650600228229401496703205376");
    assert!(value::is_bigint(two_100));
    assert_eq!(dumps(two_100), "1267650600228229401496703205376");

    let negative = big("-123456789012345678901234567890");
    assert_eq!(dumps(negative), "-123456789012345678901234567890");

    // `loads` restores the exact arbitrary-precision value.
    let parsed = loads("1267650600228229401496703205376");
    assert!(value::is_bigint(parsed));
    assert_eq!(value::to_string(parsed), "1267650600228229401496703205376");
    assert_eq!(
        value::to_string(loads("-123456789012345678901234567890")),
        "-123456789012345678901234567890"
    );
    // Small integers keep the tagged representation.
    let small = loads("42");
    assert!(value::is_int(small));
    assert_eq!(value::as_integer(small), Some(42));

    // Lists keep every element exact through the round trip.
    let list = value::list_new(vec![two_100, negative, int(1)]);
    let encoded = dumps(list);
    assert_eq!(
        encoded,
        "[1267650600228229401496703205376, -123456789012345678901234567890, 1]"
    );
    let items = value::as_list(loads(&encoded)).expect("list");
    assert_eq!(items.len(), 3);
    assert_eq!(
        value::to_string(items[0]),
        "1267650600228229401496703205376"
    );
    assert_eq!(
        value::to_string(items[1]),
        "-123456789012345678901234567890"
    );
    assert_eq!(value::as_integer(items[2]), Some(1));

    // Integer dict keys become quoted decimals, like CPython.
    let dict = value::dict_new(vec![(two_100, string("v"))]);
    let encoded = dumps(dict);
    assert_eq!(encoded, "{\"1267650600228229401496703205376\": \"v\"}");
    // `loads` restores the key as the equivalent decimal string.
    let reloaded = value::as_dict(loads(&encoded)).expect("dict");
    assert_eq!(reloaded.len(), 1);
    assert_eq!(
        value::as_str(reloaded[0].0),
        Some("1267650600228229401496703205376")
    );
    assert_eq!(value::as_str(reloaded[0].1), Some("v"));
    assert!(!exc::pending());
}

#[test]
fn json_dumps_string_escaping() {
    exc::init();
    assert_eq!(dumps(string("a\"b\nc")), "\"a\\\"b\\nc\"");
    assert_eq!(dumps(string("a\\b")), "\"a\\\\b\"");
    assert_eq!(dumps(string("/")), "\"/\"");
    assert_eq!(dumps(string("\u{08}\u{0c}\r\t")), "\"\\b\\f\\r\\t\"");
    // Printable ASCII stays raw; DEL and controls use \uXXXX.
    assert_eq!(dumps(string("a\u{7f}b\u{01}c")), "\"a\\u007fb\\u0001c\"");
    // Non-ASCII is escaped (ensure_ascii=True).
    assert_eq!(dumps(string("é€")), "\"\\u00e9\\u20ac\"");
    assert_eq!(dumps(string("😀")), "\"\\ud83d\\ude00\"");
}

#[test]
fn json_dumps_containers() {
    exc::init();
    let list = value::list_new(vec![int(1), value::float_new(2.5), NONE, TRUE]);
    assert_eq!(dumps(list), "[1, 2.5, null, true]");
    assert_eq!(
        dumps(value::tuple_new(vec![int(1), string("a")])),
        "[1, \"a\"]"
    );
    assert_eq!(dumps(value::list_new(Vec::new())), "[]");
    assert_eq!(dumps(value::tuple_new(Vec::new())), "[]");
    assert_eq!(dumps(value::dict_new(Vec::new())), "{}");

    // Insertion order is preserved.
    let dict = value::dict_new(vec![(string("b"), int(1)), (string("a"), int(2))]);
    assert_eq!(dumps(dict), "{\"b\": 1, \"a\": 2}");

    let nested = value::dict_new(vec![(
        string("a"),
        value::list_new(vec![
            int(1),
            value::dict_new(vec![(string("b"), string("c"))]),
        ]),
    )]);
    assert_eq!(dumps(nested), "{\"a\": [1, {\"b\": \"c\"}]}");
}

#[test]
fn json_dumps_dict_keys() {
    exc::init();
    let dict = value::dict_new(vec![
        (string("k"), int(0)),
        (int(3), int(1)),
        (value::float_new(1.5), int(2)),
        (TRUE, int(3)),
        (FALSE, int(4)),
        (NONE, int(5)),
        (value::float_new(1e20), int(6)),
        (value::float_new(f64::NAN), int(7)),
    ]);
    assert_eq!(
        dumps(dict),
        "{\"k\": 0, \"3\": 1, \"1.5\": 2, \"true\": 3, \"false\": 4, \"null\": 5, \
         \"1e+20\": 6, \"NaN\": 7}"
    );

    exc::init();
    let bad_key = value::dict_new(vec![(value::tuple_new(vec![int(1)]), int(2))]);
    assert_eq!(call("json", "dumps", &[bad_key]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "keys must be str, int, float, bool or None, not tuple"
    );
}

#[test]
fn json_dumps_errors_and_guards() {
    exc::init();
    assert_eq!(call("json", "dumps", &[get("math", "sqrt")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "Object of type function is not JSON serializable"
    );

    exc::init();
    let set = value::set_new(vec![int(1)]);
    assert_eq!(call("json", "dumps", &[set]), NONE);
    assert_eq!(message(), "Object of type set is not JSON serializable");

    exc::init();
    assert_eq!(call("json", "dumps", &[value::range_new(0, 3, 1)]), NONE);
    assert_eq!(message(), "Object of type range is not JSON serializable");

    exc::init();
    let list = value::list_new(vec![int(1)]);
    let iterator = value::iter_new(list);
    assert_eq!(call("json", "dumps", &[iterator]), NONE);
    assert_eq!(
        message(),
        "Object of type iterator is not JSON serializable"
    );

    // Self reference is reported, never rendered recursively.
    exc::init();
    let cycle = value::list_new(Vec::new());
    if let Some(mut items) = value::list_items_mut(cycle) {
        items.push(cycle);
    }
    assert_eq!(call("json", "dumps", &[cycle]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "Circular reference detected");

    // Depth guard.
    exc::init();
    let mut deep = value::list_new(Vec::new());
    for _ in 0..200_000 {
        deep = value::list_new(vec![deep]);
    }
    assert_eq!(call("json", "dumps", &[deep]), NONE);
    assert_eq!(exc::pending_tag(), exc::RECURSION_ERROR as i64);
    assert_eq!(
        message(),
        "maximum recursion depth exceeded while encoding a JSON object"
    );

    // Ordinary nesting serializes.
    exc::init();
    let mut ok = value::list_new(Vec::new());
    for _ in 0..500 {
        ok = value::list_new(vec![ok]);
    }
    let text = dumps(ok);
    assert_eq!(text.matches('[').count(), text.matches(']').count());
    assert!(text.starts_with("[["));
}

#[test]
fn json_loads_scalars_and_containers() {
    exc::init();
    assert_eq!(loads("null"), NONE);
    assert_eq!(loads("true"), TRUE);
    assert_eq!(loads("false"), FALSE);
    assert_eq!(as_int(loads("42")), 42);
    assert_eq!(as_int(loads("-3")), -3);
    assert_eq!(as_int(loads("0")), 0);
    assert_eq!(as_float(loads("2.5")), 2.5);
    assert_eq!(as_float(loads("1e2")), 100.0);
    assert_eq!(as_float(loads("1E+2")), 100.0);
    assert_eq!(as_float(loads("-0.5")), -0.5);
    assert!(as_float(loads("NaN")).is_nan());
    assert_eq!(as_float(loads("Infinity")), f64::INFINITY);
    assert_eq!(as_float(loads("-Infinity")), f64::NEG_INFINITY);
    assert_eq!(value::as_str(loads("\"hello\"")), Some("hello"));
    assert_eq!(value::as_str(loads("  \"hi\"  ")), Some("hi"));

    assert_eq!(
        value::to_string(loads("[1, \"a\", true, null, 2.5]")),
        "[1, 'a', True, None, 2.5]"
    );
    let array = loads(" [1, 2 , 3 ] ");
    let items = value::as_list(array).expect("list");
    assert_eq!(items.len(), 3);
    assert_eq!(as_int(items[2]), 3);
    assert!(value::as_list(loads("[]")).expect("list").is_empty());
    assert!(value::as_dict(loads("{}")).expect("dict").is_empty());

    // Duplicate keys: last wins, first insertion position.
    assert_eq!(value::to_string(loads("{\"a\": 1, \"a\": 2}")), "{'a': 2}");
    assert_eq!(
        value::to_string(loads("{\"a\": [1, {\"b\": \"c\"}]}")),
        "{'a': [1, {'b': 'c'}]}"
    );
}

#[test]
fn json_loads_applies_decoder_hooks() {
    // `parse_constant` receives the token text, not the parsed float.
    exc::init();
    let parse_constant = value::builtin_function_new(hydro_ir::Builtin::Str);
    let parsed = call(
        "json",
        "loads",
        &[string("NaN"), NONE, NONE, NONE, parse_constant],
    );
    assert!(!exc::pending(), "loads raised: {}", message());
    assert_eq!(value::as_str(parsed), Some("NaN"));

    // `parse_float` receives the source token.
    exc::init();
    let parse_float = value::builtin_function_new(hydro_ir::Builtin::Str);
    let parsed = call("json", "loads", &[string("1e2"), NONE, parse_float]);
    assert!(!exc::pending(), "loads raised: {}", message());
    assert_eq!(value::as_str(parsed), Some("1e2"));

    // `object_hook` receives the built dict.
    exc::init();
    let object_hook = value::builtin_function_new(hydro_ir::Builtin::Str);
    let parsed = call("json", "loads", &[string("{\"a\": 1}"), object_hook]);
    assert!(!exc::pending(), "loads raised: {}", message());
    assert_eq!(value::as_str(parsed), Some("{'a': 1}"));

    // `object_pairs_hook` receives every raw pair (duplicates included),
    // so `len` sees two pairs where the dict deduplicates to one.
    exc::init();
    let object_pairs_hook = value::builtin_function_new(hydro_ir::Builtin::Len);
    let parsed = call(
        "json",
        "loads",
        &[
            string("{\"a\": 1, \"a\": 2}"),
            NONE,
            NONE,
            NONE,
            NONE,
            object_pairs_hook,
        ],
    );
    assert!(!exc::pending(), "loads raised: {}", message());
    assert_eq!(as_int(parsed), 2);
}

#[test]
fn json_loads_string_escapes() {
    exc::init();
    assert_eq!(value::as_str(loads("\"a\\\\b\"")), Some("a\\b"));
    assert_eq!(value::as_str(loads("\"\\/\"")), Some("/"));
    assert_eq!(value::as_str(loads("\"\\\"\"")), Some("\""));
    assert_eq!(
        value::as_str(loads("\"\\b\\f\\n\\r\\t\"")),
        Some("\u{08}\u{0c}\n\r\t")
    );
    assert_eq!(value::as_str(loads("\"\\u00e9\\u20ac\"")), Some("é€"));
    // Raw non-ASCII passes through.
    assert_eq!(value::as_str(loads("\"é€\"")), Some("é€"));
    // Surrogate pairs combine; lone surrogates degrade to U+FFFD.
    assert_eq!(
        value::as_str(loads("\"\\ud83d\\ude00\"")),
        Some("\u{1f600}")
    );
    assert_eq!(value::as_str(loads("\"\\ud83d\"")), Some("\u{fffd}"));
    assert_eq!(
        value::as_str(loads("\"\\ud83d\\u0041\"")),
        Some("\u{fffd}A")
    );
}

#[test]
fn json_loads_errors() {
    let case = |source: &str, expected: &str| {
        exc::init();
        assert_eq!(
            call("json", "loads", &[string(source)]),
            NONE,
            "input {source:?}"
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64, "input {source:?}");
        assert_eq!(decode_msg(), expected, "input {source:?}");
        // CPython defines the class in `json.decoder`, so tracebacks show the
        // module-qualified name.
        assert_eq!(
            value::exception_instance_class_name(exc::pending_value()),
            Some("json.decoder.JSONDecodeError".to_string()),
            "input {source:?}"
        );
        let rendered = message();
        assert_eq!(
            rendered,
            format!(
                "{expected}: line {} column {} (char {})",
                value::as_integer(value::instance_attr(exc::pending_value(), "lineno").unwrap())
                    .unwrap(),
                value::as_integer(value::instance_attr(exc::pending_value(), "colno").unwrap())
                    .unwrap(),
                value::as_integer(value::instance_attr(exc::pending_value(), "pos").unwrap())
                    .unwrap(),
            ),
            "input {source:?}"
        );
    };
    case("", "Expecting value");
    case("   ", "Expecting value");
    case("{", "Expecting property name enclosed in double quotes");
    case("{,}", "Expecting property name enclosed in double quotes");
    case("[1,", "Expecting value");
    case("[1,]", "Illegal trailing comma before end of array");
    case("[1 2]", "Expecting ',' delimiter");
    case("{\"a\" 1}", "Expecting ':' delimiter");
    case("{\"a\": 1", "Expecting ',' delimiter");
    case("1 2", "Extra data");
    case("\"abc", "Unterminated string starting at");
    case("\"a\\q\"", "Invalid \\escape");
    case("\"a\nb\"", "Invalid control character at");
    case("tru", "Expecting value");

    exc::init();
    let deep = "[".repeat(200_000) + &"]".repeat(200_000);
    assert_eq!(call("json", "loads", &[string(&deep)]), NONE);
    assert_eq!(exc::pending_tag(), exc::RECURSION_ERROR as i64);
    assert_eq!(
        message(),
        "maximum recursion depth exceeded while decoding a JSON document"
    );

    exc::init();
    assert_eq!(call("json", "loads", &[int(5)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "the JSON object must be str, bytes or bytearray, not int"
    );

    exc::init();
    assert_eq!(call("json", "loads", &[NONE]), NONE);
    assert_eq!(
        message(),
        "the JSON object must be str, bytes or bytearray, not NoneType"
    );
}

#[test]
fn json_roundtrip() {
    exc::init();
    let source = "{\"name\": \"Hydro\", \"n\": 3, \"ok\": true, \"items\": [1, 2.5, null], \
                  \"nested\": {\"x\": \"y\"}}";
    let parsed = loads(source);
    assert_eq!(dumps(parsed), source);
    let dumped = dumps(parsed);
    assert_eq!(dumps(loads(&dumped)), dumped);
}

#[test]
fn json_nested_survives_collection() {
    exc::init();
    let source = "{\"a\": [1, {\"b\": [\"x\", \"y\", {\"c\": null}]}], \"d\": true}";
    let parsed = call("json", "loads", &[string(source)]);
    assert!(!exc::pending(), "loads raised: {}", message());
    // Force a collection while the parsed value is only rooted on the
    // native stack, then serialize the surviving graph.
    crate::abi::hydro_gc_collect();
    let dumped = call("json", "dumps", &[parsed]);
    assert!(!exc::pending(), "dumps raised: {}", message());
    assert_eq!(value::to_string(dumped), source);

    // Dumping after the collector ran again is still stable.
    crate::abi::hydro_gc_collect();
    assert_eq!(value::to_string(dumped), source);
}

#[test]
fn json_keyword_options_shape_output() {
    exc::init();
    let object = value::dict_new(vec![(string("b"), int(1)), (string("a"), int(2))]);
    assert_eq!(
        text_at("json.dumps", call("json", "dumps", &[object, int(2)])),
        "{\n  \"b\": 1,\n  \"a\": 2\n}"
    );
    // Trailing `None` keyword slots keep the defaults.
    assert_eq!(
        text_at(
            "json.dumps",
            call("json", "dumps", &[object, NONE, NONE, NONE, TRUE]),
        ),
        "{\"a\": 2, \"b\": 1}"
    );
    assert_eq!(
        text_at(
            "json.dumps",
            call("json", "dumps", &[string("ä"), NONE, FALSE]),
        ),
        "\"ä\""
    );
    assert_eq!(
        text_at("json.dumps", call("json", "dumps", &[string("ä")])),
        "\"\\u00e4\""
    );
    let separators = value::tuple_new(vec![string(","), string(":")]);
    let list = value::list_new(vec![int(1), int(2)]);
    assert_eq!(
        text_at(
            "json.dumps",
            call("json", "dumps", &[list, NONE, NONE, separators, NONE]),
        ),
        "[1,2]"
    );

    exc::init();
    assert_eq!(call("json", "dumps", &[object, string("two")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
}

#[test]
fn json_dump_accepts_keyword_defaults() {
    exc::init();
    let path =
        std::env::temp_dir().join(format!("hydro-json-dump-{}.json", std::process::id()));
    let file = std::fs::File::create(&path).expect("create temp file");
    let writer = value::file_new_write(path.to_string_lossy().into_owned(), 'w', file, false);
    let object = value::dict_new(vec![(string("a"), int(1))]);
    let result = call("json", "dump", &[object, writer, int(2), NONE, NONE, TRUE]);
    assert_eq!(result, NONE);
    assert!(!exc::pending());
    let written = std::fs::read_to_string(&path).expect("read temp file");
    std::fs::remove_file(&path).ok();
    assert_eq!(written, "{\n  \"a\": 1\n}");
}


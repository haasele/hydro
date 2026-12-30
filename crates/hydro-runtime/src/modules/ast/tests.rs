#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{as_dict, as_list, as_tuple, encode_int};

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

fn evaluate(source: &str) -> i64 {
    call("literal_eval", &[text(source)])
}

#[test]
fn scalars_are_parsed() {
    exc::init();
    assert_eq!(value::as_integer(evaluate("42")), Some(42));
    assert_eq!(value::as_integer(evaluate("-7")), Some(-7));
    assert_eq!(value::as_integer(evaluate("+3")), Some(3));
    assert_eq!(value::as_float(evaluate("2.5")), Some(2.5));
    assert_eq!(value::as_float(evaluate("-1e2")), Some(-100.0));
    assert_eq!(value::as_str(evaluate("'red'")), Some("red"));
    assert_eq!(value::as_str(evaluate("\"a\\nb\"")), Some("a\nb"));
    assert_eq!(evaluate("True"), TRUE);
    assert_eq!(evaluate("False"), FALSE);
    assert_eq!(evaluate("None"), NONE);
    assert!(!exc::pending());
}

#[test]
fn containers_are_parsed() {
    exc::init();
    let list = evaluate("[1, 2, 3]");
    let items = as_list(list).expect("list");
    assert_eq!(items.len(), 3);
    assert_eq!(value::as_integer(items[2]), Some(3));

    let tuple = evaluate("('a', 1)");
    let items = as_tuple(tuple).expect("tuple");
    assert_eq!(value::as_str(items[0]), Some("a"));
    assert_eq!(value::as_integer(items[1]), Some(1));

    assert_eq!(as_tuple(evaluate("()")).map(|items| items.len()), Some(0));
    assert_eq!(value::as_integer(evaluate("(5)")), Some(5));
    assert_eq!(as_tuple(evaluate("(5,)")).map(|items| items.len()), Some(1));

    let dict = evaluate("{'k': [1, 2]}");
    let pairs = as_dict(dict).expect("dict");
    assert_eq!(pairs.len(), 1);
    assert_eq!(value::as_str(pairs[0].0), Some("k"));
    assert_eq!(as_list(pairs[0].1).map(|items| items.len()), Some(2));

    // A bare tuple expression without parentheses (dbm's directory-file
    // format is `'key', (pos, size)`).
    let bare = evaluate("'a', (0, 5),");
    let items = as_tuple(bare).expect("bare tuple");
    assert_eq!(items.len(), 2);
    assert_eq!(value::as_str(items[0]), Some("a"));
    assert_eq!(as_tuple(items[1]).map(|tuple| tuple.len()), Some(2));
    assert!(!exc::pending());
}

#[test]
fn malformed_input_raises_value_error() {
    exc::init();
    assert_eq!(evaluate("1 + 2"), NONE);
    assert!(exc::pending());
    exc::clear();
    assert_eq!(evaluate("1 2"), NONE);
    assert!(exc::pending());
    exc::clear();
    assert_eq!(evaluate("{'k' 1}"), NONE);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn non_string_argument_raises_type_error() {
    exc::init();
    let number = encode_int(1).expect("small int");
    call("literal_eval", &[number]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn arg_node_is_a_constructible_ast_class() {
    exc::init();
    let class = class_value("ast", "arg").expect("ast.arg class");
    assert_eq!(value::class_display_name(class), Some("arg"));

    let node = call_kw(
        "arg",
        &[],
        &[
            ("arg".to_string(), text("value")),
            ("annotation".to_string(), NONE),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(node), Some(class));
    assert_eq!(
        value::instance_attr(node, "arg").and_then(value::as_str),
        Some("value")
    );
    assert_eq!(value::instance_attr(node, "annotation"), Some(NONE));
    assert_eq!(value::instance_attr(node, "type_comment"), Some(NONE));

    // Positional construction stores the fields in CPython order.
    let positional = call("arg", &[text("item"), NONE, text("int")]);
    assert_eq!(
        value::instance_attr(positional, "arg").and_then(value::as_str),
        Some("item")
    );
    assert_eq!(
        value::instance_attr(positional, "type_comment").and_then(value::as_str),
        Some("int")
    );
    assert!(!exc::pending());
}

fn fields_of(class: i64) -> Vec<Option<&'static str>> {
    match value::class_lookup(class, "_fields") {
        Some(value::ClassEntry::Attr(fields)) => value::as_tuple(fields)
            .expect("_fields tuple")
            .iter()
            .map(|field| value::as_str(*field))
            .collect(),
        _ => panic!("class has no _fields"),
    }
}

#[test]
fn statement_and_helper_nodes_are_real_classes() {
    exc::init();
    let expected: &[(&str, &[&str])] = &[
        ("Return", &["value"]),
        ("If", &["test", "body", "orelse"]),
        ("Else", &["body"]),
        ("For", &["target", "iter", "body", "orelse", "type_comment"]),
        ("While", &["test", "body", "orelse"]),
        ("Try", &["body", "handlers", "orelse", "finalbody"]),
        ("ExceptHandler", &["type", "name", "body"]),
        ("Raise", &["exc", "cause"]),
        ("Assert", &["test", "msg"]),
        ("Import", &["names"]),
        ("ImportFrom", &["module", "names", "level"]),
        (
            "FunctionDef",
            &[
                "name",
                "args",
                "body",
                "decorator_list",
                "returns",
                "type_comment",
                "type_params",
            ],
        ),
        (
            "AsyncFunctionDef",
            &[
                "name",
                "args",
                "body",
                "decorator_list",
                "returns",
                "type_comment",
                "type_params",
            ],
        ),
        (
            "ClassDef",
            &[
                "name",
                "bases",
                "keywords",
                "body",
                "decorator_list",
                "type_params",
            ],
        ),
        ("With", &["items", "body", "type_comment"]),
        ("AsyncWith", &["items", "body", "type_comment"]),
        ("Match", &["subject", "cases"]),
        ("match_case", &["pattern", "guard", "body"]),
        ("AugAssign", &["target", "op", "value"]),
        ("AnnAssign", &["target", "annotation", "value", "simple"]),
        ("Delete", &["targets"]),
        ("Global", &["names"]),
        ("Nonlocal", &["names"]),
        ("Pass", &[]),
        ("Break", &[]),
        ("Continue", &[]),
        ("Yield", &["value"]),
        ("YieldFrom", &["value"]),
        ("Await", &["value"]),
        ("Lambda", &["args", "body"]),
        ("JoinedStr", &["values"]),
        ("FormattedValue", &["value", "conversion", "format_spec"]),
        ("comprehension", &["target", "iter", "ifs", "is_async"]),
        (
            "arguments",
            &[
                "posonlyargs",
                "args",
                "vararg",
                "kwonlyargs",
                "kw_defaults",
                "kwarg",
                "defaults",
            ],
        ),
        ("alias", &["name", "asname"]),
        ("withitem", &["context_expr", "optional_vars"]),
        ("TypeAlias", &["name", "type_params", "value"]),
        ("TypeVar", &["name", "bound", "default_value"]),
        ("ParamSpec", &["name", "default_value"]),
        ("TypeVarTuple", &["name", "default_value"]),
        ("Assign", &["targets", "value", "type_comment"]),
        ("NamedExpr", &["target", "value"]),
        ("TypeIgnore", &["lineno", "tag"]),
        ("TryStar", &["body", "handlers", "orelse", "finalbody"]),
        (
            "AsyncFor",
            &["target", "iter", "body", "orelse", "type_comment"],
        ),
        ("MatchValue", &["value"]),
        ("MatchSingleton", &["value"]),
        ("MatchSequence", &["patterns"]),
        ("MatchMapping", &["keys", "patterns", "rest"]),
        (
            "MatchClass",
            &["cls", "patterns", "kwd_attrs", "kwd_patterns"],
        ),
        ("MatchStar", &["name"]),
        ("MatchAs", &["pattern", "name"]),
        ("MatchOr", &["patterns"]),
        ("ListComp", &["elt", "generators"]),
        ("SetComp", &["elt", "generators"]),
        ("DictComp", &["key", "value", "generators"]),
        ("GeneratorExp", &["elt", "generators"]),
    ];
    for (name, fields) in expected {
        let class = class_value("ast", name).unwrap_or_else(|| panic!("ast.{name}"));
        assert_eq!(value::class_display_name(class), Some(*name));
        assert_eq!(
            fields_of(class),
            fields.iter().map(|field| Some(*field)).collect::<Vec<_>>()
        );
        // A bare construction yields an instance of that class.
        let node = call_kw(name, &[], &[]);
        assert!(!exc::pending(), "constructing ast.{name}");
        assert_eq!(value::instance_class_value(node), Some(class));
        assert_eq!(node_class(name), Some(class));
    }
    assert!(!exc::pending());
}

#[test]
fn statement_construction_uses_cpython_defaults() {
    exc::init();
    let ret = call_kw("Return", &[], &[("value".to_string(), NONE)]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(ret, "value"), Some(NONE));

    let first = call_kw("If", &[], &[]);
    let second = call_kw("If", &[], &[]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(first, "test"), Some(NONE));
    let first_body = value::instance_attr(first, "body").expect("If.body");
    let second_body = value::instance_attr(second, "body").expect("If.body");
    assert_eq!(as_list(first_body).map(|items| items.len()), Some(0));
    assert_eq!(
        as_list(value::instance_attr(first, "orelse").unwrap()).map(|items| items.len()),
        Some(0)
    );
    assert_ne!(first_body, second_body, "each node gets a fresh list");

    let handler = call("ExceptHandler", &[]);
    assert_eq!(
        as_list(value::instance_attr(handler, "body").unwrap()).map(|items| items.len()),
        Some(0)
    );

    let func = call_kw("FunctionDef", &[], &[("name".to_string(), text("f"))]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(func, "name").and_then(value::as_str),
        Some("f")
    );
    assert_eq!(
        as_list(value::instance_attr(func, "decorator_list").unwrap()).map(|items| items.len()),
        Some(0)
    );
    assert_eq!(value::instance_attr(func, "returns"), Some(NONE));

    // `Assign` is the primary statement node importers need.
    let assign_class = class_value("ast", "Assign").expect("ast.Assign");
    assert_eq!(
        crate::modules::module_get_by_name("ast", "Assign"),
        assign_class
    );
    assert_eq!(
        crate::modules::module_get_by_name("_ast", "Assign"),
        assign_class
    );
    let assign = call_kw(
        "Assign",
        &[],
        &[
            ("value".to_string(), NONE),
            ("type_comment".to_string(), NONE),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(assign), Some(assign_class));
    assert_eq!(
        as_list(value::instance_attr(assign, "targets").unwrap()).map(|items| items.len()),
        Some(0)
    );
    assert_eq!(value::instance_attr(assign, "value"), Some(NONE));

    let named = call("NamedExpr", &[]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(named, "target"), Some(NONE));
    assert_eq!(value::instance_attr(named, "value"), Some(NONE));

    // A positional field and the same field by keyword conflict.
    let _ = call_kw("Return", &[NONE], &[("value".to_string(), NONE)]);
    assert!(exc::pending());
    exc::clear();

    // Too many positional fields are rejected, never stored as extras.
    let _ = call("Return", &[NONE, NONE]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn unknown_node_fields_raise_type_error() {
    exc::init();
    let node = call_kw("Return", &[], &[("bogus".to_string(), NONE)]);
    assert_eq!(node, NONE);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn node_aliases_share_the_canonical_class() {
    exc::init();
    assert_eq!(
        class_value("ast", "MatchCase"),
        class_value("ast", "match_case")
    );
    assert_eq!(
        class_value("ast", "Comprehension"),
        class_value("ast", "comprehension")
    );
    // `_ast` is an alias module: its names resolve to the same classes.
    assert_eq!(
        crate::modules::module_get_by_name("_ast", "Return"),
        class_value("ast", "Return").expect("ast.Return")
    );
    assert_eq!(
        crate::modules::module_get_by_name("_ast", "MatchCase"),
        class_value("ast", "match_case").expect("ast.match_case")
    );
    let node = call_kw("Comprehension", &[], &[]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_class_value(node),
        class_value("ast", "comprehension")
    );
    assert_eq!(
        as_list(value::instance_attr(node, "ifs").unwrap()).map(|items| items.len()),
        Some(0)
    );
}

#[test]
fn existing_expression_node_defaults_are_unchanged() {
    exc::init();
    let name = call_kw("Name", &[], &[]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(name, "id"), Some(NONE));
    assert_eq!(value::instance_attr(name, "ctx"), Some(NONE));
    assert_eq!(
        fields_of(class_value("ast", "Name").unwrap()),
        vec![Some("id"), Some("ctx")]
    );
    let call_node = call_kw("Call", &[], &[]);
    assert_eq!(value::instance_attr(call_node, "args"), Some(NONE));
    assert_eq!(value::instance_attr(call_node, "keywords"), Some(NONE));
}

#[test]
fn operator_and_context_classes_expose_empty_fields() {
    exc::init();
    for name in ["Lt", "Is", "USub", "Or", "Load", "Del"] {
        let class = class_value("ast", name).unwrap_or_else(|| panic!("ast.{name}"));
        assert!(
            fields_of(class).is_empty(),
            "ast.{name} should expose an empty _fields tuple"
        );
    }
    // The instance still materialises through the operator class call path.
    let less_than = call("Lt", &[]);
    assert!(!exc::pending());
    assert_eq!(node_name(less_than), Some("Lt"));
}

#[test]
fn unparse_renders_empty_sets_and_non_finite_floats() {
    exc::init();
    let empty_set = call("Set", &[value::list_new(Vec::new())]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("unparse", &[empty_set])),
        Some("{*()}")
    );

    let nan = call("Constant", &[value::float_new(f64::NAN)]);
    assert_eq!(
        value::as_str(call("unparse", &[nan])),
        Some("(1e1000-1e1000)")
    );
    let infinity = call("Constant", &[value::float_new(f64::INFINITY)]);
    assert_eq!(
        value::as_str(call("unparse", &[infinity])),
        Some("1e1000")
    );
    assert!(!exc::pending());

    // The rendered NaN expression parses back into an expression, not a Name.
    let parsed = call(
        "parse",
        &[
            text("(1e1000-1e1000)"),
            text("<test>"),
            text("eval"),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        node_name(value::instance_attr(parsed, "body").unwrap()),
        Some("BinOp")
    );
}

fn parse_module(source: &str) -> i64 {
    let module = call("parse", &[text(source)]);
    assert!(!exc::pending(), "parsing {source:?}");
    module
}

fn module_body(module: i64) -> &'static [i64] {
    value::as_list(value::instance_attr(module, "body").unwrap()).expect("module body")
}

#[test]
fn parse_reports_syntax_errors() {
    exc::init();
    // An unclosed bracket is a syntax error, not a successful empty parse.
    let _ = call("parse", &[text("("), text("<test>"), text("eval")]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), i64::from(SYNTAX_ERROR));
    exc::clear();
}

#[test]
fn parse_builds_function_definitions_arguments_and_decorators() {
    exc::init();
    let source = "def f(a, b = 2): pass";
    let module = parse_module(source);
    let body = module_body(module);
    assert_eq!(body.len(), 1);
    let function = body[0];
    assert_eq!(node_name(function), Some("FunctionDef"));
    assert_eq!(
        value::instance_attr(function, "name").and_then(value::as_str),
        Some("f")
    );
    let arguments = value::instance_attr(function, "args").expect("arguments");
    let positional = value::as_list(value::instance_attr(arguments, "args").unwrap()).unwrap();
    assert_eq!(positional.len(), 2);
    assert_eq!(
        value::instance_attr(positional[1], "arg").and_then(value::as_str),
        Some("b")
    );
    let defaults = value::as_list(value::instance_attr(arguments, "defaults").unwrap()).unwrap();
    assert_eq!(defaults.len(), 1);
    // CPython stores each default as the AST node of the expression
    // (`Constant(value=2)`), not as a bare runtime value.
    assert_eq!(node_name(defaults[0]), Some("Constant"));
    assert_eq!(
        value::instance_attr(defaults[0], "value").and_then(value::as_integer),
        Some(2)
    );
    let suite = value::as_list(value::instance_attr(function, "body").unwrap()).unwrap();
    assert_eq!(node_name(suite[0]), Some("Pass"));
    assert!(value::as_list(value::instance_attr(function, "decorator_list").unwrap())
        .unwrap()
        .is_empty());
    // A parsed module unparses to CPython's canonical spelling.
    assert_eq!(
        value::as_str(call("unparse", &[module])),
        Some("def f(a, b=2):\n    pass")
    );

    let decorated = parse_module("@f1(arg)\n@f2\nclass Foo(metaclass=type, *[], **{}): pass");
    let body = module_body(decorated);
    assert_eq!(body.len(), 1);
    let class = body[0];
    assert_eq!(node_name(class), Some("ClassDef"));
    assert_eq!(
        value::instance_attr(class, "name").and_then(value::as_str),
        Some("Foo")
    );
    let decorators = value::as_list(value::instance_attr(class, "decorator_list").unwrap()).unwrap();
    assert_eq!(decorators.len(), 2);
    assert_eq!(node_name(decorators[0]), Some("Call"));
    assert_eq!(node_name(decorators[1]), Some("Name"));
    let bases = value::as_list(value::instance_attr(class, "bases").unwrap()).unwrap();
    assert_eq!(bases.len(), 1);
    assert_eq!(node_name(bases[0]), Some("Starred"));
    let keywords = value::as_list(value::instance_attr(class, "keywords").unwrap()).unwrap();
    assert_eq!(keywords.len(), 2);
    assert_eq!(
        value::instance_attr(keywords[0], "arg").and_then(value::as_str),
        Some("metaclass")
    );
    assert_eq!(value::instance_attr(keywords[1], "arg"), Some(NONE));
    assert!(!exc::pending());
}

#[test]
fn parse_builds_delete_statements_with_delete_context() {
    exc::init();
    let source = "del x, y, z";
    let module = parse_module(source);
    let body = module_body(module);
    assert_eq!(body.len(), 1);
    let statement = body[0];
    assert_eq!(node_name(statement), Some("Delete"));
    let targets = value::as_list(value::instance_attr(statement, "targets").unwrap()).unwrap();
    assert_eq!(targets.len(), 3);
    assert_eq!(
        value::instance_attr(targets[0], "id").and_then(value::as_str),
        Some("x")
    );
    let context = value::instance_attr(targets[0], "ctx").expect("delete context");
    assert_eq!(
        value::instance_class_value(context).and_then(value::class_display_name),
        Some("Del")
    );
    assert_eq!(value::as_str(call("unparse", &[module])), Some(source));
    assert!(!exc::pending());
}

#[test]
fn parse_and_unparse_support_a_function_docstring_suite() {
    exc::init();
    let source = "def f():\n    '''doc'''";
    let module = parse_module(source);
    let function = module_body(module)[0];
    let suite = value::as_list(value::instance_attr(function, "body").unwrap()).unwrap();
    assert_eq!(suite.len(), 1);
    assert_eq!(node_name(suite[0]), Some("Expr"));
    assert_eq!(
        value::instance_attr(suite[0], "value").map(|value_node| {
            value::instance_attr(value_node, "value").and_then(value::as_str)
        }),
        Some(Some("doc"))
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_manually_built_functions_and_classes() {
    exc::init();
    let arguments = call_kw("arguments", &[], &[]);
    let pass = call("Pass", &[]);
    let function = call_kw(
        "FunctionDef",
        &[],
        &[
            ("name".to_string(), text("f")),
            ("args".to_string(), arguments),
            ("body".to_string(), value::list_new(vec![pass])),
            (
                "decorator_list".to_string(),
                value::list_new(Vec::new()),
            ),
            ("returns".to_string(), NONE),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("unparse", &[function])),
        Some("def f():\n    pass")
    );

    let pass = call("Pass", &[]);
    let class = call_kw(
        "ClassDef",
        &[],
        &[
            ("name".to_string(), text("X")),
            ("bases".to_string(), value::list_new(Vec::new())),
            ("keywords".to_string(), value::list_new(Vec::new())),
            ("body".to_string(), value::list_new(vec![pass])),
            (
                "decorator_list".to_string(),
                value::list_new(Vec::new()),
            ),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("unparse", &[class])),
        Some("class X:\n    pass")
    );
}

#[test]
fn parse_accepts_an_ast_module_and_string_literals_with_prefixes() {
    exc::init();
    // `compile()`/`ast.parse` accept a node tree, which is how the official
    // test round-trips a hand-built `Module`.
    let tuple = call("Constant", &[value::tuple_new(vec![encode_int(1).unwrap()])]);
    let statement = call("Expr", &[tuple]);
    let module = call("Module", &[value::list_new(vec![statement])]);
    let parsed = call("parse", &[module]);
    assert!(!exc::pending());
    assert_eq!(parsed, module);
    assert_eq!(value::as_str(call("unparse", &[parsed])), Some("(1,)"));

    let module = parse_module("u'foo'\nr'bar\\n'\nb'bytes'");
    let body = module_body(module);
    assert_eq!(body.len(), 3);
    let constant = |statement: i64| {
        let node = value::instance_attr(statement, "value").expect("Expr.value");
        value::instance_attr(node, "value").expect("Constant.value")
    };
    let first = constant(body[0]);
    assert_eq!(value::as_str(first), Some("foo"));
    let second = constant(body[1]);
    assert_eq!(value::as_str(second), Some("bar\\n"));
    let third = constant(body[2]);
    assert_eq!(value::type_name(third), "bytes");
    assert!(!exc::pending());
}

fn unparsed(source: &str) -> String {
    let module = parse_module(source);
    value::as_str(call("unparse", &[module]))
        .unwrap_or_else(|| panic!("unparse failed for {source:?}"))
        .to_string()
}

#[test]
fn unparse_matches_cpython_parentheses_and_spacing() {
    exc::init();
    let cases = [
        ("1 * 2 + 3", "1 * 2 + 3"),
        ("(1 + 2) * 3", "(1 + 2) * 3"),
        ("1 - (2 - 3)", "1 - (2 - 3)"),
        ("x and (y and z)", "x and (y and z)"),
        ("(x and y) and z", "(x and y) and z"),
        ("x or (y or z)", "x or (y or z)"),
        ("(x ** y) ** z ** q", "(x ** y) ** z ** q"),
        ("x == (not y)", "x == (not y)"),
        ("x != (not y and z)", "x != (not y and z)"),
        ("x == (y or not z)", "x == (y or not z)"),
        ("x and (not y)", "x and (not y)"),
        ("not x == y", "not x == y"),
        ("a if b else c if d else e", "a if b else c if d else e"),
        ("(a if b else c) if d else e", "(a if b else c) if d else e"),
        ("(lambda: int)()", "(lambda: int)()"),
        ("a[i,]", "a[i,]"),
        ("a[i, j]", "a[i, j]"),
        ("3 .__abs__()", "3 .__abs__()"),
        ("a, b", "(a, b)"),
        ("a, b = c, d", "a, b = (c, d)"),
        ("f(a, b)", "f(a, b)"),
        ("f((a, b))", "f((a, b))"),
        ("x = a, b, c", "x = (a, b, c)"),
        ("yield a, b", "yield (a, b)"),
        ("yield from x", "yield from x"),
        ("await x ** 2", "await x ** 2"),
    ];
    for (source, expected) in cases {
        assert_eq!(unparsed(source), expected, "source {source:?}");
    }
    assert!(!exc::pending());
}

#[test]
fn parse_builds_parenthesized_unary_not_as_a_comparator() {
    exc::init();
    let module = parse_module("x == (not y)");
    let statement = module_body(module)[0];
    let compare = value::instance_attr(statement, "value").expect("Expr.value");
    assert_eq!(node_name(compare), Some("Compare"));
    let comparators =
        value::as_list(value::instance_attr(compare, "comparators").unwrap()).unwrap();
    assert_eq!(comparators.len(), 1);
    let unary = comparators[0];
    assert_eq!(node_name(unary), Some("UnaryOp"));
    assert_eq!(
        value::instance_attr(unary, "operand").and_then(|operand| {
            value::instance_attr(operand, "id").and_then(value::as_str)
        }),
        Some("y")
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_docstrings_with_triple_quotes() {
    exc::init();
    assert_eq!(
        unparsed("'''module doc'''\nx = 1"),
        "\"\"\"module doc\"\"\"\nx = 1"
    );
    assert_eq!(
        unparsed("def f():\n    '''doc'''\n    pass"),
        "def f():\n    \"\"\"doc\"\"\"\n    pass"
    );
    // A leading string in a non-docstring suite stays a normal literal.
    assert_eq!(
        unparsed("if x:\n    'not a docstring'"),
        "if x:\n    'not a docstring'"
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_imports_assignments_and_control_flow() {
    exc::init();
    let cases = [
        ("import os, sys as system", "import os, sys as system"),
        (
            "from ..australia import shrimp as prawns",
            "from ..australia import shrimp as prawns",
        ),
        ("from . import fred", "from . import fred"),
        ("a = b = c", "a = b = c"),
        ("a, *b, c = seq", "a, *b, c = seq"),
        ("i += 1", "i += 1"),
        ("i: int = 1", "i: int = 1"),
        ("global x, y", "global x, y"),
        ("assert x, 'message'", "assert x, 'message'"),
        ("raise Error from cause", "raise Error from cause"),
        (
            "if a:\n    x = 1\nelif b:\n    x = 2\nelse:\n    x = 3",
            "if a:\n    x = 1\nelif b:\n    x = 2\nelse:\n    x = 3",
        ),
        (
            "for x in y:\n    pass\nelse:\n    z = 1",
            "for x in y:\n    pass\nelse:\n    z = 1",
        ),
        (
            "while x:\n    break\nelse:\n    pass",
            "while x:\n    break\nelse:\n    pass",
        ),
        (
            "with f() as x, g() as y:\n    pass",
            "with f() as x, g() as y:\n    pass",
        ),
        (
            "try:\n    x = 1\nexcept Error as e:\n    raise\nelse:\n    pass\nfinally:\n    pass",
            "try:\n    x = 1\nexcept Error as e:\n    raise\nelse:\n    pass\nfinally:\n    pass",
        ),
        (
            "try:\n    x = 1\nexcept* Error:\n    pass",
            "try:\n    x = 1\nexcept* Error:\n    pass",
        ),
        ("type A[T: int = int, **P = int] = list[T]", "type A[T: int = int, **P = int] = list[T]"),
    ];
    for (source, expected) in cases {
        assert_eq!(unparsed(source), expected, "source {source:?}");
    }
    assert!(!exc::pending());
}

#[test]
fn unparse_preserves_type_parameters_and_lambda_parameters() {
    exc::init();
    assert_eq!(
        unparsed("def f[T: int = int, **P = int, *Ts = *int]():\n    pass"),
        "def f[T: int = int, **P = int, *Ts = *int]():\n    pass"
    );
    assert_eq!(
        unparsed("class C[T]():\n    pass"),
        "class C[T]:\n    pass"
    );
    // The hand-written expression parser does not model lambda parameter
    // lists yet, so build the node directly to exercise the unparser's
    // posonly/kwonly rendering.
    let arg = |name: &str| call("arg", &[text(name), value::NONE, value::NONE]);
    let arguments = call(
        "arguments",
        &[
            value::list_new(vec![arg("x"), arg("y")]),
            value::list_new(vec![arg("z"), arg("q")]),
            value::NONE,
            value::list_new(vec![arg("u")]),
            value::list_new(vec![value::NONE]),
            value::NONE,
            value::list_new(Vec::new()),
        ],
    );
    let none_constant = call("Constant", &[value::NONE]);
    let lambda = call("Lambda", &[arguments, none_constant]);
    let rendered = call("unparse", &[lambda]);
    assert!(
        !exc::pending(),
        "unparse failed: {}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        value::as_str(rendered),
        Some("lambda x, y, /, z, q, *, u: None")
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_fstrings_and_tstrings() {
    exc::init();
    let cases = [
        ("f'a{a}a'", "f'a{a}a'"),
        ("f'{a!r}x{a!s}12{{}}{a!a}'", "f'{a!r}x{a!s}12{{}}{a!a}'"),
        ("f'{a:100_000{10}}'", "f'{a:100_000{10}}'"),
        ("f'{a:a{b}10}'", "f'{a:a{b}10}'"),
        ("f'{ {1:2}}'", "f'{ {1: 2}}'"),
        ("f'{x+y=}'", "f'x+y={x + y!r}'"),
        ("f\"{f'{x}\\n'}\\n\"", "f\"{f'{x}\\n'}\\n\""),
        ("t'foo {bar!s:.2f}'", "t'foo {bar!s:.2f}'"),
        ("t'{{a}}'", "t'{{a}}'"),
        ("t'{ {a}=}'", "t' {{a}}={ {a}!r}'"),
    ];
    for (source, expected) in cases {
        assert_eq!(unparsed(source), expected, "source {source:?}");
        assert!(!exc::pending(), "source {source:?}");
    }
}

#[test]
fn invalid_escape_sequences_warn_like_cpython() {
    exc::init();
    // Route warnings through CPython's `error` action so the test observes the
    // emission without depending on stderr formatting.
    crate::modules::warnings::call("resetwarnings", &[]);
    crate::modules::warnings::call("simplefilter", &[text("error")]);
    let module = call("parse", &[text("f\"{x:\\ }\"")]);
    assert!(exc::pending(), "invalid escape should raise with error filter");
    assert_eq!(crate::exc::pending_tag(), i64::from(crate::exc::SYNTAX_WARNING));
    exc::clear();
    let _ = module;
    crate::modules::warnings::call("resetwarnings", &[]);
    // A valid escaped backslash does not warn.
    let module = call("parse", &[text("f\"{x:\\\\ }\"")]);
    assert!(!exc::pending(), "valid escape must not warn");
    assert_eq!(
        value::as_str(call("unparse", &[module])),
        Some("f'{x:\\\\ }'")
    );
    assert!(!exc::pending());
}

#[test]
fn parse_collects_type_comments_and_ignores() {
    exc::init();
    let source = "a = 5 # type: int\nb = 6 # type: ignore\nfor x in y: # type: z\n    pass";
    let module = call(
        "parse",
        &[text(source), text("<test>"), text("exec"), TRUE],
    );
    assert!(!exc::pending());
    assert_eq!(value::as_str(call("unparse", &[module])), Some(source));
    let ignores = value::as_list(value::instance_attr(module, "type_ignores").unwrap())
        .expect("type_ignores list");
    assert_eq!(ignores.len(), 1);
    assert_eq!(
        value::instance_attr(ignores[0], "tag").and_then(value::as_str),
        Some("")
    );
    assert_eq!(
        value::instance_attr(ignores[0], "lineno").and_then(value::as_integer),
        Some(2)
    );
    assert!(!exc::pending());
}

#[test]
fn parse_supports_interactive_and_function_type_modes() {
    exc::init();
    let interactive = call(
        "parse",
        &[text("i = 1; 'x'"), text("<test>"), text("single")],
    );
    assert!(!exc::pending());
    assert_eq!(node_name(interactive), Some("Interactive"));
    assert_eq!(
        value::as_str(call("unparse", &[interactive])),
        Some("i = 1; 'x'")
    );

    let function_type = call(
        "parse",
        &[text("(int, str) -> None"), text("<test>"), text("func_type")],
    );
    assert!(!exc::pending());
    assert_eq!(node_name(function_type), Some("Expression"));
    let body = value::instance_attr(function_type, "body").unwrap();
    assert_eq!(node_name(body), Some("FunctionType"));
    assert_eq!(
        value::as_str(call("unparse", &[function_type])),
        Some("(int, str) -> None")
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_comprehensions() {
    exc::init();
    let load = call("Load", &[]);
    let name = |name: &str| call("Name", &[text(name), load]);
    let comprehension = |target: i64, iter: i64| {
        call(
            "comprehension",
            &[target, iter, value::list_new(Vec::new()), value::FALSE],
        )
    };
    let generators = |generator: i64| value::list_new(vec![generator]);
    let list_comp = call(
        "ListComp",
        &[name("x"), generators(comprehension(name("x"), name("y")))],
    );
    assert_eq!(
        value::as_str(call("unparse", &[list_comp])),
        Some("[x for x in y]")
    );
    let generator_exp = call(
        "GeneratorExp",
        &[name("x"), generators(comprehension(name("x"), name("y")))],
    );
    assert_eq!(
        value::as_str(call("unparse", &[generator_exp])),
        Some("(x for x in y)")
    );
    let set_comp = call(
        "SetComp",
        &[name("x"), generators(comprehension(name("x"), name("y")))],
    );
    assert_eq!(
        value::as_str(call("unparse", &[set_comp])),
        Some("{x for x in y}")
    );
    assert!(!exc::pending());
}

#[test]
fn unparse_renders_match_statements() {
    exc::init();
    let source = "match x:\n    case [a, *rest] if a:\n        pass\n    case Point(x=0, y=0) | None:\n        pass\n    case {'k': v, **rest}:\n        pass\n    case [1, 2] as pair:\n        pass\n    case _:\n        pass";
    assert_eq!(unparsed(source), source);
    assert!(!exc::pending());
}

fn position(node: i64, name: &str) -> Option<i64> {
    value::instance_attr(node, name).and_then(value::as_integer)
}

#[test]
fn parse_records_positions_inside_formatted_strings() {
    exc::init();
    let module = parse_module("f'{a * x()}'");
    let expression = module_body(module)[0];
    assert_eq!(node_name(expression), Some("Expr"));
    assert_eq!(position(expression, "lineno"), Some(1));
    let joined = value::instance_attr(expression, "value").expect("JoinedStr");
    assert_eq!(node_name(joined), Some("JoinedStr"));
    assert_eq!(position(joined, "lineno"), Some(1));
    assert_eq!(position(joined, "end_lineno"), Some(1));
    assert_eq!(position(joined, "col_offset"), Some(0));
    let values = value::as_list(value::instance_attr(joined, "values").unwrap()).unwrap();
    assert_eq!(values.len(), 1);
    let formatted = values[0];
    assert_eq!(node_name(formatted), Some("FormattedValue"));
    assert_eq!(position(formatted, "lineno"), Some(1));
    assert_eq!(position(formatted, "col_offset"), Some(2));
    let binop = value::instance_attr(formatted, "value").expect("BinOp");
    assert_eq!(node_name(binop), Some("BinOp"));
    assert_eq!(position(binop, "lineno"), Some(1));
    assert_eq!(position(binop, "col_offset"), Some(3));
    let left = value::instance_attr(binop, "left").expect("left Name");
    assert_eq!(node_name(left), Some("Name"));
    assert_eq!(position(left, "col_offset"), Some(3));
    let right = value::instance_attr(binop, "right").expect("right Call");
    assert_eq!(node_name(right), Some("Call"));
    assert_eq!(position(right, "col_offset"), Some(7));
    assert!(!exc::pending());
}

#[test]
fn parse_keeps_class_body_nodes_alive_across_collections() {
    exc::init();
    let mut source = String::from("class C:\n");
    for index in 0..96 {
        source.push_str(&format!("    def m{index}(self):\n        return {index}\n"));
    }
    let module = parse_module(&source);
    let class = module_body(module)[0];
    assert_eq!(node_name(class), Some("ClassDef"));
    let body = value::as_list(value::instance_attr(class, "body").unwrap()).unwrap();
    assert_eq!(body.len(), 96);
    for (index, statement) in body.iter().enumerate() {
        assert_eq!(node_name(*statement), Some("FunctionDef"));
        let expected = format!("m{index}");
        assert_eq!(
            value::instance_attr(*statement, "name").and_then(value::as_str),
            Some(expected.as_str()),
            "method {index} keeps its name"
        );
        assert_eq!(
            position(*statement, "lineno"),
            Some(2 + index as i64 * 2),
            "method {index} keeps its line"
        );
    }
    assert!(!exc::pending());
}

#[test]
fn parse_supports_lambdas_with_commas_and_comprehensions() {
    exc::init();
    assert_eq!(
        unparsed("x = lambda a, b = 2: a + b"),
        "x = lambda a, b=2: a + b"
    );
    assert_eq!(unparsed("x = [i for i in r if i]"), "x = [i for i in r if i]");
    assert_eq!(
        unparsed("x = {k: v for k, v in d.items()}"),
        "x = {k: v for k, v in d.items()}"
    );
    assert!(!exc::pending());
}

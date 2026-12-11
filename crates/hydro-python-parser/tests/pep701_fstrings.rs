//! PEP 701 (CPython 3.12+) f-string syntax tests for the forked parser.

use hydro_python_parser::ast::{self, Expr};
use hydro_python_parser::lexer::LexicalErrorType;
use hydro_python_parser::{FStringErrorType, Parse, ParseError, ParseErrorType};

fn parse_expr(source: &str) -> Expr {
    Expr::parse(source, "<test>").unwrap_or_else(|err| panic!("failed to parse {source:?}: {err}"))
}

fn parse_error(source: &str) -> ParseError {
    Expr::parse(source, "<test>").expect_err(&format!("expected a parse error for {source:?}"))
}

fn single_formatted_value(expr: &Expr) -> &ast::ExprFormattedValue {
    let Expr::JoinedStr(joined) = expr else {
        panic!("expected a JoinedStr, got {expr:?}");
    };
    assert_eq!(joined.values.len(), 1, "expected one value: {joined:?}");
    let Expr::FormattedValue(value) = &joined.values[0] else {
        panic!("expected a FormattedValue, got {:?}", joined.values[0]);
    };
    value
}

#[test]
fn same_quote_reuse_in_fstring_expressions() {
    // The classic pre-PEP 701 rejection: the inner string uses the same quote
    // as the enclosing f-string.
    for source in [r#"f"{x['key']}""#, r#"f"{x["key"]}""#] {
        let expr = parse_expr(source);
        let value = single_formatted_value(&expr);
        let Expr::Subscript(subscript) = value.value.as_ref() else {
            panic!("expected subscript in {source:?}: {value:?}");
        };
        let Expr::Name(name) = subscript.value.as_ref() else {
            panic!("expected name in {source:?}: {subscript:?}");
        };
        assert_eq!(name.id.as_str(), "x");
    }
}

#[test]
fn nested_fstrings_with_reused_quotes() {
    let expr = parse_expr(r#"f"{f"{x}"}""#);
    let outer = single_formatted_value(&expr);
    let Expr::JoinedStr(inner) = outer.value.as_ref() else {
        panic!("expected nested f-string, got {outer:?}");
    };
    assert_eq!(inner.values.len(), 1);
    assert!(matches!(
        &inner.values[0],
        Expr::FormattedValue(value)
            if matches!(value.value.as_ref(), Expr::Name(name) if name.id.as_str() == "x")
    ));
}

#[test]
fn nested_fstring_with_indexing_and_quote_reuse() {
    let expr = parse_expr(r#"f"outer {f"inner {x["key"]}"} tail""#);
    let Expr::JoinedStr(outer) = &expr else {
        panic!("expected JoinedStr, got {expr:?}");
    };
    let outer_value = outer
        .values
        .iter()
        .find_map(|value| match value {
            Expr::FormattedValue(value) => Some(value),
            _ => None,
        })
        .expect("outer interpolation");
    let Expr::JoinedStr(inner) = outer_value.value.as_ref() else {
        panic!("expected nested f-string, got {outer_value:?}");
    };
    let inner_value = inner
        .values
        .iter()
        .find_map(|value| match value {
            Expr::FormattedValue(value) => Some(value),
            _ => None,
        })
        .expect("inner interpolation");
    assert!(matches!(inner_value.value.as_ref(), Expr::Subscript(_)));
}

#[test]
fn backslashes_in_replacement_fields() {
    // PEP 701 allows backslashes in the expression part.
    let expr = parse_expr(r#"f"{'\n' + x}""#);
    let value = single_formatted_value(&expr);
    let Expr::BinOp(_) = value.value.as_ref() else {
        panic!("expected BinOp, got {value:?}");
    };
}

#[test]
fn comments_in_triple_quoted_replacement_fields() {
    let expr = parse_expr("f\"\"\"{x  # a comment\n}\"\"\"");
    let value = single_formatted_value(&expr);
    assert!(matches!(value.value.as_ref(), Expr::Name(name) if name.id.as_str() == "x"));
}

#[test]
fn format_spec_with_nested_expression_and_reused_quotes() {
    let expr = parse_expr(r#"f"{x:{"^10"}}""#);
    let value = single_formatted_value(&expr);
    let spec = value.format_spec.as_ref().expect("expected a format spec");
    let Expr::JoinedStr(joined) = spec.as_ref() else {
        panic!("expected JoinedStr format spec, got {spec:?}");
    };
    assert_eq!(joined.values.len(), 1);
    assert!(matches!(&joined.values[0], Expr::FormattedValue(_)));
}

#[test]
fn replacement_fields_nested_in_format_spec() {
    // Two levels of nesting through a format spec are legal (CPython allows a
    // curly-bracket expression depth of two, `MAX_EXPR_NESTING`). This is the
    // shape used by test_fstring.py's `test_format_specifier_expressions`.
    let expr = parse_expr(r#"f'result: {value:{width:{0}}.{precision:1}}'"#);
    let Expr::JoinedStr(joined) = &expr else {
        panic!("expected JoinedStr, got {expr:?}");
    };
    // The `result: ` prefix plus the interpolation.
    assert_eq!(joined.values.len(), 2, "{:?}", joined.values);
    let Expr::FormattedValue(value) = &joined.values[1] else {
        panic!("expected a formatted value, got {:?}", joined.values[1]);
    };
    let spec = value.format_spec.as_ref().expect("expected a format spec");
    let Expr::JoinedStr(spec) = spec.as_ref() else {
        panic!("expected JoinedStr format spec, got {spec:?}");
    };

    // `{width:{0}}` "." `{precision:1}`
    assert_eq!(spec.values.len(), 3, "{:?}", spec.values);

    let Expr::FormattedValue(width) = &spec.values[0] else {
        panic!("expected the width field, got {:?}", spec.values[0]);
    };
    assert!(matches!(width.value.as_ref(), Expr::Name(name) if name.id.as_str() == "width"));
    let width_spec = width.format_spec.as_deref().expect("width format spec");
    let Expr::JoinedStr(width_spec) = width_spec else {
        panic!("expected JoinedStr width spec, got {width_spec:?}");
    };
    assert_eq!(width_spec.values.len(), 1, "{:?}", width_spec.values);
    assert!(
        matches!(
            &width_spec.values[0],
            Expr::FormattedValue(inner)
                if matches!(
                    inner.value.as_ref(),
                    Expr::Constant(constant) if matches!(&constant.value, ast::Constant::Int(_)))
        ),
        "unexpected width spec: {:?}",
        width_spec.values
    );

    assert!(matches!(
        &spec.values[1],
        Expr::Constant(constant)
            if matches!(&constant.value, ast::Constant::Str(text) if text.as_str() == ".")
    ));

    let Expr::FormattedValue(precision) = &spec.values[2] else {
        panic!("expected the precision field, got {:?}", spec.values[2]);
    };
    assert!(matches!(
        precision.value.as_ref(),
        Expr::Name(name) if name.id.as_str() == "precision"
    ));
}

#[test]
fn replacement_fields_nested_too_deeply_are_rejected() {
    // Three levels of nesting are one past CPython's limit.
    let error = parse_error(r#"f'{a:{b:{c:{d}}}}'"#);
    assert!(
        matches!(
            &error.error,
            ParseErrorType::Lexical(LexicalErrorType::FStringError(
                FStringErrorType::ExpressionNestedTooDeeply
            ))
        ),
        "{error:?}"
    );

    // ... while two levels still parse.
    parse_expr(r#"f'{a:{b:{c}}}'"#);
}

#[test]
fn multiline_expression_in_single_quoted_fstring() {
    // PEP 701 tokenizes a replacement-field expression like any other bracketed
    // expression, so it may span physical lines even when the f-string itself is
    // single quoted. test_grammar.py's `test_complex_lambda` relies on this.
    let expr = parse_expr("f\"{call(\n    foo=lambda: '、、、',\n    bar=lambda: 'xyz',\n)}\"");
    let value = single_formatted_value(&expr);
    let Expr::Call(call) = value.value.as_ref() else {
        panic!("expected a call, got {value:?}");
    };
    assert_eq!(call.keywords.len(), 2, "{call:?}");
}

#[test]
fn newline_in_format_spec_of_single_quoted_fstring_is_rejected() {
    // A format spec is literal text, not an expression, so it still may not span
    // lines inside a single-quoted literal. Triple-quoted literals allow it.
    let error = parse_error("f\"{x:\n>10}\"");
    assert!(
        matches!(&error.error, ParseErrorType::Lexical(_)),
        "{error:?}"
    );
    parse_expr("f\"\"\"{x:\n>10}\"\"\"");
}

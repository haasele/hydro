//! PEP 701 (CPython 3.12+) f-string syntax tests for the forked parser.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

#[test]
fn three_level_format_spec_nesting() {
    // CPython's MAX_EXPR_NESTING is 3: the outer field plus two fields nested
    // in its format spec. See test_fstring.test_format_specifier_expressions.
    let expr = parse_expr(r#"f'result: {value:{width:{0}}.{precision:1}}'"#);
    let Expr::JoinedStr(joined) = &expr else {
        panic!("expected JoinedStr, got {expr:?}");
    };
    let value = joined
        .values
        .iter()
        .find_map(|value| match value {
            Expr::FormattedValue(value) => Some(value),
            _ => None,
        })
        .expect("outer interpolation");
    let spec = value.format_spec.as_ref().expect("outer format spec");
    let Expr::JoinedStr(spec) = spec.as_ref() else {
        panic!("expected JoinedStr format spec, got {spec:?}");
    };
    let nested: Vec<_> = spec
        .values
        .iter()
        .filter_map(|value| match value {
            Expr::FormattedValue(value) => Some(value),
            _ => None,
        })
        .collect();
    assert_eq!(nested.len(), 2, "expected two nested spec fields: {spec:?}");
    let inner_spec = nested[0]
        .format_spec
        .as_ref()
        .expect("nested field's own format spec");
    let Expr::JoinedStr(inner_spec) = inner_spec.as_ref() else {
        panic!("expected JoinedStr format spec, got {inner_spec:?}");
    };
    assert!(
        inner_spec
            .values
            .iter()
            .any(|value| matches!(value, Expr::FormattedValue(_))),
        "expected `{{0}}` inside the nested format spec: {inner_spec:?}"
    );
}

#[test]
fn fourth_level_format_spec_nesting_is_rejected() {
    assert!(
        Expr::parse(r#"f'{a:{b:{c:{d}}}}'"#, "<test>").is_err(),
        "a fourth nested replacement field must be a syntax error"
    );
}

#[test]
fn newline_inside_single_quoted_replacement_field() {
    // PEP 701 allows newlines inside a replacement field expression even when
    // the enclosing literal is single quoted (test_grammar.test_complex_lambda).
    let source = "f\"{test1(\n    foo=lambda: 1,\n    bar=lambda: 2,\n)}\"";
    let expr = parse_expr(source);
    assert!(matches!(expr, Expr::JoinedStr(_)));
}

#[test]
fn newline_in_single_quoted_format_spec_is_rejected() {
    let err = Expr::parse("f'{1:d\n}'", "<test>")
        .expect_err("a newline in a single-quoted format spec must fail");
    let message = err.to_string();
    assert!(
        message.contains("newlines are not allowed in format specifiers"),
        "unexpected error: {message}"
    );
}

#[test]
fn non_ascii_literal_inside_multiline_fstring() {
    // Regression test for test_grammar.test_complex_lambda: multi-byte
    // characters must not confuse the literal scanner's position handling.
    let source = "f\"{test1(\n    foo=lambda: '、、、、、、、、、、、、、、、、、',\n    bar=lambda: 'abcdefghijklmnopqrstuvwxyz 123456789 123456789',\n)}\"";
    let expr = parse_expr(source);
    assert!(matches!(expr, Expr::JoinedStr(_)));
}

#[test]
fn unterminated_replacement_field_reports_expecting_rbrace() {
    let err =
        Expr::parse("f'{'", "<test>").expect_err("an unterminated replacement field must fail");
    let message = err.to_string();
    assert!(
        message.contains("f-string: expecting '}'"),
        "unexpected error: {message}"
    );
}

#[test]
fn non_ascii_literals_in_raw_and_triple_quoted_strings() {
    // Byte offsets are tracked across multi-byte source characters; every
    // literal flavour must scan to its real closing quote.
    for source in [
        "r'、、、、'",
        "'''、、、、'''",
        "r'''、、、、'''",
        "rf'、、{x}、、'",
        "f'''{x}、、'''",
    ] {
        let _ = parse_expr(source);
    }
}

#[test]
fn conversion_flag_allows_trailing_whitespace() {
    // `test_fstring.test_conversions` accepts whitespace after a conversion:
    // CPython tokenizes the conversion as a NAME token, so the spaces are
    // skipped before the format spec or the closing brace.
    let expr = parse_expr("f\"{3!s  }\"");
    let value = single_formatted_value(&expr);
    assert_eq!(value.conversion, ast::ConversionFlag::Str);
    assert!(value.format_spec.is_none());
    assert!(matches!(value.value.as_ref(), Expr::Constant(_)));

    let expr = parse_expr("f'{1.25!s  :10.10}'");
    let value = single_formatted_value(&expr);
    assert_eq!(value.conversion, ast::ConversionFlag::Str);
    assert!(value.format_spec.is_some());
}

#[test]
fn conversion_flag_is_an_identifier_token() {
    // `f'{3!ss}'` reports the whole identifier, exactly like CPython's
    // `_PyPegen_check_fstring_conversion`.
    let err = Expr::parse("f'{3!ss}'", "<test>").expect_err("`!ss` is not a conversion");
    let message = err.to_string();
    assert!(
        message.contains("invalid conversion character 'ss': expected 's', 'r', or 'a'"),
        "unexpected error: {message}"
    );

    // A conversion that is not adjacent to its `!` is a distinct error.
    let err = Expr::parse("f'{3! s}'", "<test>").expect_err("`! s` is not a conversion");
    let message = err.to_string();
    assert!(
        message.contains("conversion type must come right after the exclamation mark"),
        "unexpected error: {message}"
    );

    // `!}` has no conversion character at all.
    let err = Expr::parse("f'{3!}'", "<test>").expect_err("`!}` is missing a conversion");
    let message = err.to_string();
    assert!(
        message.contains("missing conversion character"),
        "unexpected error: {message}"
    );
}

#[test]
fn debug_expression_preserves_tab_whitespace() {
    // `f'{1 =\t}'` is valid: whitespace after the debug `=` is preserved in
    // the reconstructed source text, so the parser must not reject a tab or
    // newline there (test_fstring's commented-out tab cases rely on this).
    let expr = parse_expr("f'''{1 =\t}'''");
    let Expr::JoinedStr(joined) = &expr else {
        panic!("expected JoinedStr, got {expr:?}");
    };
    assert_eq!(
        joined.values.len(),
        2,
        "expected debug source text: {joined:?}"
    );
    assert!(
        joined.values.iter().any(|value| matches!(
            value,
            Expr::Constant(constant)
                if matches!(&constant.value, ast::Constant::Str(text) if text.as_str() == "1 =\t")
        )),
        "expected the tab to be part of the debug text: {joined:?}"
    );
}

/// CPython-compatible f-string diagnostics (test_fstring's error cases).
#[test]
fn cpython_fstring_diagnostics() {
    let cases: &[(&str, &str)] = &[
        // Delimiter balance inside replacement fields.
        (r"f'{)'", "f-string: unmatched ')'"),
        (r"f'{)#}'", "f-string: unmatched ')'"),
        (r"f'{]}'", "f-string: unmatched ']'"),
        (
            r"f'{(}'",
            "closing parenthesis '}' does not match opening parenthesis '('",
        ),
        (
            r"f'{a[4)}'",
            "closing parenthesis ')' does not match opening parenthesis '['",
        ),
        (
            r"f'{a(4]}'",
            "closing parenthesis ']' does not match opening parenthesis '('",
        ),
        (
            r"f'{a[4}'",
            "closing parenthesis '}' does not match opening parenthesis '['",
        ),
        // Unterminated replacement fields and format specs.
        (r"f'{x'", "f-string: expecting '}'"),
        (r"f'{1!s'", "f-string: expecting '}'"),
        (r"f'{1:'", "f-string: expecting '}', or format specs"),
        (r"f'{3!s:'", "f-string: expecting '}', or format specs"),
        (r"f'''{1:'''", "f-string: expecting '}', or format specs"),
        // Malformed replacement-field expressions.
        (r"f'{1;'", "f-string: expecting '=', or '!', or ':', or '}'"),
        (
            r"f'{1;}'",
            "f-string: expecting '=', or '!', or ':', or '}'",
        ),
        (
            r"f'{a $ b}'",
            "f-string: expecting '=', or '!', or ':', or '}'",
        ),
        (
            r"f'{;'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (
            r"f'{,}'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (
            r"f'{.}'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (
            r"f'{3:{{>10}'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (
            r"f'{lambda x:x}'",
            "f-string: lambda expressions are not allowed without parentheses",
        ),
        (
            r"f'{1, lambda:x}'",
            "f-string: lambda expressions are not allowed without parentheses",
        ),
        (
            r"f'{+ lambda:None}'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (r"f'{*a}'", "can't use starred expression here"),
        (
            r"f'{**a}'",
            r"f-string: expecting a valid expression after '{'",
        ),
        (
            r"f'{\}'",
            "unexpected character after line continuation character",
        ),
        // An earlier field does not change the later one's diagnostic.
        (
            r"f'{1=}{1;'",
            "f-string: expecting '=', or '!', or ':', or '}'",
        ),
        (
            r"f'{1=}{;'",
            r"f-string: expecting a valid expression after '{'",
        ),
        // Literal and format-spec diagnostics.
        (
            "f'{1:d\n}'",
            "newlines are not allowed in format specifiers",
        ),
        (r"f'{{}'", "f-string: single '}' is not allowed"),
        (r"f'{3:}}>10}'", "f-string: single '}' is not allowed"),
        ("f'''{\u{a0}}'''", "invalid non-printable character U+00A0"),
        (r"f'\N'", "malformed \\N character escape"),
        (r"f'\N{'", "malformed \\N character escape"),
        (r"f'\N{NOT A NAME}'", "unknown Unicode character name"),
    ];
    for (source, expected) in cases {
        let Err(error) = Expr::parse(source, "<test>") else {
            panic!("expected {source:?} to be rejected");
        };
        let message = error.to_string();
        assert!(
            message.contains(expected),
            "expected {expected:?} for {source:?}, got {message:?}"
        );
    }
}

/// PEP 701 quote reuse must keep working: the closing quote of a nested string
/// is only the enclosing literal's delimiter when the nested literal cannot be
/// terminated.
#[test]
fn nested_string_may_reuse_enclosing_quote() {
    for source in [
        r"f'{'a'}'",
        r"f'{'a'+'b'}'",
        r"f'''{'''x'''}'''",
        r"f'{f'{1}'}'",
    ] {
        let _ = parse_expr(source);
    }
}

/// Format-spec literal text is escape-decoded for non-raw f-strings and kept
/// verbatim for raw ones (test_fstring.test_raw_fstring_format_spec and
/// test_custom_format_specifier).
#[test]
fn format_spec_text_decodes_escapes_unless_raw() {
    fn spec_constant(source: &str) -> String {
        let expr = parse_expr(source);
        let Expr::JoinedStr(joined) = expr else {
            panic!("expected JoinedStr for {source:?}");
        };
        let value = joined
            .values
            .iter()
            .find_map(|value| match value {
                Expr::FormattedValue(value) => Some(value),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no interpolation in {source:?}"));
        let Expr::JoinedStr(spec) = value
            .format_spec
            .as_ref()
            .unwrap_or_else(|| panic!("no format spec in {source:?}"))
            .as_ref()
        else {
            panic!("expected JoinedStr format spec in {source:?}");
        };
        match spec.values.first() {
            Some(Expr::Constant(constant)) => match &constant.value {
                ast::Constant::Str(text) => text.clone(),
                other => panic!("unexpected constant {other:?} in {source:?}"),
            },
            other => panic!("unexpected format spec value {other:?} in {source:?}"),
        }
    }

    assert_eq!(spec_constant(r"f'{x:\n}'"), "\n");
    assert_eq!(spec_constant(r"f'{x:\x41}'"), "A");
    assert_eq!(spec_constant(r"rf'{x:\n}'"), "\\n");
}

//! CPython-compatible parser diagnostics outside f-strings.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use hydro_python_parser::ast::Expr;
use hydro_python_parser::Parse;

fn error(source: &str) -> String {
    Expr::parse(source, "<test>")
        .expect_err(&format!("expected {source:?} to be rejected"))
        .to_string()
}

/// CPython distinguishes a positional argument after a keyword argument from
/// one after `**kwargs` unpacking (test_syntax.test_kwargs_last2).
#[test]
fn positional_argument_after_keyword_unpacking() {
    assert!(
        error("int(**{'base': 10}, '2')")
            .contains("positional argument follows keyword argument unpacking"),
        "unexpected message: {}",
        error("int(**{'base': 10}, '2')")
    );
    assert!(error("int(base=10, '2')").contains("positional argument follows keyword argument"));
    assert!(error("int(**{'base': 10}, *['2'])")
        .contains("iterable argument unpacking follows keyword argument unpacking"));
}

/// CPython reports an invalid prefix run as `prefixes are incompatible`
/// instead of a name followed by a string (test_fstring.test_invalid_string_prefixes).
#[test]
fn incompatible_string_prefixes() {
    for source in ["fu''", "uf''", "ufr''", "fur''", "FUR''", "fb''", "bf''"] {
        let message = error(source);
        assert!(
            message.contains("prefixes are incompatible"),
            "{source:?}: {message}"
        );
    }
    // A repeated letter is not a prefix at all: CPython reports invalid syntax.
    assert!(!error("rr''").contains("prefixes are incompatible"));
    // Valid prefixes keep working.
    for source in ["rf''", "fr''", "rb''", "br''", "rt''", "tr''", "u''"] {
        Expr::parse(source, "<test>")
            .unwrap_or_else(|error| panic!("{source:?} should parse: {error}"));
    }
}

/// An f-string or plain literal cannot be implicitly concatenated with a bytes
/// literal (test_fstring.test_compile_time_concat_errors).
#[test]
fn bytes_literals_do_not_concatenate_with_text() {
    for source in ["f'' b''", "b'' f''", "'x' b'y'", "b'y' 'x'"] {
        let message = error(source);
        assert!(
            message.contains("cannot mix bytes and nonbytes literals"),
            "{source:?}: {message}"
        );
    }
    Expr::parse("b'a' b'b'", "<test>").expect("bytes concatenate together");
    Expr::parse("f'' 'x'", "<test>").expect("f-strings concatenate with text");
}

/// The mixed-literal error must consume the literal it rejects. Returning it
/// before the token was scanned left the lexer at the same offset, so the
/// iterator yielded the same error forever (`b'x'''` allocated without bound).
#[test]
fn mixed_literal_error_makes_progress() {
    for source in ["b'x'''", "b'' 'x'''"] {
        let message = error(source);
        assert!(
            message.contains("cannot mix bytes and nonbytes literals"),
            "{source:?}: {message}"
        );
        let tokens =
            hydro_python_parser::lexer::lex(source, hydro_python_parser::Mode::Module).count();
        assert!(tokens < 16, "{source:?} lexed into {tokens} tokens");
    }
    // A malformed second literal keeps its own tokenizer diagnostic instead of
    // the mixed-literal error: the scan runs before the mix is reported.
    assert!(error("b'' 'abc").contains("unterminated string literal"));
    assert!(!error("b'x' '''").contains("cannot mix bytes and nonbytes literals"));
}

/// PEP 696 type-parameter defaults are cut out of the token stream; the
/// parameter list must parse even when the default contains brackets or a
/// comprehension (test_coroutines' async-comprehension scope cases).
#[test]
fn type_parameter_defaults_parse() {
    for source in [
        "def f[T = int](): pass",
        "def f[T: int = int, **P = int, *Ts = int](): pass",
        "def f[T = [await x for x in y]](): pass",
        "class C[T = list[dict[str, int]]]: pass",
        "type A[T = [T for T in [T]]] = list[T]",
    ] {
        let _: hydro_python_parser::template::ParsedModule =
            hydro_python_parser::parse_module_with_templates(source, "<test>")
                .unwrap_or_else(|error| panic!("failed to parse {source:?}: {error}"));
    }
}

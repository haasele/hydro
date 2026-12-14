//! Hydro-native `run` syntax (`docs/HYDRO_SEMANTICS.md`, HS2).
//!
//! `run` is a contextual keyword only in `SemanticsMode::HydroNative`. The
//! default Python-compatible parser is untouched, so `run` stays an ordinary
//! identifier there. In Hydro mode the lexer token for `run` is rewritten with
//! the **same byte span**, so every downstream diagnostic points at the
//! original source:
//!
//! * `run ns.path.fn(args...)` becomes an `await` token. The AST therefore
//!   contains an `ast::ExprAwait` whose start offset marks the run
//!   expression. Lowering replaces it with the statically resolved composable
//!   call (see `composables`), so no new IR node is needed.
//! * `run name(): body` becomes a `def` token. The token is the same width
//!   (`run ` / `def `), so the rewritten function definition has the original
//!   name, body and line positions. A call statement is inserted after the
//!   definition by `crate::composables::inject_run_calls`.
//!
//! The grammar choice is deliberately conservative: `run` must be followed by
//! a call expression or by `name():`. Any other use of `run` is reported as a
//! keyword misuse instead of being silently reinterpreted.

use std::collections::HashSet;

use rustpython_parser::template::resolve_module;
use rustpython_parser::text_size::{TextRange, TextSize};
use rustpython_parser::{lexer, type_params, Mode, TemplateString, Tok};

use crate::diag::{self, codes, Diagnostic};

/// Byte offsets produced by the contextual-keyword rewrite.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSyntax {
    /// Start offsets of `run <composable>(...)` expressions.
    pub expr_offsets: HashSet<usize>,
    /// Start offsets of `run name(): ...` definitions.
    pub def_offsets: HashSet<usize>,
}

/// Parsed module, template side table and the recorded `run` markers.
pub(crate) type HydroParsed = (
    rustpython_parser::ast::ModModule,
    Vec<TemplateString>,
    RunSyntax,
);

/// Parse a Hydro-native module, applying the contextual `run` rewrite first.
///
/// A lexical error is handed to the ordinary parser so the user sees the same
/// CPython-style syntax diagnostic as in the default mode.
pub(crate) fn parse_hydro_module(
    source: &str,
    filename: &str,
) -> Result<HydroParsed, Vec<Diagnostic>> {
    let tokens: Vec<lexer::LexResult> =
        lexer::lex_starts_at(source, Mode::Module, TextSize::default()).collect();
    if tokens.iter().any(|token| token.is_err()) {
        let (module, templates) = crate::parse_module(source, filename)?;
        return Ok((module, templates, RunSyntax::default()));
    }

    let (mut tokens, _defaults) =
        type_params::rewrite_tokens(source, filename, TextSize::default(), tokens);
    let mut diagnostics = Vec::new();
    let syntax = rewrite_run_tokens(source, filename, &mut tokens, &mut diagnostics);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let module = match rustpython_parser::parse_tokens(tokens, Mode::Module, filename) {
        Ok(module) => module,
        Err(error) => return Err(vec![parse_error(source, filename, &error)]),
    };
    let mut parsed = resolve_module(source, module).map_err(|error| {
        let (line, col, end_col) = diag::syntax_span(source, u32::from(error.location) as usize);
        let message = rustpython_parser::ParseErrorType::Lexical(error.error).to_string();
        vec![Diagnostic::new(filename, line, col, message)
            .with_code(codes::SYNTAX)
            .with_span(end_col)
            .with_help("check the string literal near this position")]
    })?;
    let rustpython_parser::ast::Mod::Module(module) = parsed.module else {
        return Err(vec![Diagnostic::new(
            filename,
            1,
            1,
            "unsupported parser mode",
        )
        .with_code(codes::SYNTAX)]);
    };
    Ok((module, std::mem::take(&mut parsed.templates), syntax))
}

fn parse_error(source: &str, filename: &str, error: &rustpython_parser::ParseError) -> Diagnostic {
    let offset = u32::from(error.offset) as usize;
    let (line, col, end_col) = diag::syntax_span(source, offset);
    Diagnostic::new(
        filename,
        line,
        col,
        format!("invalid syntax: {}", error.error),
    )
    .with_code(codes::SYNTAX)
    .with_span(end_col)
    .with_help("check the Python syntax near this position")
}

/// Rewrites `run` tokens in place and records their byte offsets.
///
/// The token text changes, but every emitted token keeps the original token's
/// span. That is what makes the errors and source maps precise without a
/// position-adjustment pass.
#[allow(clippy::needless_range_loop)]
fn rewrite_run_tokens(
    source: &str,
    filename: &str,
    tokens: &mut [lexer::LexResult],
    diagnostics: &mut Vec<Diagnostic>,
) -> RunSyntax {
    let mut syntax = RunSyntax::default();
    for index in 0..tokens.len() {
        let is_run = matches!(&tokens[index], Ok((Tok::Name { name }, _)) if name == "run");
        if !is_run {
            continue;
        }
        let Ok((_, range)) = &tokens[index] else {
            continue;
        };
        let start = usize::from(range.start());
        let end = usize::from(range.end());

        if let Some(empty) = run_name_shape(tokens, index) {
            if !empty {
                diagnostics.push(
                    Diagnostic::new(
                        filename,
                        diag::line_col(source, start).0,
                        diag::line_col(source, start).1,
                        "`run name():` takes no parameters",
                    )
                    .with_code(codes::SYNTAX)
                    .with_span(diag::line_col(source, end).1)
                    .with_help(
                        "pass data through a composable (`run namespace.function(args...)`) instead",
                    ),
                );
                continue;
            }
            syntax.def_offsets.insert(start);
            tokens[index] = Ok((Tok::Def, *range));
            continue;
        }

        // `run` used as an identifier or in a position that cannot start an
        // expression: give a direct keyword diagnostic instead of a confusing
        // parser error for the rewritten `await`.
        if !starts_expression(tokens, index + 1) {
            diagnostics.push(
                Diagnostic::new(
                    filename,
                    diag::line_col(source, start).0,
                    diag::line_col(source, start).1,
                    "`run` is a keyword in Hydro semantics",
                )
                .with_code(codes::SYNTAX)
                .with_span(diag::line_col(source, end).1)
                .with_help(
                    "write `run composable(...)` or `run name():`; use a different identifier",
                ),
            );
            continue;
        }

        syntax.expr_offsets.insert(start);
        tokens[index] = Ok((Tok::Await, *range));
    }
    syntax
}

/// Recognizes `run name(...):` and reports whether the parameter list is empty.
///
/// Returns `None` when the token after `run` is not a single identifier with a
/// parameter list followed by a colon (a dotted composable call, for example).
fn run_name_shape(tokens: &[lexer::LexResult], index: usize) -> Option<bool> {
    if !matches!(tokens.get(index + 1), Some(Ok((Tok::Name { .. }, _)))) {
        return None;
    }
    if !matches!(tokens.get(index + 2), Some(Ok((Tok::Lpar, _)))) {
        return None;
    }
    let mut depth = 0usize;
    for (position, token) in tokens.iter().enumerate().skip(index + 2) {
        let Ok((token, _)) = token else {
            return None;
        };
        match token {
            Tok::Lpar | Tok::Lsqb | Tok::Lbrace => depth += 1,
            Tok::Rpar => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let empty = position == index + 3;
                    return matches!(tokens.get(position + 1), Some(Ok((Tok::Colon, _))))
                        .then_some(empty);
                }
            }
            Tok::Rsqb | Tok::Rbrace => {
                depth = depth.checked_sub(1)?;
            }
            _ => {}
        }
    }
    None
}

fn starts_expression(tokens: &[lexer::LexResult], index: usize) -> bool {
    match tokens.get(index) {
        Some(Ok((tok, _))) => matches!(
            tok,
            Tok::Name { .. }
                | Tok::Int { .. }
                | Tok::Float { .. }
                | Tok::Complex { .. }
                | Tok::String { .. }
                | Tok::Lpar
                | Tok::Lsqb
                | Tok::Lbrace
                | Tok::Minus
                | Tok::Plus
                | Tok::Tilde
                | Tok::Not
                | Tok::Await
                | Tok::Lambda
        ),
        _ => false,
    }
}

/// The source span covered by a token range (used by diagnostics).
pub(crate) fn range_span(source: &str, range: TextRange) -> (u32, u32, u32) {
    let (line, col) = diag::line_col(source, usize::from(range.start()));
    let (_, end_col) = diag::line_col(source, usize::from(range.end()));
    (line, col, end_col.max(col + 1))
}

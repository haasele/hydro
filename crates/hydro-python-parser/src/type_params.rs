//! PEP 696 type-parameter defaults and PEP 758 unparenthesized exception
//! lists.
//!
//! The vendored `rustpython-ast` 0.4.0 and the pre-generated LALR tables in
//! `python.rs` predate both PEPs: `ast::TypeParam` has no `default` field and
//! `except_block` accepts a single expression. The tables cannot be
//! regenerated in this repository (no `lalrpop` generator is available), so
//! the two syntax extensions are applied as a token-stream rewrite in front of
//! the parser — the same tagged side-table approach the PEP 750 template
//! strings use:
//!
//! * A type-parameter default (`[T = int]`, `[T: int = int]`, `[*Ts = int]`,
//!   `[**P = int]`) is cut out of the stream; the parser then sees the PEP 695
//!   spelling it already understands, and the default expression is re-parsed
//!   from the original source into [`TypeParamDefaults`], keyed by the start
//!   offset of the parameter — exactly `ast::TypeParam::range().start()` for
//!   all three parameter kinds.
//! * `except A, B, C:` and `except* A, B:` get a synthetic `(`/`)` around the
//!   comma list; the grammar already parses that as a tuple, which is precisely
//!   the AST CPython builds for the parenthesised spelling.
//!
//! Both rewrites only remove tokens the grammar cannot accept, or add the
//! tokens the grammar would have produced for the equivalent explicit
//! spelling, so every diagnostic for genuinely unsupported syntax is
//! preserved: a default that does not parse is left in the stream and still
//! fails at the `=`, and `except A, B as e:` (which CPython rejects) is left
//! untouched.

use crate::ast::{self, Ranged};
use crate::lexer::LexResult;
use crate::parser::Parse;
use crate::text_size::{TextRange, TextSize};
use crate::token::Tok;

/// Type-parameter defaults of one module, keyed by the start offset of the
/// parameter that declares them.
///
/// `ast::TypeParam` carries no `default` field in `rustpython-ast` 0.4.0, so
/// the default expression lives here. Look it up with [`Self::for_param`] or
/// [`Self::get`]; both use the AST range, which survives the rewrite because
/// the removed tokens only ever follow the parameter header.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TypeParamDefaults {
    entries: Vec<(TextSize, ast::Expr)>,
}

impl TypeParamDefaults {
    /// Default declared by the type parameter that starts at `param_start`.
    pub fn get(&self, param_start: TextSize) -> Option<&ast::Expr> {
        self.entries
            .iter()
            .find(|(start, _)| *start == param_start)
            .map(|(_, default)| default)
    }

    /// Default declared by `param`, if any.
    pub fn for_param(&self, param: &ast::TypeParam) -> Option<&ast::Expr> {
        self.get(param.range().start())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (TextSize, &ast::Expr)> {
        self.entries.iter().map(|(start, expr)| (*start, expr))
    }

    fn insert(&mut self, start: TextSize, default: ast::Expr) {
        self.entries.push((start, default));
    }
}

/// Rewrite `tokens` into the subset of Python 3.14 syntax the vendored parser
/// understands.
///
/// Returns the rewritten stream plus the PEP 696 defaults that had to be cut
/// out of it. `source` must be the text the tokens were lexed from: defaults
/// are re-parsed from it so their spans stay meaningful.
pub fn rewrite_tokens(
    source: &str,
    source_path: &str,
    offset: TextSize,
    tokens: Vec<LexResult>,
) -> (Vec<LexResult>, TypeParamDefaults) {
    let mut defaults = TypeParamDefaults::default();
    let stripped = strip_type_param_defaults(
        source,
        source_path,
        offset,
        Slots::new(tokens),
        &mut defaults,
    );
    let rewritten = parenthesize_except_lists(stripped);
    (rewritten.into_tokens(), defaults)
}

/// A token vector whose elements can be inspected by index and moved out once.
///
/// `LexResult` is not `Clone`, so the rewrite pass takes each emitted token out
/// of its slot; lookahead only ever borrows.
struct Slots {
    tokens: Vec<Option<LexResult>>,
}

impl Slots {
    fn new(tokens: Vec<LexResult>) -> Self {
        Self {
            tokens: tokens.into_iter().map(Some).collect(),
        }
    }

    fn from_parts(parts: Vec<LexResult>) -> Self {
        Self::new(parts)
    }

    fn into_tokens(self) -> Vec<LexResult> {
        self.tokens.into_iter().flatten().collect()
    }

    fn len(&self) -> usize {
        self.tokens.len()
    }

    fn get(&self, index: usize) -> Option<&LexResult> {
        self.tokens.get(index).and_then(|slot| slot.as_ref())
    }

    fn tok(&self, index: usize) -> Option<&Tok> {
        match self.get(index) {
            Some(Ok((tok, _))) => Some(tok),
            _ => None,
        }
    }

    fn range(&self, index: usize) -> Option<TextRange> {
        match self.get(index) {
            Some(Ok((_, range))) => Some(*range),
            _ => None,
        }
    }

    fn start(&self, index: usize) -> Option<TextSize> {
        self.range(index).map(|range| range.start())
    }

    fn take(&mut self, index: usize) -> Option<LexResult> {
        self.tokens.get_mut(index).and_then(|slot| slot.take())
    }
}

fn is_open(tok: &Tok) -> bool {
    matches!(tok, Tok::Lpar | Tok::Lsqb | Tok::Lbrace)
}

fn is_close(tok: &Tok) -> bool {
    matches!(tok, Tok::Rpar | Tok::Rsqb | Tok::Rbrace)
}

/// True when `index` is the `[` that opens a PEP 695 type-parameter list,
/// i.e. it directly follows the name of a `def`, `class` or `type` statement.
///
/// The preceding tokens are looked up in `out`, the tokens already emitted:
<<<<<<< HEAD
/// earlier iterations take their tokens out of `slots`, so the `def` /
=======
/// earlier loop iterations take their tokens out of `slots`, so the `def` /
>>>>>>> main
/// `class` / `type` keyword and the statement name are no longer there when
/// the bracket is classified. Error tokens carry no `Tok` and are skipped.
fn opens_type_param_list(slots: &Slots, out: &[LexResult], index: usize) -> bool {
    if !matches!(slots.tok(index), Some(Tok::Lsqb)) {
        return false;
    }
    let mut preceding = out.iter().rev().filter_map(|token| match token {
        Ok((tok, _)) => Some(tok),
        Err(_) => None,
    });
    let name = matches!(
        preceding.next(),
        Some(Tok::Name { .. } | Tok::Type | Tok::Match | Tok::Case)
    );
    let keyword = matches!(preceding.next(), Some(Tok::Def | Tok::Class | Tok::Type));
    name && keyword
}

/// Cut every `= <default>` out of the type-parameter lists in `slots`.
fn strip_type_param_defaults(
    source: &str,
    source_path: &str,
    offset: TextSize,
    mut slots: Slots,
    defaults: &mut TypeParamDefaults,
) -> Slots {
    let mut out: Vec<LexResult> = Vec::with_capacity(slots.len());
    let mut index = 0;
    while index < slots.len() {
        if !opens_type_param_list(&slots, &out, index) {
            if let Some(token) = slots.take(index) {
                out.push(token);
            }
            index += 1;
            continue;
        }

        // `index` is the opening bracket: emit it and walk the parameter list.
        if let Some(token) = slots.take(index) {
            out.push(token);
        }
        index += 1;

        let Some(close) = matching_close(&slots, index) else {
            // Unbalanced brackets: leave the remainder untouched so the parser
            // reports the real problem.
            while index < slots.len() {
                if let Some(token) = slots.take(index) {
                    out.push(token);
                }
                index += 1;
            }
            break;
        };

        let depth = token_depths(&slots, index, close);
        let mut segment_start = index;
        let mut cursor = index;
        while cursor <= close {
            let at_separator = cursor < close
                && depth[cursor] == 1
                && matches!(slots.tok(cursor), Some(Tok::Comma));
            if at_separator || cursor == close {
                emit_type_param(
                    source,
                    source_path,
                    offset,
                    &mut slots,
                    segment_start,
                    cursor,
                    &depth,
                    &mut out,
                    defaults,
                );
                if at_separator {
                    if let Some(token) = slots.take(cursor) {
                        out.push(token);
                    }
                }
                segment_start = cursor + 1;
            }
            cursor += 1;
        }

        // Emit the closing bracket (it was not consumed above: `cursor == close`
        // ends the loop without taking it).
        if let Some(token) = slots.take(close) {
            out.push(token);
        }
        index = close + 1;
    }
    Slots::from_parts(out)
}

/// Index of the bracket that closes the list opened just before `start`.
fn matching_close(slots: &Slots, start: usize) -> Option<usize> {
    let mut nesting = 1usize;
    let mut index = start;
    while index < slots.len() {
        match slots.tok(index) {
            Some(tok) if is_open(tok) => nesting += 1,
            Some(tok) if is_close(tok) => {
                nesting -= 1;
                if nesting == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Bracket depth of every token in `start..=close`, where the list's contents
/// are depth 1, nested brackets are deeper, and the list's closing bracket is
/// depth 0.
///
/// `start` is the first token after the opening bracket, so that bracket is
/// not part of the range: the contents begin one level into the list.
fn token_depths(slots: &Slots, start: usize, close: usize) -> Vec<i32> {
    let mut depth = vec![0i32; close + 1];
    let mut level = 1i32;
    #[allow(clippy::needless_range_loop)] // index into both `depth` and `slots`
    for index in start..=close {
        if matches!(slots.tok(index), Some(tok) if is_close(tok)) {
            level -= 1;
        }
        depth[index] = level;
        if matches!(slots.tok(index), Some(tok) if is_open(tok)) {
            level += 1;
        }
    }
    depth
}

/// Emit one type parameter `start..end`, recording its default if it has one.
#[allow(clippy::too_many_arguments)]
fn emit_type_param(
    source: &str,
    source_path: &str,
    offset: TextSize,
    slots: &mut Slots,
    start: usize,
    end: usize,
    depth: &[i32],
    out: &mut Vec<LexResult>,
    defaults: &mut TypeParamDefaults,
) {
    let param_start = slots.start(start);
    let mut equals = None;
    #[allow(clippy::needless_range_loop)] // index into both `depth` and `slots`
    for index in start..end {
        if depth[index] == 1 && matches!(slots.tok(index), Some(Tok::Equal)) {
            equals = Some(index);
            break;
        }
    }

    // A default needs an expression after the `=`; anything else is a genuine
    // syntax error and is left for the parser to report.
    let default = equals
        .filter(|equals| *equals + 1 < end)
        .and_then(|equals| {
            let range_start = slots.start(equals + 1)?;
            let range_end = slots.range(end - 1)?.end();
            let slice_start = usize::from(range_start.checked_sub(offset)?);
            let slice_end = usize::from(range_end.checked_sub(offset)?);
            let slice = source.get(slice_start..slice_end)?;
            ast::Expr::parse_starts_at(slice, source_path, range_start)
                .ok()
                .map(|expr| (equals, expr))
        });

    let Some((equals, expr)) = default else {
        for index in start..end {
            if let Some(token) = slots.take(index) {
                out.push(token);
            }
        }
        return;
    };

    // Emit the parameter header (`T`, `T: bound`, `*Ts`, `**P`) without the
    // `= default` tail.
    for index in start..equals {
        if let Some(token) = slots.take(index) {
            out.push(token);
        }
    }
    // The key is the parameter start, which is the start of its AST range for
    // all three parameter kinds.
    if let Some(param_start) = param_start {
        defaults.insert(param_start, expr);
    }
    for index in equals..end {
        slots.take(index);
    }
}

/// Wrap an unparenthesized `except` exception list in synthetic parentheses.
///
/// `except A, B:` is PEP 758 syntax; wrapping it yields the tuple AST CPython
/// builds. Clauses that already have one expression, that are bare
/// (`except:`), and the CPython-invalid `except A, B as e:` are left alone.
fn parenthesize_except_lists(mut slots: Slots) -> Slots {
    let mut out: Vec<LexResult> = Vec::with_capacity(slots.len());
    let mut index = 0;
    while index < slots.len() {
        if !matches!(slots.tok(index), Some(Tok::Except)) {
            if let Some(token) = slots.take(index) {
                out.push(token);
            }
            index += 1;
            continue;
        }

        // `except` and the optional `*` of an `except*` clause are emitted
        // first; the exception list starts after them.
        let mut list_start = index + 1;
        if let Some(token) = slots.take(index) {
            out.push(token);
        }
        if matches!(slots.tok(list_start), Some(Tok::Star)) {
            if let Some(token) = slots.take(list_start) {
                out.push(token);
            }
            list_start += 1;
        }

        if matches!(slots.tok(list_start), Some(Tok::Colon) | None) {
            index = list_start;
            continue;
        }

        let Some(clause) = scan_except_clause(&slots, list_start) else {
            index = list_start;
            continue;
        };
        if !clause.comma_list || clause.has_as {
            index = list_start;
            continue;
        }

        let Some(open_start) = slots.start(list_start) else {
            index = list_start;
            continue;
        };
        let Some(close_start) = slots.start(clause.colon) else {
            index = list_start;
            continue;
        };
        out.push(Ok((Tok::Lpar, TextRange::empty(open_start))));
        for inner in list_start..clause.colon {
            if let Some(token) = slots.take(inner) {
                out.push(token);
            }
        }
        out.push(Ok((Tok::Rpar, TextRange::empty(close_start))));
        index = clause.colon;
    }
    Slots::from_parts(out)
}

struct ExceptClause {
    /// Index of the `:` that terminates the clause header.
    colon: usize,
    /// The type list has a top-level comma followed by an expression.
    comma_list: bool,
    /// The clause binds with `as`, which forbids an unparenthesized list.
    has_as: bool,
}

fn scan_except_clause(slots: &Slots, start: usize) -> Option<ExceptClause> {
    let mut nesting = 0i32;
    let mut comma_list = false;
    let mut has_as = false;
    let mut index = start;
    while index < slots.len() {
        let tok = slots.tok(index)?;
        match tok {
            tok if is_open(tok) => nesting += 1,
            tok if is_close(tok) => nesting -= 1,
            Tok::Colon if nesting == 0 => {
                return Some(ExceptClause {
                    colon: index,
                    comma_list,
                    has_as,
                })
            }
            Tok::As if nesting == 0 => has_as = true,
            Tok::Comma if nesting == 0 => {
                // A comma only makes this an expression list when another
                // expression follows it; `except A,:` stays a syntax error.
                match slots.tok(index + 1) {
                    Some(Tok::Colon | Tok::As) | None => {}
                    Some(_) => comma_list = true,
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Parse;

    const PATH: &str = "<test>";

    fn parse(source: &str) -> crate::template::ParsedModule {
        crate::parse_module_with_templates(source, PATH)
            .unwrap_or_else(|error| panic!("failed to parse {source:?}: {error}"))
    }

    fn body(module: &ast::Mod) -> &[ast::Stmt] {
        match module {
            ast::Mod::Module(module) => &module.body,
            other => panic!("expected a module, got {other:?}"),
        }
    }

    fn type_params(stmt: &ast::Stmt) -> &[ast::TypeParam] {
        match stmt {
            ast::Stmt::FunctionDef(node) => &node.type_params,
            ast::Stmt::AsyncFunctionDef(node) => &node.type_params,
            ast::Stmt::ClassDef(node) => &node.type_params,
            ast::Stmt::TypeAlias(node) => &node.type_params,
            other => panic!("statement has no type parameters: {other:?}"),
        }
    }

    fn name(expr: &ast::Expr) -> &str {
        match expr {
            ast::Expr::Name(node) => node.id.as_str(),
            other => panic!("expected a name, got {other:?}"),
        }
    }

    fn default_slice<'a>(
        source: &'a str,
        defaults: &TypeParamDefaults,
        param: &ast::TypeParam,
    ) -> &'a str {
        let default = defaults
            .for_param(param)
            .unwrap_or_else(|| panic!("no default recorded for {param:?}"));
        &source[usize::from(default.range().start())..usize::from(default.range().end())]
    }

    #[test]
    fn def_default() {
        let source = "def f[T = int](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 1);
        assert_eq!(parsed.type_param_defaults.len(), 1);
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[0]).unwrap()),
            "int"
        );
        // The key is exactly the start of the parameter's AST range.
        assert_eq!(
            parsed.type_param_defaults.iter().next().unwrap().0,
            params[0].range().start()
        );
        assert_eq!(
            default_slice(source, &parsed.type_param_defaults, &params[0]),
            "int"
        );
    }

    #[test]
    fn class_default() {
        let source = "class C[T = int]: pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 1);
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[0]).unwrap()),
            "int"
        );
    }

    #[test]
    fn type_alias_default() {
        let source = "type A[T = int] = list[T]";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 1);
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[0]).unwrap()),
            "int"
        );
    }

    #[test]
    fn bound_and_default() {
        let source = "def f[T: int = str](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        let ast::TypeParam::TypeVar(type_var) = &params[0] else {
            panic!("expected a TypeVar, got {:?}", params[0]);
        };
        assert_eq!(name(type_var.bound.as_deref().unwrap()), "int");
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[0]).unwrap()),
            "str"
        );
    }

    #[test]
    fn parenthesised_bound_and_default() {
        let source = "def f[T: (int, str) = int](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert!(matches!(
            &params[0],
            ast::TypeParam::TypeVar(ast::TypeParamTypeVar { bound: Some(_), .. })
        ));
        assert_eq!(
            default_slice(source, &parsed.type_param_defaults, &params[0]),
            "int"
        );
    }

    #[test]
    fn variadic_defaults() {
        let source = "def f[T: int = int, **P = int, *Ts = int](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 3);
        assert!(matches!(
            &params[0],
            ast::TypeParam::TypeVar(ast::TypeParamTypeVar { bound: Some(_), .. })
        ));
        assert!(matches!(&params[1], ast::TypeParam::ParamSpec(_)));
        assert!(matches!(&params[2], ast::TypeParam::TypeVarTuple(_)));
        let names: Vec<_> = parsed
            .type_param_defaults
            .iter()
            .map(|(_, expr)| name(expr))
            .collect();
        assert_eq!(names, ["int", "int", "int"]);
        for param in params {
            assert!(parsed.type_param_defaults.for_param(param).is_some());
        }
    }

    #[test]
    fn only_later_parameters_have_defaults() {
        let source = "class C[T, U = int, V = str]: pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 3);
        assert!(parsed.type_param_defaults.for_param(&params[0]).is_none());
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[1]).unwrap()),
            "int"
        );
        assert_eq!(
            name(parsed.type_param_defaults.for_param(&params[2]).unwrap()),
            "str"
        );
        // Defaults are recorded in declaration order.
        let entries: Vec<_> = parsed.type_param_defaults.iter().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, params[1].range().start());
        assert_eq!(entries[1].0, params[2].range().start());
    }

    #[test]
    fn nested_brackets_in_default() {
        let source = "def f[T = list[dict[str, int]], U = tuple[int, ...]](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 2);
        assert!(matches!(
            parsed.type_param_defaults.for_param(&params[0]),
            Some(ast::Expr::Subscript(_))
        ));
        assert_eq!(
            default_slice(source, &parsed.type_param_defaults, &params[0]),
            "list[dict[str, int]]"
        );
        assert_eq!(
            default_slice(source, &parsed.type_param_defaults, &params[1]),
            "tuple[int, ...]"
        );
    }

    #[test]
    fn comprehension_default() {
        let source = "def f[T = [T for T in [T]]](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(
            default_slice(source, &parsed.type_param_defaults, &params[0]),
            "[T for T in [T]]"
        );
        assert!(matches!(
            parsed.type_param_defaults.for_param(&params[0]),
            Some(ast::Expr::ListComp(_))
        ));
    }

    #[test]
    fn no_defaults_is_empty() {
        let source = "def f[T, *Ts, **P](): pass";
        let parsed = parse(source);
        let params = type_params(&body(&parsed.module)[0]);
        assert_eq!(params.len(), 3);
        assert!(parsed.type_param_defaults.is_empty());
        assert_eq!(parsed.type_param_defaults.len(), 0);
        assert!(params
            .iter()
            .all(|param| parsed.type_param_defaults.for_param(param).is_none()));
    }

    #[test]
    fn malformed_default_is_a_syntax_error() {
        for source in [
            "def f[T = ](): pass",
            "class C[T = ]: pass",
            "def f[T = int = str](): pass",
        ] {
            assert!(
                crate::parse_module_with_templates(source, PATH).is_err(),
                "expected a syntax error for {source:?}"
            );
        }
    }

    #[test]
    fn raw_parser_still_rejects_defaults() {
        // `ast::Suite::parse` feeds the lexer straight to the vendored
        // grammar; the PEP 696 rewrite only applies to `parse`/`parse_starts_at`
        // and `parse_module_with_templates`.
        assert!(ast::Suite::parse("def f[T = int](): pass", PATH).is_err());
    }
}

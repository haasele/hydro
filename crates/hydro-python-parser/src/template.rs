//! PEP 750 template-string representation and placeholder protocol.
//!
//! `rustpython-ast` 0.4.0 has no `TemplateStr` expression variant, and adding
//! one would mean patching a large amount of generated AST code (fold, visit,
//! unparse, located helpers, ...). Instead the parser keeps the existing
//! RustPython AST and represents a template-string literal as a reserved
//! [`Expr::Name`] placeholder:
//!
//! ```text
//! <hydro-tstring:START:END>
//! ```
//!
//! where `START`/`END` are the byte offsets of the whole literal group. Such a
//! name can never be produced by real Python source, so it cannot collide with
//! user code. The full structure of every template literal is returned in
//! [`ParsedModule::templates`]; resolve a placeholder with
//! [`ParsedModule::template_for_expr`] or [`ParsedModule::template_for_range`].
//!
//! This is an explicit, tagged protocol rather than a fake compatibility
//! shim: consumers that do not understand template strings cannot silently
//! treat them as some other expression with different semantics; they will see
//! a name that exists only in this protocol and can reject it with a clear
//! message.

use crate::ast;
use crate::lexer::{LexicalError, LexicalErrorType};
use crate::string::FStringErrorType;
use crate::text_size::{TextRange, TextSize};
use crate::token::Tok;

use ast::fold::Fold;

/// Prefix of the reserved placeholder identifier.
pub const TEMPLATE_PLACEHOLDER_PREFIX: &str = "<hydro-tstring:";
/// Suffix of the reserved placeholder identifier.
pub const TEMPLATE_PLACEHOLDER_SUFFIX: &str = ">";

/// Maximum nesting of template literals inside interpolation expressions.
/// This mirrors the f-string guard used by the scanner.
pub const MAX_TEMPLATE_NESTING: u32 = 150;

/// Errors specific to template-string syntax that the f-string error type does
/// not cover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateErrorType {
    /// A template string literal was implicitly concatenated with a
    /// non-template literal. PEP 750 forbids combining `Template` and `str`.
    MixedConcatenation,
    /// Only string literals may appear in a literal concatenation group.
    UnexpectedToken,
    /// A replacement-field syntax error with CPython's exact wording.
    Message(String),
    /// Unterminated triple-quoted t-string literal (detected at end of input).
    UnterminatedTripleQuoted,
}

impl std::fmt::Display for TemplateErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MixedConcatenation => {
                f.write_str("cannot mix t-string literals with string or bytes literals")
            }
            Self::UnexpectedToken => {
                f.write_str("unexpected token in template string literal group")
            }
            Self::Message(message) => f.write_str(message),
            Self::UnterminatedTripleQuoted => {
                f.write_str("unterminated triple-quoted t-string literal")
            }
        }
    }
}

/// A literal (non-interpolated) part of a template string.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateConstant {
    /// Decoded contents, exactly like the corresponding part of an f-string.
    pub value: String,
    /// Source range of the literal part (including prefix/quotes for the
    /// surrounding literal; individual parts cover their own text).
    pub range: TextRange,
}

/// One `{...}` interpolation inside a template string.
///
/// The shape mirrors CPython 3.14's `string.templatelib.Interpolation`:
/// `value`, `expression`, `conversion` and `format_spec`.
#[derive(Clone, Debug, PartialEq)]
pub struct Interpolation {
    /// Parsed expression AST. Its range is absolute in the original source.
    pub value: Box<ast::Expr>,
    /// Original source text of the expression (without `{`, `}`, conversion or
    /// format spec). Like CPython's `Interpolation.str`, surrounding whitespace
    /// is preserved exactly as written.
    pub expression: String,
    /// Conversion flag (`!s`, `!r`, `!a`), or `ConversionFlag::None`.
    pub conversion: ast::ConversionFlag,
    /// Format spec as an expression that evaluates to the spec string, i.e. a
    /// `JoinedStr` containing constants and interpolations, just like an
    /// f-string's `format_spec`. `None` when no `:` spec was written.
    pub format_spec: Option<Box<ast::Expr>>,
    /// Whether the interpolation used the debug `=` specifier.
    pub self_documenting: bool,
    /// Range of the whole interpolation, including the braces: `{...}`.
    pub range: TextRange,
    /// Range of just the expression source text.
    pub expression_range: TextRange,
}

/// A parsed template-string literal (or an implicit concatenation of template
/// literals).
///
/// `strings.len() == interpolations.len() + 1`, matching CPython's
/// `Template.strings` invariant.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateString {
    /// Literal parts, always one more than the number of interpolations.
    pub strings: Vec<TemplateConstant>,
    /// Interpolations in source order.
    pub interpolations: Vec<Interpolation>,
    /// Range of the complete literal group, including prefixes and quotes.
    pub range: TextRange,
    /// True for `rt"..."`/`tr"..."` template literals.
    pub raw: bool,
}

/// Result of parsing a module that may contain template strings.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedModule {
    /// The ordinary RustPython AST. Template-string literals appear as
    /// reserved [`ast::Expr::Name`] placeholders (see the module docs).
    pub module: ast::Mod,
    /// Every template literal in the module, including nested literals found
    /// inside interpolation expressions and format specs. Order is outermost
    /// first, depth-first.
    pub templates: Vec<TemplateString>,
    /// PEP 696 type-parameter defaults cut out of the token stream before
    /// parsing, keyed by the start of the parameter's AST range. Empty when the
    /// module declares no default.
    pub type_param_defaults: crate::type_params::TypeParamDefaults,
}

impl ParsedModule {
    /// Look up a template literal by its source range.
    pub fn template_for_range(&self, range: TextRange) -> Option<&TemplateString> {
        self.templates
            .iter()
            .find(|template| template.range == range)
    }

    /// Index of the template literal represented by `expr`, if `expr` is a
    /// template placeholder.
    pub fn template_index_for_expr(&self, expr: &ast::Expr) -> Option<usize> {
        let ast::Expr::Name(name) = expr else {
            return None;
        };
        let range = template_placeholder_range(name.id.as_str())?;
        self.templates
            .iter()
            .position(|template| template.range == range)
    }

    /// Template literal represented by `expr`, if `expr` is a template
    /// placeholder.
    pub fn template_for_expr(&self, expr: &ast::Expr) -> Option<&TemplateString> {
        self.template_index_for_expr(expr)
            .map(|index| &self.templates[index])
    }
}

/// Build the reserved placeholder identifier for a template literal group.
pub fn template_placeholder_id(range: TextRange) -> String {
    format!(
        "{}{}:{}{}",
        TEMPLATE_PLACEHOLDER_PREFIX,
        range.start().to_u32(),
        range.end().to_u32(),
        TEMPLATE_PLACEHOLDER_SUFFIX
    )
}

/// Decode a reserved placeholder identifier back into its literal range.
/// Returns `None` for identifiers that are not part of the protocol.
pub fn template_placeholder_range(id: &str) -> Option<TextRange> {
    let inner = id
        .strip_prefix(TEMPLATE_PLACEHOLDER_PREFIX)?
        .strip_suffix(TEMPLATE_PLACEHOLDER_SUFFIX)?;
    let (start, end) = inner.split_once(':')?;
    let start = start.parse::<u32>().ok()?;
    let end = end.parse::<u32>().ok()?;
    (end >= start).then(|| TextRange::new(TextSize::from(start), TextSize::from(end)))
}

/// Returns true if `id` is a reserved template placeholder identifier.
pub fn is_template_placeholder(id: &str) -> bool {
    id.starts_with(TEMPLATE_PLACEHOLDER_PREFIX)
}

/// Recursively collect and parse every template literal referenced by the
/// placeholders in `module`.
///
/// Public so the runtime `exec`/`eval` compiler, which interprets the AST
/// directly instead of lowering it, can resolve placeholders with the same
/// parser the ahead-of-time frontend uses.
pub fn resolve_module(source: &str, module: ast::Mod) -> Result<ParsedModule, LexicalError> {
    let mut collector = PlaceholderCollector::default();
    let module = match <PlaceholderCollector as Fold<TextRange>>::fold_mod(&mut collector, module) {
        Ok(module) => module,
        Err(never) => match never {},
    };

    let mut templates = Vec::new();
    for range in collector.ranges {
        templates.extend(resolve_template(source, range, 0)?);
    }
    Ok(ParsedModule {
        module,
        templates,
        type_param_defaults: Default::default(),
    })
}

#[derive(Default)]
struct PlaceholderCollector {
    ranges: Vec<TextRange>,
}

impl Fold<TextRange> for PlaceholderCollector {
    type TargetU = TextRange;
    type Error = std::convert::Infallible;
    type UserContext = ();

    fn will_map_user(&mut self, _user: &TextRange) -> Self::UserContext {}

    fn map_user(
        &mut self,
        user: TextRange,
        _context: Self::UserContext,
    ) -> Result<Self::TargetU, Self::Error> {
        Ok(user)
    }

    fn fold_expr(&mut self, node: ast::Expr) -> Result<ast::Expr, Self::Error> {
        if let ast::Expr::Name(name) = &node {
            if let Some(range) = template_placeholder_range(name.id.as_str()) {
                self.ranges.push(range);
            }
        }
        ast::fold::fold_expr(self, node)
    }
}

fn dummy_expr() -> ast::Expr {
    ast::Expr::Constant(ast::ExprConstant {
        value: ast::Constant::None,
        kind: None,
        range: TextRange::empty(TextSize::from(0)),
    })
}

fn resolve_template(
    source: &str,
    range: TextRange,
    depth: u32,
) -> Result<Vec<TemplateString>, LexicalError> {
    if depth > MAX_TEMPLATE_NESTING {
        return Err(LexicalError {
            error: LexicalErrorType::FStringError(FStringErrorType::ExpressionNestedTooDeeply),
            location: range.start(),
        });
    }

    // CPython gives template replacement fields their own diagnostics, which
    // differ from the f-string wording in several places (`{x;y}` is not a
    // generic expression error). Validate the raw literal bodies first so a
    // template error is reported with the exact `t-string:` message.
    validate_template_group(source, range)?;

    let mut template = crate::string::parse_template_group(source, range)?;
    let mut nested = Vec::new();
    for interpolation in &mut template.interpolations {
        // The interpolation expression is the *source text* of the expression.
        // CPython reconstructs it without comments (keeping the newline that
        // ended each one); the parser keeps the raw text for f-strings.
        interpolation.expression = strip_expression_comments(&interpolation.expression);
        let value = std::mem::replace(&mut *interpolation.value, dummy_expr());
        *interpolation.value = resolve_expr(source, value, depth + 1, &mut nested)?;
        if let Some(spec) = interpolation.format_spec.take() {
            interpolation.format_spec = Some(Box::new(resolve_expr(
                source,
                *spec,
                depth + 1,
                &mut nested,
            )?));
        }
    }

    let mut resolved = Vec::with_capacity(1 + nested.len());
    resolved.push(template);
    resolved.extend(nested);
    Ok(resolved)
}

/// Validate the replacement fields of every template literal in the group at
/// `range` with CPython's `t-string:` diagnostics.
///
/// The f-string parser reports a different vocabulary for several constructs
/// (`t'{x;y}'` is not a generic expression error), so templates are checked
/// first and report CPython's exact wording.
fn validate_template_group(source: &str, range: TextRange) -> Result<(), LexicalError> {
    let slice = source
        .get(range.start().to_usize()..range.end().to_usize())
        .ok_or(LexicalError {
            error: LexicalErrorType::TemplateError(TemplateErrorType::UnexpectedToken),
            location: range.start(),
        })?;
    for result in crate::lexer::lex_starts_at(slice, crate::Mode::Expression, range.start()) {
        let (token, token_range) = result?;
        let Tok::String { value, kind, .. } = token else {
            continue;
        };
        if !kind.is_any_tstring() {
            continue;
        }
        if let Some(message) = validate_template_body(&value, kind.is_raw()) {
            return Err(LexicalError {
                error: LexicalErrorType::TemplateError(TemplateErrorType::Message(message)),
                location: token_range.start(),
            });
        }
    }
    Ok(())
}

fn template_whitespace(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn template_identifier_start(character: char) -> bool {
    character == '_' || character.is_alphabetic()
}

fn template_identifier_continue(character: char) -> bool {
    character == '_' || character.is_alphanumeric()
}

/// Scan one template literal body, validating its replacement fields.
fn validate_template_body(body: &str, raw: bool) -> Option<String> {
    let chars: Vec<char> = body.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '{' => {
                if chars.get(index + 1) == Some(&'{') {
                    index += 2;
                    continue;
                }
                match validate_template_field(&chars, index + 1) {
                    Ok(next) => index = next,
                    Err(message) => return Some(message),
                }
            }
            '}' => {
                if chars.get(index + 1) == Some(&'}') {
                    index += 2;
                    continue;
                }
                return Some("single '}' is not allowed".to_string());
            }
            '\\' if !raw => index = (index + 2).min(chars.len()),
            _ => index += 1,
        }
    }
    None
}

/// Validate one replacement field; `index` points just past its `{`.
///
/// Returns the index just past the closing `}`. This mirrors CPython's
/// `tstring_replacement_field` grammar: an expression, then an optional `=`
/// debug marker, then an optional `!` conversion and `:` format spec, then
/// `}`.
fn validate_template_field(chars: &[char], mut index: usize) -> Result<usize, String> {
    while index < chars.len() && template_whitespace(chars[index]) {
        index += 1;
    }
    match chars.get(index) {
        None => return Ok(index),
        Some('}') => return Err("valid expression required before '}'".to_string()),
        Some('=') => return Err("valid expression required before '='".to_string()),
        Some('!') => return Err("valid expression required before '!'".to_string()),
        Some(':') => return Err("valid expression required before ':'".to_string()),
        Some(_) => {}
    }

    let mut expression = String::new();
    let mut has_content = false;
    let mut depth = 0usize;
    while index < chars.len() {
        let character = chars[index];
        match character {
            '\'' | '"' => {
                index = skip_expression_string(chars, index);
                // A string literal is expression content; a placeholder keeps
                // the trailing-operator check from looking inside it.
                expression.push('0');
                has_content = true;
            }
            '#' => {
                index += 1;
                while index < chars.len() {
                    let next = chars[index];
                    index += 1;
                    if next == '\n' {
                        break;
                    }
                }
                expression.push(' ');
            }
            '(' | '[' | '{' => {
                depth += 1;
                expression.push(character);
                has_content = true;
                index += 1;
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                expression.push(character);
                has_content = true;
                index += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                expression.push(character);
                has_content = true;
                index += 1;
            }
            '}' => {
                if !has_content {
                    return Err("valid expression required before '}'".to_string());
                }
                if ends_with_operator(&expression) {
                    return Err("expecting '=', or '!', or ':', or '}'".to_string());
                }
                return Ok(index + 1);
            }
            ';' if depth == 0 => {
                if !has_content {
                    return Err("expecting a valid expression after '{'".to_string());
                }
                return Err("expecting '=', or '!', or ':', or '}'".to_string());
            }
            ':' if depth == 0 => {
                if is_lambda_expression(&expression) {
                    return Err(
                        "lambda expressions are not allowed without parentheses".to_string()
                    );
                }
                return validate_template_spec(chars, index + 1);
            }
            '!' if depth == 0 && chars.get(index + 1) != Some(&'=') => {
                return validate_template_conversion(chars, index + 1);
            }
            '=' if depth == 0
                && chars.get(index + 1) != Some(&'=')
                && !ends_with_operator(&expression)
                && !is_lambda_expression(&expression) =>
            {
                return validate_template_debug(chars, index + 1);
            }
            _ => {
                expression.push(character);
                has_content = true;
                index += 1;
            }
        }
    }
    // Unterminated field: the scanner reports the dedicated message.
    Ok(index)
}

/// Validate the debug text after `=` (whitespace, line continuations and
/// comments), then the optional conversion or format spec.
fn validate_template_debug(chars: &[char], mut index: usize) -> Result<usize, String> {
    loop {
        if index >= chars.len() {
            return Ok(index);
        }
        let character = chars[index];
        if template_whitespace(character) {
            index += 1;
        } else if character == '\\' {
            index = (index + 2).min(chars.len());
        } else if character == '#' {
            index += 1;
            while index < chars.len() {
                let next = chars[index];
                index += 1;
                if next == '\n' {
                    break;
                }
            }
        } else if character == '!' {
            return validate_template_conversion(chars, index + 1);
        } else if character == ':' {
            return validate_template_spec(chars, index + 1);
        } else if character == '}' {
            return Ok(index + 1);
        } else {
            return Err("expecting '!', or ':', or '}'".to_string());
        }
    }
}

/// Validate a conversion (`!` already consumed) and what follows it.
fn validate_template_conversion(chars: &[char], index: usize) -> Result<usize, String> {
    let mut cursor = index;
    if cursor < chars.len() && template_identifier_start(chars[cursor]) {
        let start = cursor;
        while cursor < chars.len() && template_identifier_continue(chars[cursor]) {
            cursor += 1;
        }
        let name: String = chars[start..cursor].iter().collect();
        if !matches!(name.as_str(), "s" | "r" | "a") {
            return Err(format!(
                "invalid conversion character '{name}': expected 's', 'r', or 'a'"
            ));
        }
    } else {
        let mut lookahead = cursor;
        while lookahead < chars.len() && template_whitespace(chars[lookahead]) {
            lookahead += 1;
        }
        if lookahead > cursor
            && lookahead < chars.len()
            && template_identifier_start(chars[lookahead])
        {
            return Err("conversion type must come right after the exclamation mark".to_string());
        }
        return Err(match chars.get(cursor) {
            Some(':' | '}') | None => "missing conversion character".to_string(),
            _ => "invalid conversion character".to_string(),
        });
    }
    while cursor < chars.len() && template_whitespace(chars[cursor]) {
        cursor += 1;
    }
    match chars.get(cursor) {
        Some('}') => Ok(cursor + 1),
        Some(':') => validate_template_spec(chars, cursor + 1),
        _ => Err("expecting ':' or '}'".to_string()),
    }
}

/// Validate a format spec, recursing into its nested replacement fields.
fn validate_template_spec(chars: &[char], mut index: usize) -> Result<usize, String> {
    loop {
        match chars.get(index) {
            None => return Err("expecting '}', or format specs".to_string()),
            Some('}') => return Ok(index + 1),
            Some('{') => index = validate_template_field(chars, index + 1)?,
            Some(_) => index += 1,
        }
    }
}

fn ends_with_operator(expression: &str) -> bool {
    matches!(
        expression.trim_end().chars().next_back(),
        Some('+' | '-' | '*' | '/' | '%' | '@' | '&' | '|' | '^' | '~' | '<' | '>' | '=' | '!')
    )
}

fn is_lambda_expression(expression: &str) -> bool {
    let trimmed = expression.trim();
    match trimmed.strip_prefix("lambda") {
        Some(rest) => rest.is_empty() || rest.chars().next().is_some_and(template_whitespace),
        None => false,
    }
}

/// Index just past the string literal that starts at `index`.
fn skip_expression_string(chars: &[char], mut index: usize) -> usize {
    let quote = chars[index];
    let triple = chars.get(index + 1) == Some(&quote) && chars.get(index + 2) == Some(&quote);
    index += if triple { 3 } else { 1 };
    while index < chars.len() {
        let character = chars[index];
        if character == '\\' {
            index = (index + 2).min(chars.len());
            continue;
        }
        if character == quote {
            if triple {
                if chars.get(index + 1) == Some(&quote) && chars.get(index + 2) == Some(&quote) {
                    return index + 3;
                }
            } else {
                return index + 1;
            }
        }
        index += 1;
    }
    index
}

/// CPython's `Interpolation.expression` drops comments, keeping the newline
/// that terminated each one; all other source text is preserved verbatim.
fn strip_expression_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        match character {
            '\'' | '"' => {
                let end = skip_expression_string(&chars, index);
                out.extend(chars[index..end].iter());
                index = end;
            }
            '#' => {
                index += 1;
                while index < chars.len() {
                    let next = chars[index];
                    index += 1;
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            _ => {
                out.push(character);
                index += 1;
            }
        }
    }
    out
}

fn resolve_expr(
    source: &str,
    expr: ast::Expr,
    depth: u32,
    resolved: &mut Vec<TemplateString>,
) -> Result<ast::Expr, LexicalError> {
    let mut collector = PlaceholderCollector::default();
    // Call the trait method (not the free function) so that a placeholder which
    // is the root expression is recorded as well as one nested inside it.
    let expr = match <PlaceholderCollector as Fold<TextRange>>::fold_expr(&mut collector, expr) {
        Ok(expr) => expr,
        Err(never) => match never {},
    };
    for range in collector.ranges {
        resolved.extend(resolve_template(source, range, depth)?);
    }
    Ok(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body_error(body: &str) -> Option<String> {
        validate_template_body(body, false)
    }

    #[test]
    fn field_syntax_uses_cpython_tstring_messages() {
        for (body, expected) in [
            ("}", "single '}' is not allowed"),
            ("{}", "valid expression required before '}'"),
            ("{=x}", "valid expression required before '='"),
            ("{!x}", "valid expression required before '!'"),
            ("{:x}", "valid expression required before ':'"),
            ("{x;y}", "expecting '=', or '!', or ':', or '}'"),
            ("{x==}", "expecting '=', or '!', or ':', or '}'"),
            ("{x=y}", "expecting '!', or ':', or '}'"),
            ("{x!s!}", "expecting ':' or '}'"),
            ("{x!}", "missing conversion character"),
            ("{x=!}", "missing conversion character"),
            (
                "{x!z}",
                "invalid conversion character 'z': expected 's', 'r', or 'a'",
            ),
            (
                "{lambda:1}",
                "lambda expressions are not allowed without parentheses",
            ),
            ("{x:{;}}", "expecting a valid expression after '{'"),
            ("{x:{a;b}}", "expecting '=', or '!', or ':', or '}'"),
        ] {
            assert_eq!(body_error(body).as_deref(), Some(expected), "{body}");
        }
    }

    #[test]
    fn valid_template_fields_are_not_rejected() {
        for body in [
            "a{b}{c}d",
            "{x!r:>{w}}",
            "{a!=b:>10}",
            "{x:}",
            "{x!s:3}",
            "{value = }",
            "{value =\\\n}",
            "{data['name']}",
            "{f\"{x}\"}",
            "{(\n  1,  # comment\n  \"\\\"#\"\n)}",
        ] {
            assert_eq!(body_error(body), None, "{body}");
        }
    }

    #[test]
    fn interpolation_expression_drops_comments() {
        let source = "t = t'''{(\n            1,  # Force lexer metadata reconstruction.\n            \"\\\"#\")}'''";
        let parsed = crate::parse_module_with_templates(source, "<test>").expect("parse");
        let expression = &parsed.templates[0].interpolations[0].expression;
        assert_eq!(expression, "(\n            1,  \n            \"\\\"#\")");
    }
}

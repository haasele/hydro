//! PEP 701 aware scanning of f-string / template-string literal bodies.
//!
//! This module is shared by the lexer (which needs to find the *end* of a
//! string literal token) and by the string parser (which needs to scan a
//! nested string literal that appears inside a replacement-field expression).
//!
//! The scanner only locates structure: it copies raw source characters into
//! the output buffer, exactly like the pre-PEP 701 lexer did. Escape decoding
//! and expression parsing still happen later, but the scan respects replacement
//! fields, format specs, comments, escaped/newline rules and quote reuse so
//! that the literal boundaries are correct.
//!
//! Upstream `rustpython-parser` 0.4.0 scanned f-strings with a plain
//! "first matching quote wins" loop. That rejects PEP 701 programs such as
//! `f"{x["key"]}"` or `f"{f"{x}"}"`, so a real scanner is required.

use crate::lexer::{LexicalError, LexicalErrorType};
use crate::string::FStringErrorType;
use crate::template::TemplateErrorType;
use crate::text_size::{TextLen, TextSize};
use crate::token::StringKind;

/// Maximum nesting depth for *string literals inside replacement fields*.
/// This mirrors CPython's f-string nesting guard and prevents unbounded
/// recursion from corrupting the Rust stack on adversarial input.
pub(crate) const MAX_NESTED_STRINGS: u32 = 150;

/// Character source used by the shared scanner.
pub(crate) trait CharCursor {
    /// Consume and return the next character.
    fn advance(&mut self) -> Option<char>;
    /// Return the character `n` positions ahead without consuming it.
    fn peek_at(&self, n: usize) -> Option<char>;
    /// Current absolute byte offset in the source.
    fn position(&self) -> TextSize;
}

/// Which error vocabulary should be used for lexical failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanErrorKind {
    /// Errors reported by the lexer itself.
    Lexer,
    /// Errors raised while re-parsing an f-string's raw contents.
    FString,
}

#[derive(Clone, Debug, Default)]
struct Frame {
    /// Number of `()[]{}` delimiters opened inside the replacement field's
    /// expression part. Used to tell a dict/set display from a field brace.
    bracket_depth: u32,
    /// True once a top-level `:` switched this replacement field into its
    /// format spec. Quotes are literal text in a format spec.
    in_spec: bool,
    /// The `()[]{}` delimiters currently open in the expression part, so an
    /// unterminated literal can name the delimiter that was never closed.
    brackets: Vec<char>,
    /// Byte offset in the scanner's output just past the `{` that opened this
    /// field. Used to inspect the field's raw text when the enclosing literal
    /// ends while the field is still open.
    content_start: usize,
}

/// Describe the innermost replacement field being scanned, for EOF errors.
///
/// Returns `(field_open, in_format_spec, innermost_open_delimiter)`.
fn frame_eof_state(frames: &[Frame]) -> (bool, bool, Option<char>) {
    match frames.last() {
        Some(frame) => (true, frame.in_spec, frame.brackets.last().copied()),
        None => (false, false, None),
    }
}

/// CPython's message for an unterminated string or f/t-string literal.
fn unterminated_message(prefix: char, triple: bool) -> String {
    if triple {
        format!("unterminated triple-quoted {prefix}-string literal")
    } else {
        format!("unterminated {prefix}-string literal")
    }
}

/// Build the EOF diagnostic for the current scan state.
fn scan_eof_error(
    kind: ScanErrorKind,
    triple: bool,
    interpolating: bool,
    prefix: char,
    frames: &[Frame],
    pos: TextSize,
    literal_start: TextSize,
) -> LexicalError {
    let (unclosed_field, in_format_spec, innermost_bracket) = frame_eof_state(frames);
    let mut location = pos;
    let error = match kind {
        ScanErrorKind::Lexer => {
            if interpolating && in_format_spec && prefix == 't' {
                // CPython: a t-string whose format spec runs out of input.
                LexicalErrorType::OtherError("t-string: expecting '}', or format specs".to_owned())
            } else if unclosed_field && !in_format_spec {
                // CPython reports the innermost bracket that was still open
                // when the input ended, e.g. `'{' was never closed`.
                LexicalErrorType::OtherError(match innermost_bracket {
                    Some(open) => format!("'{open}' was never closed"),
                    None => "'{' was never closed".to_owned(),
                })
            } else if interpolating && triple {
                // A triple-quoted f/t-string reaching end of input is
                // incomplete input; CPython reports it at the literal's own
                // line rather than at the end of the file.
                location = literal_start;
                if prefix == 't' {
                    LexicalErrorType::TemplateError(TemplateErrorType::UnterminatedTripleQuoted)
                } else {
                    LexicalErrorType::FStringError(FStringErrorType::UnterminatedTripleQuotedString)
                }
            } else if interpolating {
                LexicalErrorType::OtherError(unterminated_message(prefix, triple))
            } else if triple {
                LexicalErrorType::Eof
            } else {
                LexicalErrorType::StringError
            }
        }
        ScanErrorKind::FString => {
            LexicalErrorType::FStringError(if unclosed_field && !in_format_spec {
                FStringErrorType::UnclosedLbrace
            } else {
                FStringErrorType::UnterminatedString
            })
        }
    };
    LexicalError { error, location }
}

/// Report a newline in a single-quoted literal. F/t-string literal text uses
/// CPython's "unterminated ... literal" wording; format spec text is rejected
/// with the dedicated format-spec message.
fn newline_error(
    kind: ScanErrorKind,
    interpolating: bool,
    prefix: char,
    in_format_spec: bool,
    pos: TextSize,
) -> LexicalError {
    match kind {
        ScanErrorKind::Lexer => LexicalError {
            error: if in_format_spec {
                LexicalErrorType::OtherError(format!(
                    "{prefix}-string: newlines are not allowed in format specifiers \
                     for single quoted {prefix}-strings"
                ))
            } else if interpolating {
                LexicalErrorType::OtherError(unterminated_message(prefix, false))
            } else {
                LexicalErrorType::OtherError("EOL while scanning string literal".to_owned())
            },
            location: pos,
        },
        ScanErrorKind::FString => LexicalError {
            error: LexicalErrorType::FStringError(FStringErrorType::UnterminatedString),
            location: pos,
        },
    }
}

/// Whether `close` matches the delimiter `open`.
fn closes(open: char, close: char) -> bool {
    matches!((open, close), ('(', ')') | ('[', ']') | ('{', '}'))
}

/// CPython's diagnostic for a closing delimiter that was never opened inside
/// an f-string replacement field (`f'{)}'`).
fn unmatched_close_error(close: char, pos: TextSize) -> LexicalError {
    LexicalError {
        error: LexicalErrorType::OtherError(format!("f-string: unmatched '{close}'")),
        location: pos,
    }
}

/// CPython's diagnostic for a closing delimiter of the wrong kind inside an
/// f-string replacement field (`f'{a[4)}'`). Unlike the other f-string
/// diagnostics it is not prefixed with `f-string:`.
fn mismatched_close_error(open: char, close: char, pos: TextSize) -> LexicalError {
    LexicalError {
        error: LexicalErrorType::OtherError(format!(
            "closing parenthesis '{close}' does not match opening parenthesis '{open}'"
        )),
        location: pos,
    }
}

/// CPython reports "expecting '}'" when a nested literal reuses the enclosing
/// f/t-string quote and ends the input before the replacement field closes.
fn expected_rbrace_error(kind: ScanErrorKind, prefix: char, pos: TextSize) -> LexicalError {
    match kind {
        ScanErrorKind::Lexer => LexicalError {
            error: LexicalErrorType::OtherError(format!("{prefix}-string: expecting '}}'")),
            location: pos,
        },
        ScanErrorKind::FString => LexicalError {
            error: LexicalErrorType::FStringError(FStringErrorType::UnclosedLbrace),
            location: pos,
        },
    }
}

/// Whether an error is the "ran out of input inside a string literal" family.
fn is_unterminated_string_error(error: &LexicalErrorType) -> bool {
    match error {
        LexicalErrorType::StringError | LexicalErrorType::Eof => true,
        LexicalErrorType::OtherError(msg) => {
            msg.starts_with("unterminated ") || msg.starts_with("EOL while")
        }
        LexicalErrorType::FStringError(
            FStringErrorType::UnterminatedString | FStringErrorType::UnterminatedTripleQuotedString,
        ) => true,
        LexicalErrorType::TemplateError(TemplateErrorType::UnterminatedTripleQuoted) => true,
        _ => false,
    }
}

fn depth_error(kind: ScanErrorKind, prefix: char, pos: TextSize) -> LexicalError {
    match kind {
        ScanErrorKind::Lexer => LexicalError {
            error: LexicalErrorType::OtherError(format!(
                "{prefix}-string: expressions nested too deeply"
            )),
            location: pos,
        },
        ScanErrorKind::FString => LexicalError {
            error: LexicalErrorType::FStringError(FStringErrorType::ExpressionNestedTooDeeply),
            location: pos,
        },
    }
}

/// Index just past the string literal that starts at `index` in a scanned
/// replacement-field body, or the end of the body for an unterminated one.
fn skip_field_string(chars: &[char], mut index: usize) -> usize {
    let quote = chars[index];
    let triple = chars.get(index + 1) == Some(&quote) && chars.get(index + 2) == Some(&quote);
    index += if triple { 3 } else { 1 };
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index = (index + 2).min(chars.len());
            continue;
        }
        if ch == quote {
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

/// Index just past the comment that starts at `index` (at most to the end).
fn skip_field_comment(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        if ch == '\n' {
            break;
        }
    }
    index
}

/// Whether the last non-space character before `index` is an operator, which
/// makes a following `=` part of the expression (`a != b`, `x >= y`) rather
/// than a debug marker.
fn operator_before(chars: &[char], mut index: usize) -> bool {
    while index > 0 {
        index -= 1;
        match chars[index] {
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' => continue,
            ch => {
                return matches!(
                    ch,
                    '+' | '-'
                        | '*'
                        | '/'
                        | '%'
                        | '@'
                        | '&'
                        | '|'
                        | '^'
                        | '~'
                        | '<'
                        | '>'
                        | '='
                        | '!'
                )
            }
        }
    }
    false
}

/// Whether the raw text of a template replacement field needs the field-syntax
/// validator in `template.rs` to choose CPython's diagnostic when the enclosing
/// literal ends before its closing `}`.
///
/// A field that ends at the literal boundary needs a context-specific template
/// message only when its text carries a stray top-level `;` or junk after a
/// debug `=`. Everything else (an expression, an optional debug marker and
/// trailing whitespace, or an unfinished conversion) is complete enough that
/// CPython asks only for the closing `}`.
fn template_field_needs_validator(field: &str) -> bool {
    let chars: Vec<char> = field.chars().collect();
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '\'' | '"' => index = skip_field_string(&chars, index),
            '#' => index = skip_field_comment(&chars, index),
            '(' | '[' | '{' => {
                depth += 1;
                index += 1;
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                index += 1;
            }
            ';' if depth == 0 => return true,
            '=' if depth == 0
                && chars.get(index + 1) != Some(&'=')
                && !operator_before(&chars, index) =>
            {
                // A debug marker may be followed by whitespace, line
                // continuations and comments; any other text is a template
                // field-syntax error.
                index += 1;
                while index < chars.len() {
                    match chars[index] {
                        ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' => index += 1,
                        '\\' => index = (index + 2).min(chars.len()),
                        '#' => index = skip_field_comment(&chars, index),
                        _ => return true,
                    }
                }
                return false;
            }
            _ => index += 1,
        }
    }
    false
}

/// CPython's diagnostic when a template literal ends at its closing quote while
/// a complete replacement field is still waiting for its `}`.
fn template_rbrace_error(pos: TextSize) -> LexicalError {
    LexicalError {
        error: LexicalErrorType::TemplateError(TemplateErrorType::Message(
            "expecting '}'".to_owned(),
        )),
        location: pos,
    }
}

/// Return the string prefix (`f`, `rf`, `t`, ...) that immediately precedes
/// the quote stored as the last character of `out`, if any.
///
/// `out` ends with the opening quote of the nested literal; the quote itself is
/// not part of the prefix.
fn prefix_before_quote(out: &str) -> Option<StringKind> {
    let quote_len = out.chars().next_back()?.len_utf8();
    let before = &out[..out.len() - quote_len];
    let mut chars = before.chars().rev();
    let c1 = chars.next()?;
    if let Some(c2) = chars.next() {
        if let Ok(kind) = StringKind::try_from([c2, c1]) {
            return Some(kind);
        }
    }
    StringKind::try_from(c1).ok()
}

<<<<<<< HEAD
fn is_interpolating(out: &str) -> bool {
    prefix_before_quote(out)
        .map(|kind| kind.is_any_fstring() || kind.is_any_tstring())
        .unwrap_or(false)
}

/// Whether the scanner is currently copying the *expression* part of a
/// replacement field, i.e. a field that has not switched into its format spec
/// yet.
///
/// PEP 701 tokenizes a replacement-field expression like any other bracketed
/// expression, so a single-quoted f-string may span lines while inside one
/// (`f"{call(\n    arg)}"`). The literal text and the format spec of the
/// innermost field still end at a newline — CPython rejects that with "newlines
/// are not allowed in format specifiers for single quoted f-strings".
fn inside_field_expression(frames: &[Frame]) -> bool {
    frames.last().map(|frame| !frame.in_spec).unwrap_or(false)
}

=======
>>>>>>> main
/// Scan the body of an f-string / template-string literal.
///
/// * `quote`/`triple` describe the enclosing literal.
/// * `out` receives the raw source characters of the body. The opening quote
///   is *not* included and, when `include_closing_quote` is false, neither is
///   the closing quote (this matches `Tok::String::value`).
/// * `prefix` is the literal's prefix letter (`'f'` or `'t'`) and only selects
///   the wording of diagnostics.
pub(crate) fn scan_literal_body<C: CharCursor>(
    cursor: &mut C,
    out: &mut String,
    quote: char,
    triple: bool,
    kind: ScanErrorKind,
    prefix: char,
    literal_start: TextSize,
) -> Result<(), LexicalError> {
    scan_body(
        cursor,
        out,
        quote,
        triple,
        true,
        kind,
        false,
        0,
        prefix,
        literal_start,
    )
}

/// Scan a string literal which starts *after* its opening quote.
///
/// The opening quote must already be the last character of `out`; the closing
/// quote is appended to `out`. This is used while scanning a replacement-field
/// expression that contains a nested string literal.
pub(crate) fn scan_quoted_string<C: CharCursor>(
    cursor: &mut C,
    out: &mut String,
    quote: char,
    kind: ScanErrorKind,
    depth: u32,
) -> Result<(), LexicalError> {
    let string_kind = prefix_before_quote(out);
    let interpolating = string_kind
        .map(|kind| kind.is_any_fstring() || kind.is_any_tstring())
        .unwrap_or(false);
    let prefix = match string_kind {
        Some(kind) if kind.is_any_tstring() => 't',
        _ => 'f',
    };
    if depth > MAX_NESTED_STRINGS {
        return Err(depth_error(kind, prefix, cursor.position()));
    }
    let literal_start = cursor.position() - TextSize::from(u32::from(quote.text_len()));
    let triple = cursor.peek_at(0) == Some(quote) && cursor.peek_at(1) == Some(quote);
    if triple {
        out.push(cursor.advance().expect("peeked quote"));
        out.push(cursor.advance().expect("peeked quote"));
    }
    scan_body(
        cursor,
        out,
        quote,
        triple,
        interpolating,
        kind,
        true,
        depth,
        prefix,
        literal_start,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_body<C: CharCursor>(
    cursor: &mut C,
    out: &mut String,
    quote: char,
    triple: bool,
    interpolating: bool,
    kind: ScanErrorKind,
    include_closing_quote: bool,
    depth: u32,
    prefix: char,
    literal_start: TextSize,
) -> Result<(), LexicalError> {
    let mut frames: Vec<Frame> = Vec::new();
    loop {
        let ch = match cursor.advance() {
            Some(ch) => ch,
            None => {
                return Err(scan_eof_error(
                    kind,
                    triple,
                    interpolating,
                    prefix,
                    &frames,
                    cursor.position(),
                    literal_start,
                ))
            }
        };

<<<<<<< HEAD
        // Only literal text and format specs are bound to the physical line for
        // a single-quoted literal; see `inside_field_expression`.
        if ch == '\n' && !triple && !inside_field_expression(&frames) {
            return Err(newline_error(kind, cursor.position()));
=======
        if ch == '\n' && !triple {
            // PEP 701 allows a newline inside a replacement field's expression
            // even for single-quoted literals; literal text (including format
            // spec text) still cannot span lines.
            let in_format_spec = frames.last().map(|frame| frame.in_spec).unwrap_or(false);
            if frames.is_empty() || in_format_spec {
                return Err(newline_error(
                    kind,
                    interpolating,
                    prefix,
                    in_format_spec,
                    cursor.position(),
                ));
            }
>>>>>>> main
        }

        if frames.is_empty() {
            if ch == quote {
                if triple {
                    if cursor.peek_at(0) == Some(quote) && cursor.peek_at(1) == Some(quote) {
                        if include_closing_quote {
                            out.push(ch);
                            out.push(cursor.advance().expect("peeked quote"));
                            out.push(cursor.advance().expect("peeked quote"));
                        } else {
                            cursor.advance();
                            cursor.advance();
                        }
                        return Ok(());
                    }
                    out.push(ch);
                } else {
                    if include_closing_quote {
                        out.push(ch);
                    }
                    return Ok(());
                }
                continue;
            }

            match ch {
                // A backslash escapes the next character for tokenization
                // purposes (even in raw strings) but must not swallow braces:
                // `\{` is still a literal backslash followed by a replacement
                // field in f-strings.
                '\\' => {
                    out.push(ch);
                    match cursor.peek_at(0) {
                        Some('{') | Some('}') => {}
                        Some(_) => out.push(cursor.advance().expect("peeked char")),
                        None => {
                            return Err(scan_eof_error(
                                kind,
                                triple,
                                interpolating,
                                prefix,
                                &frames,
                                cursor.position(),
                                literal_start,
                            ))
                        }
                    }
                }
                '{' if interpolating => {
                    out.push(ch);
                    if cursor.peek_at(0) == Some('{') {
                        out.push(cursor.advance().expect("peeked char"));
                    } else {
                        frames.push(Frame {
                            content_start: out.len(),
                            ..Frame::default()
                        });
                    }
                }
                '}' if interpolating => {
                    out.push(ch);
                    if cursor.peek_at(0) == Some('}') {
                        out.push(cursor.advance().expect("peeked char"));
                    }
                    // A lone `}` is left for the string parser to diagnose.
                }
                _ => out.push(ch),
            }
            continue;
        }

        // Inside a replacement field: copy raw text and track structure.
        let in_spec = frames.last().expect("non-empty").in_spec;
        if in_spec {
            // A format spec is literal text, but the enclosing literal's
            // closing quote still terminates it. Stop before the quote and let
            // the string parser report the unclosed field: it knows whether a
            // format spec was in progress, which selects the exact diagnostic.
            if ch == quote
                && (!triple
                    || (cursor.peek_at(0) == Some(quote) && cursor.peek_at(1) == Some(quote)))
            {
                if triple {
                    if include_closing_quote {
                        out.push(ch);
                        out.push(cursor.advance().expect("peeked quote"));
                        out.push(cursor.advance().expect("peeked quote"));
                    } else {
                        cursor.advance();
                        cursor.advance();
                    }
                } else if include_closing_quote {
                    out.push(ch);
                }
                return Ok(());
            }
            out.push(ch);
            match ch {
                // A backslash escapes the next character for tokenization
                // purposes, so an escaped quote does not end the literal. A
                // brace after a backslash is still a replacement field.
                '\\' => match cursor.peek_at(0) {
                    Some('{') | Some('}') => {}
                    Some(_) => out.push(cursor.advance().expect("peeked char")),
                    None => {}
                },
                '{' => frames.push(Frame::default()),
                '}' => {
                    frames.pop();
                }
                _ => {}
            }
            continue;
        }

        out.push(ch);
        match ch {
            '\'' | '"' => {
                // `out` already ends with the nested literal's opening quote,
                // so an f/t prefix is visible just before it.
                let nested_interpolating = prefix_before_quote(out)
                    .map(|kind| kind.is_any_fstring() || kind.is_any_tstring())
                    .unwrap_or(false);
                let nested_triple = cursor.peek_at(0) == Some(ch) && cursor.peek_at(1) == Some(ch);
                let nested_start = out.len() - ch.len_utf8();
                match scan_quoted_string(cursor, out, ch, kind, depth + 1) {
                    Ok(()) => {}
                    Err(err)
                        if !nested_interpolating
                            && ch == quote
                            && nested_triple == triple
                            && is_unterminated_string_error(&err.error) =>
                    {
                        // The quote that would start a nested literal is
                        // really the enclosing literal's closing quote and the
                        // literal ends at the end of input. Drop the failed
                        // nested literal and let the string parser diagnose the
                        // still-open replacement field.
                        if cursor.peek_at(0).is_none() {
                            if prefix == 't' {
                                // The template validator defers an
                                // unterminated field to the scanner; report the
                                // CPython `t-string:` diagnostic here instead
                                // of letting the f-string parser name it.
                                if let Some(frame) = frames.last() {
                                    let field = &out[frame.content_start..nested_start];
                                    if !template_field_needs_validator(field) {
                                        return Err(template_rbrace_error(err.location));
                                    }
                                }
                            }
                            out.truncate(nested_start);
                            return Ok(());
                        }
                        return Err(expected_rbrace_error(kind, prefix, err.location));
                    }
                    Err(err) => return Err(err),
                }
            }
            '\\' => {
                if let Some(next) = cursor.advance() {
                    out.push(next);
                } else {
                    return Err(scan_eof_error(
                        kind,
                        triple,
                        interpolating,
                        prefix,
                        &frames,
                        cursor.position(),
                        literal_start,
                    ));
                }
            }
            '#' => {
                // Comments are allowed inside replacement fields (PEP 701).
<<<<<<< HEAD
                // A comment always runs to a newline, and this branch is only
                // reachable from the expression part of a field, where that
                // newline is legal even in a single-quoted literal.
=======
                // They always end at a newline; newlines are allowed inside
                // an expression even for a single-quoted literal.
>>>>>>> main
                loop {
                    match cursor.advance() {
                        Some(next) => {
                            out.push(next);
                            if next == '\n' {
                                break;
                            }
                        }
                        None => {
                            return Err(scan_eof_error(
                                kind,
                                triple,
                                interpolating,
                                prefix,
                                &frames,
                                cursor.position(),
                                literal_start,
                            ))
                        }
                    }
                }
            }
            '{' | '[' | '(' => {
                let frame = frames.last_mut().expect("non-empty");
                frame.bracket_depth += 1;
                frame.brackets.push(ch);
            }
            '}' | ']' | ')' => {
                let top = frames
                    .last()
                    .and_then(|frame| frame.brackets.last().copied());
                match top {
                    Some(open) if closes(open, ch) => {
                        let frame = frames.last_mut().expect("non-empty");
                        frame.bracket_depth -= 1;
                        frame.brackets.pop();
                    }
                    Some(open) => {
                        return Err(mismatched_close_error(open, ch, cursor.position()));
                    }
                    None if ch == '}' => {
                        frames.pop();
                    }
                    None => {
                        return Err(unmatched_close_error(ch, cursor.position()));
                    }
                }
            }
            ':' => {
                let at_field_top = frames
                    .last()
                    .map(|frame| frame.bracket_depth == 0)
                    .unwrap_or(false);
                if at_field_top {
                    if let Some(frame) = frames.last_mut() {
                        frame.in_spec = true;
                    }
                }
            }
            _ => {}
        }
    }
}

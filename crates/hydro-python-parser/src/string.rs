// Contains the logic for parsing string literals (mostly concerned with f-strings.)
//
// The lexer locates the end of an f-string/template-string literal (PEP 701 aware,
// see `scan.rs`), but it still emits a single `Tok::String` token carrying the raw
// contents. Replacement fields are parsed here, manually, because the grammar has
// no productions for f-string internals.
use crate::text_size::TextRange;
use crate::{
    ast::{self, Constant, Expr},
    lexer::{LexicalError, LexicalErrorType},
    parser::{LalrpopError, Parse, ParseError, ParseErrorType},
    template::{
        template_placeholder_id, Interpolation, TemplateConstant, TemplateErrorType, TemplateString,
    },
    token::{StringKind, Tok},
};
use itertools::Itertools;
use rustpython_parser_core::{
    text_size::{TextLen, TextSize},
    ConversionFlag,
};
use unic_ucd_ident::{is_xid_continue, is_xid_start};

// unicode_name2 does not expose `MAX_NAME_LENGTH`, so we replicate that constant here, fix #3798
const MAX_UNICODE_NAME: usize = 88;

<<<<<<< HEAD
// Maximum depth of replacement fields nested through format specs, mirroring
// CPython's `MAX_EXPR_NESTING` (`Parser/lexer/state.h`).
//
// CPython increments a counter for every `{` that opens a replacement-field
// expression and reports "expressions nested too deeply" once it reaches three.
// Fields can only nest inside a format spec, so the outermost field is depth 0
// and depth 2 is the last legal one: `f'{a:{b:{c}}}'` parses, while
// `f'{a:{b:{c:{d}}}}'` is rejected.
const MAX_NESTED_FIELDS: u8 = 3;
=======
/// Whitespace the f-string tokenizer skips between the tokens of a
/// replacement field. Mirrors the characters CPython's source tokenizer
/// treats as whitespace.
fn field_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Whether `c` can start a Python identifier (a conversion `NAME` token).
fn identifier_start(c: char) -> bool {
    matches!(c, 'a'..='z' | 'A'..='Z' | '_') || is_xid_start(c)
}

/// Whether `c` can continue a Python identifier.
fn identifier_continue(c: char) -> bool {
    matches!(c, 'a'..='z' | 'A'..='Z' | '_' | '0'..='9') || is_xid_continue(c)
}

/// True when a replacement field expression contains no tokens at all.
///
/// Only the characters CPython's tokenizer treats as whitespace are ignored;
/// `str::trim` would also swallow e.g. U+00A0, which CPython reports as
/// `invalid non-printable character U+00A0` instead of an empty expression.
fn blank_expression(expression: &str) -> bool {
    expression.chars().all(field_whitespace)
}

/// Whether `text` contains a `lambda` keyword that starts one of its
/// top-level expressions (the field itself or a tuple element).
///
/// CPython only reports `lambda expressions are not allowed without
/// parentheses` from its `invalid_expression` rule, which is entered at an
/// expression start: `f'{lambda x:x}'` and `f'{1, lambda:x}'` are rejected,
/// while `f'{+ lambda:None}'` and `f'{1 + lambda:2}'` take the generic
/// malformed-field diagnostics.
fn has_top_level_lambda(text: &str) -> bool {
    let mut depth = 0i32;
    let mut previous: Option<char> = None;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\'' | '"' => {
                let quote = ch;
                while let Some((_, next)) = chars.next() {
                    if next == '\\' {
                        chars.next();
                    } else if next == quote {
                        break;
                    }
                }
                previous = Some(quote);
            }
            '(' | '[' | '{' => {
                depth += 1;
                previous = Some(ch);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                previous = Some(ch);
            }
            _ if depth == 0 && (ch.is_alphabetic() || ch == '_') => {
                let mut end = index + ch.len_utf8();
                while let Some(&(offset, next)) = chars.peek() {
                    if next == '_' || next.is_alphanumeric() {
                        end = offset + next.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                if &text[index..end] == "lambda" && matches!(previous, None | Some(',')) {
                    return true;
                }
                previous = Some('a');
            }
            _ if ch.is_whitespace() => {}
            _ => previous = Some(ch),
        }
    }
    false
}

/// Whether `text` is a single starred expression (`*a`), which CPython rejects
/// with its dedicated `can't use starred expression here` message.
fn is_lone_starred_expression(text: &str) -> bool {
    let trimmed = text.trim_matches(field_whitespace);
    if !trimmed.starts_with('*') || trimmed.starts_with("**") {
        return false;
    }
    let mut depth = 0i32;
    for ch in trimmed.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => return false,
            _ => {}
        }
    }
    true
}

/// Whether some proper prefix of `expression` parses as a complete
/// expression, which means the parser stopped at an unexpected token rather
/// than failing to find an expression at all.
fn has_parsable_prefix(expression: &str, location: TextSize) -> bool {
    let mut end = expression.len();
    while end > 0 {
        end -= 1;
        if !expression.is_char_boundary(end) {
            continue;
        }
        let prefix = &expression[..end];
        if blank_expression(prefix) {
            continue;
        }
        if parse_fstring_expr(prefix, location).is_ok() {
            return true;
        }
    }
    false
}

/// Translate a failed re-parse of a replacement field expression into
/// CPython's diagnostic.
///
/// A field whose expression contains a parsable prefix gets
/// `expecting '=', or '!', or ':', or '}'`; a field with no expression at all
/// gets `expecting a valid expression after '{'`. Lexical errors with their
/// own CPython wording (line continuations) are preserved.
fn fstring_expression_error(
    expression: &str,
    location: TextSize,
    error: ParseError,
) -> LexicalError {
    use FStringErrorType::*;
    if matches!(
        &error.error,
        ParseErrorType::Lexical(LexicalErrorType::LineContinuationError)
    ) {
        return LexicalError {
            error: LexicalErrorType::LineContinuationError,
            location,
        };
    }
    if let ParseErrorType::Lexical(LexicalErrorType::UnrecognizedToken { tok }) = &error.error {
        // CPython lets its tokenizer report an unprintable character that
        // appears in a replacement field (e.g. U+00A0) instead of the generic
        // "valid expression" diagnostic.
        if !tok.is_ascii_graphic() {
            return LexicalError {
                error: LexicalErrorType::OtherError(format!(
                    "invalid non-printable character U+{:04X}",
                    *tok as u32
                )),
                location,
            };
        }
    }
    if is_lone_starred_expression(expression) {
        // The parser's grammar action reports `cannot use starred expression
        // here`; CPython's f-string rule has its own un-prefixed wording.
        return LexicalError {
            error: LexicalErrorType::OtherError("can't use starred expression here".to_owned()),
            location,
        };
    }
    if let ParseErrorType::Lexical(LexicalErrorType::OtherError(message)) = &error.error {
        // Tokenizer diagnostics for the replacement field (invalid numeric
        // literals, invalid characters, null bytes) are reported verbatim;
        // they replace the generic f-string message like in CPython. The
        // parser's own star grammar actions are the exception: a lone `*a` is
        // rewritten above, and CPython reports `**a` with the generic
        // "valid expression" wording rather than the parser's byte offset.
        if !message.contains("starred expression here") {
            return LexicalError {
                error: LexicalErrorType::OtherError(message.clone()),
                location,
            };
        }
    }
    // `f'{+ lambda:None}'`, `f'{- lambda:None}'` and `f'{~lambda:1}'`: a
    // leading unary operator in front of a lambda is not a parsable prefix,
    // but CPython still reports the generic "valid expression" diagnostic
    // rather than field-end.
    let error = if lambda_after_leading_unary(expression) {
        ExpectedValidExpression
    } else if has_parsable_prefix(expression, location) {
        ExpectedFieldEnd
    } else {
        ExpectedValidExpression
    };
    FStringError::new(error, location).into()
}

/// Whether `text` starts with a unary operator applied to a top-level
/// `lambda` (`+ lambda:...`, `- lambda:...`, `~lambda:...`).
fn lambda_after_leading_unary(text: &str) -> bool {
    let trimmed = text.trim_start();
    for unary in ['+', '-', '~'] {
        if let Some(rest) = trimmed.strip_prefix(unary) {
            if has_top_level_lambda(rest.trim_start()) {
                return true;
            }
        }
    }
    false
}

/// CPython's message for a truncated or malformed `\N{...}` escape.
fn malformed_unicode_name(location: TextSize) -> LexicalError {
    LexicalError {
        error: LexicalErrorType::OtherError(
            "(unicode error) 'unicodeescape' codec can't decode bytes in position 0-1: \
             malformed \\N character escape"
                .to_owned(),
        ),
        location,
    }
}

/// CPython's message for a well-formed `\N{...}` escape naming no character.
fn unknown_unicode_name(location: TextSize) -> LexicalError {
    LexicalError {
        error: LexicalErrorType::OtherError(
            "(unicode error) 'unicodeescape' codec can't decode bytes in position 0-1: \
             unknown Unicode character name"
                .to_owned(),
        ),
        location,
    }
}
>>>>>>> main

struct Field {
    expression: String,
    location: TextSize,
    conversion: ConversionFlag,
    format_spec: Option<Box<Expr>>,
    self_documenting: bool,
    trailing: String,
    end: TextSize,
}

struct StringParser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    kind: StringKind,
    start: TextSize,
    end: TextSize,
    location: TextSize,
}

impl<'a> StringParser<'a> {
    fn new(
        source: &'a str,
        kind: StringKind,
        triple_quoted: bool,
        start: TextSize,
        end: TextSize,
    ) -> Self {
        let offset = kind.prefix_len()
            + if triple_quoted {
                TextSize::from(3)
            } else {
                TextSize::from(1)
            };
        Self {
            chars: source.chars().peekable(),
            kind,
            start,
            end,
            location: start + offset,
        }
    }

    #[inline]
    fn next_char(&mut self) -> Option<char> {
        let c = self.chars.next()?;
        self.location += c.text_len();
        Some(c)
    }

    #[inline]
    fn peek(&mut self) -> Option<&char> {
        self.chars.peek()
    }

    #[inline]
    fn get_pos(&self) -> TextSize {
        self.location
    }

    #[inline]
    fn expr(&self, node: Expr) -> Expr {
        node
    }

    fn range(&self) -> TextRange {
        TextRange::new(self.start, self.end)
    }

    fn parse_unicode_literal(&mut self, literal_number: usize) -> Result<char, LexicalError> {
        let mut p: u32 = 0u32;
        let unicode_error = LexicalError::new(LexicalErrorType::UnicodeError, self.get_pos());
        for i in 1..=literal_number {
            match self.next_char() {
                Some(c) => match c.to_digit(16) {
                    Some(d) => p += d << ((literal_number - i) * 4),
                    None => return Err(unicode_error),
                },
                None => return Err(unicode_error),
            }
        }
        match p {
            // A lone surrogate is not a Unicode scalar value, so `char` cannot
            // hold it. The runtime represents one in `str` as the private-use
            // scalar `U+F0000 + (code - 0xD800)` (U+F0000..=U+F07FF), which the
            // Python-visible string payload maps back to the surrogate. Encoding
            // it here keeps `"\ud800"` and `"\U0000dfff"` round-tripping instead
            // of collapsing to U+FFFD.
            0xD800..=0xDFFF => char::from_u32(0xF0000 + (p - 0xD800)).ok_or(unicode_error),
            _ => std::char::from_u32(p).ok_or(unicode_error),
        }
    }

    fn parse_octet(&mut self, first: char) -> char {
        let mut octet_content = String::new();
        octet_content.push(first);
        while octet_content.len() < 3 {
            if let Some('0'..='7') = self.peek() {
                octet_content.push(self.next_char().unwrap())
            } else {
                break;
            }
        }
        let value = u32::from_str_radix(&octet_content, 8).unwrap();
        char::from_u32(value).unwrap()
    }

    fn parse_unicode_name(&mut self) -> Result<char, LexicalError> {
        match self.next_char() {
            Some('{') => {}
            _ => return Err(malformed_unicode_name(self.get_pos())),
        }
        let mut name = String::new();
        let mut closed = false;
        loop {
            match self.next_char() {
                Some('}') => {
                    closed = true;
                    break;
                }
                Some(c) => name.push(c),
                None => break,
            }
        }
        if !closed {
            return Err(malformed_unicode_name(self.get_pos()));
        }

        if name.len() > MAX_UNICODE_NAME {
            return Err(unknown_unicode_name(self.get_pos()));
        }

        unicode_names2::character(&name).ok_or_else(|| unknown_unicode_name(self.get_pos()))
    }

    fn parse_escaped_char(&mut self) -> Result<String, LexicalError> {
        match self.next_char() {
            Some(c) => {
                let char = match c {
                    '\\' => '\\',
                    '\'' => '\'',
                    '\"' => '"',
                    'a' => '\x07',
                    'b' => '\x08',
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\x0b',
                    o @ '0'..='7' => self.parse_octet(o),
                    'x' => self.parse_unicode_literal(2)?,
                    'u' if !self.kind.is_any_bytes() => self.parse_unicode_literal(4)?,
                    'U' if !self.kind.is_any_bytes() => self.parse_unicode_literal(8)?,
                    'N' if !self.kind.is_any_bytes() => self.parse_unicode_name()?,
                    // Special cases where the escape sequence is not a single character
                    '\n' => return Ok("".to_string()),
                    c => {
                        if self.kind.is_any_bytes() && !c.is_ascii() {
                            return Err(LexicalError {
                                error: LexicalErrorType::OtherError(
                                    "bytes can only contain ASCII literal characters".to_owned(),
                                ),
                                location: self.get_pos(),
                            });
                        }
                        return Ok(format!("\\{c}"));
                    }
                };
                Ok(char.to_string())
            }
            None => Err(LexicalError {
                error: LexicalErrorType::StringError,
                location: self.get_pos(),
            }),
        }
    }

    /// Parse the conversion flag of a replacement field, after its `!`.
    ///
    /// CPython tokenizes the flag as a `NAME` token (Grammar/python.gram's
    /// `fstring_conversion: "!" conv=NAME`) and then validates it in
    /// `_PyPegen_check_fstring_conversion`, so this scans an identifier rather
    /// than a single character: `f'{3!ss}'` reports `'ss'`, not a stray `s`.
    fn parse_conversion_flag(&mut self) -> Result<ConversionFlag, LexicalError> {
        use FStringErrorType::*;
        let location = self.get_pos();

        if let Some(c) = self.peek().copied() {
            if identifier_start(c) {
                let mut name = String::new();
                while let Some(c) = self.peek().copied().filter(|c| identifier_continue(*c)) {
                    name.push(c);
                    self.next_char();
                }
                return match name.as_str() {
                    "s" => Ok(ConversionFlag::Str),
                    "r" => Ok(ConversionFlag::Repr),
                    "a" => Ok(ConversionFlag::Ascii),
                    _ => Err(FStringError::new(InvalidConversionCharacter(name), location).into()),
                };
            }

            // No NAME token follows the `!`. CPython distinguishes a missing
            // conversion (`!}` / `!:`) from one that is merely separated from
            // its `!` by whitespace (`! s`).
            while self.peek().copied().is_some_and(field_whitespace) {
                self.next_char();
            }
            let error = match self.peek() {
                Some(c) if identifier_start(*c) => ConversionNotAdjacent,
                Some(':' | '}') | None => MissingConversionCharacter,
                Some(_) => InvalidConversionFlag,
            };
            return Err(FStringError::new(error, location).into());
        }

        Err(FStringError::new(UnclosedLbrace, location).into())
    }

    /// Skip whitespace following a conversion flag.
    ///
    /// The tokenizer runs before the parser, so whitespace between the
    /// conversion `NAME` and the format spec / closing brace is insignificant
    /// (`f"{3!s  }"`).
    fn skip_field_whitespace(&mut self) {
        while self.peek().copied().is_some_and(field_whitespace) {
            self.next_char();
        }
    }

    fn parse_field(&mut self, nested: u8) -> Result<Field, LexicalError> {
        use FStringErrorType::*;

<<<<<<< HEAD
        if nested >= MAX_NESTED_FIELDS {
=======
        // CPython allows the outer replacement field plus two nested fields in
        // a format spec (`f"{value:{width:{0}}}"`); the fourth level is
        // rejected (Parser/lexer/state.h: MAX_EXPR_NESTING == 3).
        if nested >= 3 {
>>>>>>> main
            return Err(FStringError::new(ExpressionNestedTooDeeply, self.get_pos()).into());
        }

        let mut expression = String::new();
        let mut spec: Option<Box<Expr>> = None;
        let mut delimiters = Vec::new();
        let mut conversion = ConversionFlag::None;
        let mut self_documenting = false;
        let mut trailing_seq = String::new();
        let location = self.get_pos();

        while let Some(ch) = self.next_char() {
            match ch {
                // can be integrated better with the remaining code, but as a starting point ok
                // in general I would do here a tokenizing of the fstrings to omit this peeking.
                '!' | '=' | '>' | '<' if self.peek() == Some(&'=') => {
                    expression.push(ch);
                    expression.push('=');
                    self.next_char();
                }
                '!' if delimiters.is_empty() && self.peek() != Some(&'=') => {
                    if blank_expression(&expression) {
                        return Err(FStringError::new(EmptyExpression('!'), self.get_pos()).into());
                    }

                    conversion = self.parse_conversion_flag()?;

                    // Whitespace between the conversion and the format spec
                    // or closing brace is insignificant (`f"{3!s  }"`).
                    self.skip_field_whitespace();
                    match self.peek() {
                        Some('}' | ':') => {}
                        Some(_) => {
                            return Err(
                                FStringError::new(ExpectedColonOrRbrace, self.get_pos()).into()
                            );
                        }
                        None => {
                            return Err(FStringError::new(UnclosedLbrace, self.get_pos()).into());
                        }
                    }
                }

                // match a python 3.8 self documenting expression
                // format '{' PYTHON_EXPRESSION '=' FORMAT_SPECIFIER? '}'
                '=' if self.peek() != Some(&'=') && delimiters.is_empty() => {
                    if blank_expression(&expression) {
                        return Err(FStringError::new(EmptyExpression('='), self.get_pos()).into());
                    }
                    self_documenting = true;
                }

                ':' if delimiters.is_empty() => {
                    if blank_expression(&expression) {
                        return Err(FStringError::new(EmptyExpression(':'), self.get_pos()).into());
                    }
                    // A top-level `:` is the format-spec separator, so a
                    // lambda header directly before it can never be complete:
                    // CPython reports the missing parentheses instead of
                    // handing the colon to the format spec.
                    if has_top_level_lambda(&expression) {
                        return Err(
                            FStringError::new(LambdaWithoutParentheses, self.get_pos()).into()
                        );
                    }
                    let parsed_spec = self.parse_spec(nested)?;

                    spec = Some(Box::new(
                        self.expr(
                            ast::ExprJoinedStr {
                                values: parsed_spec,
                                range: self.range(),
                            }
                            .into(),
                        ),
                    ));
                }
                '(' | '{' | '[' => {
                    expression.push(ch);
                    delimiters.push(ch);
                }
                ')' => {
                    let last_delim = delimiters.pop();
                    match last_delim {
                        Some('(') => {
                            expression.push(ch);
                        }
                        Some(c) => {
                            return Err(FStringError::new(
                                MismatchedDelimiter(c, ')'),
                                self.get_pos(),
                            )
                            .into());
                        }
                        None => {
                            return Err(FStringError::new(Unmatched(')'), self.get_pos()).into());
                        }
                    }
                }
                ']' => {
                    let last_delim = delimiters.pop();
                    match last_delim {
                        Some('[') => {
                            expression.push(ch);
                        }
                        Some(c) => {
                            return Err(FStringError::new(
                                MismatchedDelimiter(c, ']'),
                                self.get_pos(),
                            )
                            .into());
                        }
                        None => {
                            return Err(FStringError::new(Unmatched(']'), self.get_pos()).into());
                        }
                    }
                }
                '}' if !delimiters.is_empty() => {
                    let last_delim = delimiters.pop();
                    match last_delim {
                        Some('{') => {
                            expression.push(ch);
                        }
                        Some(c) => {
                            return Err(FStringError::new(
                                MismatchedDelimiter(c, '}'),
                                self.get_pos(),
                            )
                            .into());
                        }
                        None => {}
                    }
                }
                '}' => {
                    if blank_expression(&expression) {
                        return Err(FStringError::new(EmptyExpression('}'), self.get_pos()).into());
                    }

                    return Ok(Field {
                        expression,
                        location,
                        conversion,
                        format_spec: spec,
                        self_documenting,
                        trailing: trailing_seq,
                        end: self.get_pos(),
                    });
                }
                '"' | '\'' => {
                    expression.push(ch);
                    crate::scan::scan_quoted_string(
                        self,
                        &mut expression,
                        ch,
                        crate::scan::ScanErrorKind::FString,
                        0,
                    )?;
                }
                ch if self_documenting && field_whitespace(ch) => {
                    // Whitespace after the debug `=` is preserved in the
                    // reconstructed source text (`f'{1 =\t}'`).
                    trailing_seq.push(ch);
                }
                '\\' if self_documenting => {
                    // An explicit line continuation after the debug `=` is
                    // part of the debug text, not the interpolation expression.
                    trailing_seq.push(ch);
                    match self.next_char() {
                        Some(next) => trailing_seq.push(next),
                        None => {
                            return Err(
                                FStringError::new(UnterminatedString, self.get_pos()).into()
                            );
                        }
                    }
                }
                '#' if self_documenting => {
                    // A comment after the debug `=` is dropped from the debug
                    // text; the newline that ends it stays.
                    loop {
                        match self.next_char() {
                            Some('\n') => {
                                trailing_seq.push('\n');
                                break;
                            }
                            Some(_) => {}
                            None => {
                                return Err(
                                    FStringError::new(UnterminatedString, self.get_pos()).into()
                                );
                            }
                        }
                    }
                }
                '\\' => {
                    // PEP 701 permits backslashes in replacement fields, e.g.
                    // line continuations or escapes inside nested literals.
                    expression.push(ch);
                    match self.next_char() {
                        Some(next) => expression.push(next),
                        None => {
                            return Err(
                                FStringError::new(UnterminatedString, self.get_pos()).into()
                            );
                        }
                    }
                }
                '#' => {
                    // PEP 701 comments inside replacement fields. They can
                    // only be terminated by a newline; if the newline is
                    // missing the enclosing f-string is malformed.
                    expression.push(ch);
                    loop {
                        match self.next_char() {
                            Some(next) => {
                                expression.push(next);
                                if next == '\n' {
                                    break;
                                }
                            }
                            None => {
                                return Err(
                                    FStringError::new(UnclosedLbrace, self.get_pos()).into()
                                );
                            }
                        }
                    }
                }
                _ => {
                    if self_documenting {
                        return Err(FStringError::new(UnclosedLbrace, self.get_pos()).into());
                    }

                    expression.push(ch);
                }
            }
        }

        // The literal ended while this replacement field was still open. When
        // a format spec was already started the field cannot be closed; CPython
        // asks for either the closing brace or more spec text. Otherwise a
        // complete expression only needs its `}`, while an incomplete or
        // malformed one gets the same diagnostics as a closed field.
        if spec.is_some() {
            return Err(FStringError::new(ExpectedRbraceOrFormatSpec, self.get_pos()).into());
        }
        if blank_expression(&expression) {
            return Err(FStringError::new(UnclosedLbrace, self.get_pos()).into());
        }
        match parse_fstring_expr(&expression, location) {
            Ok(_) => Err(FStringError::new(UnclosedLbrace, self.get_pos()).into()),
            Err(error) => Err(fstring_expression_error(&expression, self.get_pos(), error)),
        }
    }

    fn parse_formatted_value(&mut self, nested: u8) -> Result<Vec<Expr>, LexicalError> {
        let field = self.parse_field(nested)?;
        self.formatted_value_exprs(field)
    }

    fn formatted_value_exprs(&self, field: Field) -> Result<Vec<Expr>, LexicalError> {
        let value = parse_fstring_expr(&field.expression, field.location)
            .map_err(|e| fstring_expression_error(&field.expression, field.location, e))?;

        if !field.self_documenting {
            Ok(vec![self.expr(
                ast::ExprFormattedValue {
                    value: Box::new(value),
                    conversion: field.conversion,
                    format_spec: field.format_spec,
                    range: self.range(),
                }
                .into(),
            )])
        } else {
            Ok(vec![
                self.expr(
                    ast::ExprConstant {
                        value: Constant::Str(field.expression.to_owned() + "="),
                        kind: None,
                        range: self.range(),
                    }
                    .into(),
                ),
                self.expr(
                    ast::ExprConstant {
                        value: field.trailing.into(),
                        kind: None,
                        range: self.range(),
                    }
                    .into(),
                ),
                self.expr(
                    ast::ExprFormattedValue {
                        value: Box::new(value),
                        conversion: if field.conversion == ConversionFlag::None
                            && field.format_spec.is_none()
                        {
                            ConversionFlag::Repr
                        } else {
                            field.conversion
                        },
                        format_spec: field.format_spec,
                        range: self.range(),
                    }
                    .into(),
                ),
            ])
        }
    }

    fn parse_spec(&mut self, nested: u8) -> Result<Vec<Expr>, LexicalError> {
        let mut spec_constructor = Vec::new();
        let mut constant_piece = String::new();
        while let Some(&next) = self.peek() {
            match next {
                '{' => {
                    if !constant_piece.is_empty() {
                        spec_constructor.push(
                            self.expr(
                                ast::ExprConstant {
                                    value: std::mem::take(&mut constant_piece).into(),
                                    kind: None,
                                    range: self.range(),
                                }
                                .into(),
                            ),
                        );
                    }
                    // Inside a format spec a `{...}` is itself a replacement
                    // field whose body is an ordinary expression. Parsing it
                    // with `parse_field` (rather than re-entering f-string
                    // literal parsing) handles PEP 701 quote reuse, e.g.
                    // f"{x:{"^10"}}".
                    self.next_char();
                    let field = self.parse_field(nested + 1)?;
                    let value =
                        parse_fstring_expr(&field.expression, field.location).map_err(|e| {
                            fstring_expression_error(&field.expression, field.location, e)
                        })?;
                    spec_constructor.push(
                        self.expr(
                            ast::ExprFormattedValue {
                                value: Box::new(value),
                                conversion: field.conversion,
                                format_spec: field.format_spec,
                                range: self.range(),
                            }
                            .into(),
                        ),
                    );
                    continue;
                }
                '}' => {
                    break;
                }
                // Format-spec text is escape-decoded for non-raw f/t-strings,
                // exactly like the literal parts (`f'{x:\n}'`). A backslash
                // before a brace stays literal and does not hide the field.
                '\\' if !self.kind.is_raw() => {
                    self.next_char();
                    match self.peek() {
                        Some('{') | Some('}') => constant_piece.push('\\'),
                        Some(_) => constant_piece.push_str(&self.parse_escaped_char()?),
                        None => constant_piece.push('\\'),
                    }
                    continue;
                }
                _ => {
                    constant_piece.push(next);
                }
            }
            self.next_char();
        }
        if !constant_piece.is_empty() {
            spec_constructor.push(
                self.expr(
                    ast::ExprConstant {
                        value: std::mem::take(&mut constant_piece).into(),
                        kind: None,
                        range: self.range(),
                    }
                    .into(),
                ),
            );
        }
        Ok(spec_constructor)
    }

    fn parse_template(&mut self) -> Result<TemplateString, LexicalError> {
        use FStringErrorType::*;
        let mut part_start = self.get_pos();
        let mut strings = vec![TemplateConstant {
            value: String::new(),
            range: TextRange::empty(part_start),
        }];
        let mut interpolations = Vec::new();

        while let Some(&ch) = self.peek() {
            match ch {
                '{' => {
                    self.next_char();
                    if let Some('{') = self.peek() {
                        self.next_char();
                        strings
                            .last_mut()
                            .expect("template always starts with a string part")
                            .value
                            .push('{');
                        continue;
                    }
                    let brace_start = self.get_pos() - TextSize::from(1);
                    if let Some(last) = strings.last_mut() {
                        last.range = TextRange::new(part_start, brace_start);
                    }
                    let field = self.parse_field(0)?;
                    if field.self_documenting {
                        let last = strings
                            .last_mut()
                            .expect("template always starts with a string part");
                        last.value.push_str(&field.expression);
                        last.value.push('=');
                        last.value.push_str(&field.trailing);
                    }
                    let interpolation = self.template_interpolation(field, brace_start)?;
                    interpolations.push(interpolation);
                    part_start = self.get_pos();
                    strings.push(TemplateConstant {
                        value: String::new(),
                        range: TextRange::empty(part_start),
                    });
                }
                '}' => {
                    self.next_char();
                    if let Some('}') = self.peek() {
                        self.next_char();
                        strings
                            .last_mut()
                            .expect("template always starts with a string part")
                            .value
                            .push('}');
                    } else {
                        return Err(FStringError::new(SingleRbrace, self.get_pos()).into());
                    }
                }
                '\\' if !self.kind.is_raw() => {
                    self.next_char();
                    if let Some('{' | '}') = self.peek() {
                        strings
                            .last_mut()
                            .expect("template always starts with a string part")
                            .value
                            .push('\\');
                    } else {
                        let escaped = self.parse_escaped_char()?;
                        strings
                            .last_mut()
                            .expect("template always starts with a string part")
                            .value
                            .push_str(&escaped);
                    }
                }
                _ => {
                    strings
                        .last_mut()
                        .expect("template always starts with a string part")
                        .value
                        .push(ch);
                    self.next_char();
                }
            }
        }

        if let Some(last) = strings.last_mut() {
            last.range = TextRange::new(part_start, self.get_pos());
        }

        Ok(TemplateString {
            strings,
            interpolations,
            range: self.range(),
            raw: self.kind.is_raw(),
        })
    }

    fn template_interpolation(
        &self,
        field: Field,
        brace_start: TextSize,
    ) -> Result<Interpolation, LexicalError> {
        use FStringErrorType::*;
        let value = parse_fstring_expr(&field.expression, field.location)
            .map_err(|e| FStringError::new(InvalidExpression(Box::new(e.error)), field.location))?;

        let expression_range =
            TextRange::new(field.location, field.location + field.expression.text_len());

        let conversion = if field.self_documenting
            && field.conversion == ConversionFlag::None
            && field.format_spec.is_none()
        {
            ConversionFlag::Repr
        } else {
            field.conversion
        };

        Ok(Interpolation {
            value: Box::new(value),
            expression: field.expression,
            conversion,
            format_spec: field.format_spec,
            self_documenting: field.self_documenting,
            range: TextRange::new(brace_start, field.end),
            expression_range,
        })
    }

    fn parse_fstring(&mut self, nested: u8) -> Result<Vec<Expr>, LexicalError> {
        use FStringErrorType::*;

<<<<<<< HEAD
        if nested >= MAX_NESTED_FIELDS {
=======
        if nested >= 3 {
>>>>>>> main
            return Err(FStringError::new(ExpressionNestedTooDeeply, self.get_pos()).into());
        }

        let mut content = String::new();
        let mut values = vec![];

        while let Some(&ch) = self.peek() {
            match ch {
                '{' => {
                    self.next_char();
                    if nested == 0 {
                        match self.peek() {
                            Some('{') => {
                                self.next_char();
                                content.push('{');
                                continue;
                            }
                            None => {
                                return Err(FStringError::new(UnclosedLbrace, self.get_pos()).into())
                            }
                            _ => {}
                        }
                    }
                    if !content.is_empty() {
                        values.push(
                            self.expr(
                                ast::ExprConstant {
                                    value: std::mem::take(&mut content).into(),
                                    kind: None,
                                    range: self.range(),
                                }
                                .into(),
                            ),
                        );
                    }

                    let parsed_values = self.parse_formatted_value(nested)?;
                    values.extend(parsed_values);
                }
                '}' => {
                    if nested > 0 {
                        break;
                    }
                    self.next_char();
                    if let Some('}') = self.peek() {
                        self.next_char();
                        content.push('}');
                    } else {
                        return Err(FStringError::new(SingleRbrace, self.get_pos()).into());
                    }
                }
                '\\' if !self.kind.is_raw() => {
                    self.next_char();
                    if let Some('{' | '}') = self.peek() {
                        content.push('\\');
                    } else {
                        content.push_str(&self.parse_escaped_char()?);
                    }
                }
                _ => {
                    content.push(ch);
                    self.next_char();
                }
            }
        }

        if !content.is_empty() {
            values.push(
                self.expr(
                    ast::ExprConstant {
                        value: content.into(),
                        kind: None,
                        range: self.range(),
                    }
                    .into(),
                ),
            )
        }

        Ok(values)
    }

    fn parse_bytes(&mut self) -> Result<Expr, LexicalError> {
        let mut content = String::new();
        while let Some(ch) = self.next_char() {
            match ch {
                '\\' if !self.kind.is_raw() => {
                    content.push_str(&self.parse_escaped_char()?);
                }
                ch => {
                    if !ch.is_ascii() {
                        return Err(LexicalError::new(
                            LexicalErrorType::OtherError(
                                "bytes can only contain ASCII literal characters".to_string(),
                            ),
                            self.get_pos(),
                        ));
                    }
                    content.push(ch);
                }
            }
        }

        Ok(self.expr(
            ast::ExprConstant {
                value: Constant::Bytes(content.chars().map(|c| c as u8).collect()),
                kind: None,
                range: self.range(),
            }
            .into(),
        ))
    }

    fn parse_string(&mut self) -> Result<Expr, LexicalError> {
        let mut content = String::new();
        while let Some(ch) = self.next_char() {
            match ch {
                '\\' if !self.kind.is_raw() => {
                    content.push_str(&self.parse_escaped_char()?);
                }
                ch => content.push(ch),
            }
        }
        Ok(self.expr(
            ast::ExprConstant {
                value: Constant::Str(content),
                kind: self.kind.is_unicode().then(|| "u".to_string()),
                range: self.range(),
            }
            .into(),
        ))
    }

    fn parse(&mut self) -> Result<Vec<Expr>, LexicalError> {
        if self.kind.is_any_fstring() {
            self.parse_fstring(0)
        } else if self.kind.is_any_bytes() {
            self.parse_bytes().map(|expr| vec![expr])
        } else {
            self.parse_string().map(|expr| vec![expr])
        }
    }
}

impl<'a> crate::scan::CharCursor for StringParser<'a> {
    fn advance(&mut self) -> Option<char> {
        StringParser::next_char(self)
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        let mut chars = self.chars.clone();
        for _ in 0..n {
            chars.next()?;
        }
        chars.next()
    }

    fn position(&self) -> TextSize {
        StringParser::get_pos(self)
    }
}

/// Re-parse the literal group covered by `range` (already known to contain at
/// least one template literal) and merge adjacent template literals according
/// to PEP 750's implicit-concatenation rules.
pub(crate) fn parse_template_group(
    source: &str,
    range: TextRange,
) -> Result<TemplateString, LexicalError> {
    let slice = source
        .get(range.start().to_usize()..range.end().to_usize())
        .ok_or(LexicalError {
            error: LexicalErrorType::TemplateError(TemplateErrorType::UnexpectedToken),
            location: range.start(),
        })?;
    let mut literals = Vec::new();

    for result in crate::lexer::lex_starts_at(slice, crate::Mode::Expression, range.start()) {
        let (tok, tok_range) = result?;
        match tok {
            Tok::String {
                value,
                kind,
                triple_quoted,
            } => {
                if !kind.is_any_tstring() {
                    return Err(LexicalError {
                        error: LexicalErrorType::TemplateError(
                            TemplateErrorType::MixedConcatenation,
                        ),
                        location: tok_range.start(),
                    });
                }
                literals.push(
                    StringParser::new(
                        &value,
                        kind,
                        triple_quoted,
                        tok_range.start(),
                        tok_range.end(),
                    )
                    .parse_template()?,
                );
            }
            Tok::Newline | Tok::EndOfFile => {}
            #[cfg(feature = "full-lexer")]
            Tok::NonLogicalNewline | Tok::Comment(_) => {}
            _ => {
                return Err(LexicalError {
                    error: LexicalErrorType::TemplateError(TemplateErrorType::UnexpectedToken),
                    location: tok_range.start(),
                });
            }
        }
    }

    merge_template_strings(literals)
}

fn merge_template_strings(
    mut literals: Vec<TemplateString>,
) -> Result<TemplateString, LexicalError> {
    if literals.is_empty() {
        return Err(LexicalError {
            error: LexicalErrorType::TemplateError(TemplateErrorType::UnexpectedToken),
            location: TextSize::from(0),
        });
    }
    if literals.len() == 1 {
        return Ok(literals.pop().expect("checked length"));
    }

    let range = TextRange::new(
        literals[0].range.start(),
        literals[literals.len() - 1].range.end(),
    );
    let raw = literals.iter().all(|literal| literal.raw);
    let mut strings: Vec<TemplateConstant> = Vec::new();
    let mut interpolations = Vec::new();

    for literal in literals {
        let mut parts = literal.strings.into_iter();
        if let Some(first) = parts.next() {
            if let Some(last) = strings.last_mut() {
                last.value.push_str(&first.value);
                last.range = TextRange::new(last.range.start(), first.range.end());
            } else {
                strings.push(first);
            }
        }
        strings.extend(parts);
        interpolations.extend(literal.interpolations);
    }

    Ok(TemplateString {
        strings,
        interpolations,
        range,
        raw,
    })
}

fn parse_fstring_expr(source: &str, location: TextSize) -> Result<Expr, ParseError> {
    let fstring_body = format!("({source})");
    let start = location - TextSize::from(1);
    ast::Expr::parse_starts_at(&fstring_body, "<fstring>", start)
}

fn parse_string(
    source: &str,
    kind: StringKind,
    triple_quoted: bool,
    start: TextSize,
    end: TextSize,
) -> Result<Vec<Expr>, LexicalError> {
    StringParser::new(source, kind, triple_quoted, start, end).parse()
}

pub(crate) fn parse_strings(
    values: Vec<(TextSize, (String, StringKind, bool), TextSize)>,
) -> Result<Expr, LexicalError> {
    // Preserve the initial location and kind.
    let initial_start = values[0].0;
    let last_end = values.last().unwrap().2;
    let initial_kind = (values[0].1 .1 == StringKind::Unicode).then(|| "u".to_owned());

    if values
        .iter()
        .any(|(_, (_, kind, ..), _)| kind.is_any_tstring())
    {
        // PEP 750: template strings may be implicitly concatenated with other
        // template strings, but never with `str`, bytes or f-string literals.
        if let Some(mixed_start) = values
            .iter()
            .find(|(_, (_, kind, _), _)| !kind.is_any_tstring())
            .map(|(start, _, _)| *start)
        {
            return Err(LexicalError {
                error: LexicalErrorType::TemplateError(TemplateErrorType::MixedConcatenation),
                location: mixed_start,
            });
        }

        let range = TextRange::new(initial_start, last_end);
        return Ok(ast::Expr::Name(ast::ExprName {
            id: template_placeholder_id(range).into(),
            ctx: ast::ExprContext::Load,
            range,
        }));
    }

    let has_fstring = values
        .iter()
        .any(|(_, (_, kind, ..), _)| kind.is_any_fstring());
    let num_bytes = values
        .iter()
        .filter(|(_, (_, kind, ..), _)| kind.is_any_bytes())
        .count();
    let has_bytes = num_bytes > 0;

    if has_bytes && num_bytes < values.len() {
        return Err(LexicalError {
            error: LexicalErrorType::OtherError(
                "cannot mix bytes and nonbytes literals".to_owned(),
            ),
            location: initial_start,
        });
    }

    if has_bytes {
        let mut content: Vec<u8> = vec![];
        for (start, (source, kind, triple_quoted), end) in values {
            for value in parse_string(&source, kind, triple_quoted, start, end)? {
                match value {
                    Expr::Constant(ast::ExprConstant {
                        value: Constant::Bytes(value),
                        ..
                    }) => content.extend(value),
                    _ => unreachable!("Unexpected non-bytes expression."),
                }
            }
        }
        return Ok(ast::ExprConstant {
            value: Constant::Bytes(content),
            kind: None,
            range: TextRange::new(initial_start, last_end),
        }
        .into());
    }

    if !has_fstring {
        let mut content: Vec<String> = vec![];
        for (start, (source, kind, triple_quoted), end) in values {
            for value in parse_string(&source, kind, triple_quoted, start, end)? {
                match value {
                    Expr::Constant(ast::ExprConstant {
                        value: Constant::Str(value),
                        ..
                    }) => content.push(value),
                    _ => unreachable!("Unexpected non-string expression."),
                }
            }
        }
        return Ok(ast::ExprConstant {
            value: Constant::Str(content.join("")),
            kind: initial_kind,
            range: TextRange::new(initial_start, last_end),
        }
        .into());
    }

    // De-duplicate adjacent constants.
    let mut deduped: Vec<Expr> = vec![];
    let mut current: Vec<String> = vec![];

    let take_current = |current: &mut Vec<String>| -> Expr {
        Expr::Constant(ast::ExprConstant {
            value: Constant::Str(current.drain(..).join("")),
            kind: initial_kind.clone(),
            range: TextRange::new(initial_start, last_end),
        })
    };

    for (start, (source, kind, triple_quoted), end) in values {
        for value in parse_string(&source, kind, triple_quoted, start, end)? {
            match value {
                Expr::FormattedValue { .. } => {
                    if !current.is_empty() {
                        deduped.push(take_current(&mut current));
                    }
                    deduped.push(value)
                }
                Expr::Constant(ast::ExprConstant {
                    value: Constant::Str(value),
                    ..
                }) => current.push(value),
                _ => unreachable!("Unexpected non-string expression."),
            }
        }
    }
    if !current.is_empty() {
        deduped.push(take_current(&mut current));
    }

    Ok(Expr::JoinedStr(ast::ExprJoinedStr {
        values: deduped,
        range: TextRange::new(initial_start, last_end),
    }))
}

// TODO: consolidate these with ParseError
/// An error that occurred during parsing of an f-string.
#[derive(Debug, PartialEq)]
struct FStringError {
    /// The type of error that occurred.
    pub error: FStringErrorType,
    /// The location of the error.
    pub location: TextSize,
}

impl FStringError {
    /// Creates a new `FStringError` with the given error type and location.
    pub fn new(error: FStringErrorType, location: TextSize) -> Self {
        Self { error, location }
    }
}

impl From<FStringError> for LexicalError {
    fn from(err: FStringError) -> Self {
        LexicalError {
            error: LexicalErrorType::FStringError(err.error),
            location: err.location,
        }
    }
}

/// Represents the different types of errors that can occur during parsing of an f-string.
#[derive(Clone, Debug, PartialEq)]
pub enum FStringErrorType {
    /// Expected a right brace after an opened left brace.
    UnclosedLbrace,
    /// Expected a right brace, or the continuation of a format spec.
    ExpectedRbraceOrFormatSpec,
    /// Expected the replacement field to end after its expression.
    ExpectedFieldEnd,
    /// Expected an expression after the opening left brace.
    ExpectedValidExpression,
    /// A `lambda` was used as the field expression without parentheses.
    LambdaWithoutParentheses,
    /// Expected a left brace after an ending right brace.
    UnopenedRbrace,
    /// Expected a right brace after a conversion flag.
    ExpectedRbrace,
    /// Expected `:` or `}` after a conversion flag.
    ExpectedColonOrRbrace,
    /// The conversion flag's identifier is not one of `s`, `r`, or `a`.
    InvalidConversionCharacter(String),
    /// No identifier followed the `!` of a conversion flag.
    MissingConversionCharacter,
    /// The conversion identifier was separated from its `!` by whitespace.
    ConversionNotAdjacent,
    /// An error occurred while parsing an f-string expression.
    InvalidExpression(Box<ParseErrorType>),
    /// An invalid conversion flag was encountered.
    InvalidConversionFlag,
    /// An empty expression was encountered; the payload is the character
    /// that ended/terminated the field (`}`, `!`, `:`, or `=`).
    EmptyExpression(char),
    /// An opening delimiter was not closed properly.
    MismatchedDelimiter(char, char),
    /// Too many nested expressions in an f-string.
    ExpressionNestedTooDeeply,
    /// The f-string expression cannot include the given character.
    ExpressionCannotInclude(char),
    /// A single right brace was encountered.
    SingleRbrace,
    /// A closing delimiter was not opened properly.
    Unmatched(char),
    // TODO: Test this case.
    /// Unterminated string.
    UnterminatedString,
    /// Unterminated triple-quoted f-string literal (detected at end of input).
    UnterminatedTripleQuotedString,
}

impl std::fmt::Display for FStringErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        use FStringErrorType::*;
        match self {
            UnclosedLbrace => write!(f, "expecting '}}'"),
            ExpectedRbraceOrFormatSpec => write!(f, "expecting '}}', or format specs"),
            ExpectedFieldEnd => write!(f, "expecting '=', or '!', or ':', or '}}'"),
            ExpectedValidExpression => write!(f, "expecting a valid expression after '{{'"),
            LambdaWithoutParentheses => {
                write!(f, "lambda expressions are not allowed without parentheses")
            }
            UnopenedRbrace => write!(f, "Unopened '}}'"),
            ExpectedRbrace => write!(f, "Expected '}}' after conversion flag."),
            ExpectedColonOrRbrace => write!(f, "expecting ':' or '}}'"),
            InvalidConversionCharacter(name) => write!(
                f,
                "invalid conversion character '{name}': expected 's', 'r', or 'a'"
            ),
            MissingConversionCharacter => write!(f, "missing conversion character"),
            ConversionNotAdjacent => {
                write!(
                    f,
                    "conversion type must come right after the exclamation mark"
                )
            }
            InvalidExpression(error) => {
                write!(f, "{error}")
            }
            InvalidConversionFlag => write!(f, "invalid conversion character"),
            EmptyExpression(terminator) => {
                write!(f, "valid expression required before '{terminator}'")
            }
            MismatchedDelimiter(first, second) => write!(
                f,
                "closing parenthesis '{second}' does not match opening parenthesis '{first}'"
            ),
            SingleRbrace => write!(f, "single '}}' is not allowed"),
            Unmatched(delim) => write!(f, "unmatched '{delim}'"),
            ExpressionNestedTooDeeply => {
                write!(f, "expressions nested too deeply")
            }
            UnterminatedString => {
                write!(f, "unterminated string")
            }
            UnterminatedTripleQuotedString => {
                write!(f, "unterminated triple-quoted f-string literal")
            }
            ExpressionCannotInclude(c) => {
                if *c == '\\' {
                    write!(f, "f-string expression part cannot include a backslash")
                } else {
                    write!(f, "f-string expression part cannot include '{c}'s")
                }
            }
        }
    }
}

impl From<FStringError> for LalrpopError<TextSize, Tok, LexicalError> {
    fn from(err: FStringError) -> Self {
        lalrpop_util::ParseError::User {
            error: LexicalError {
                error: LexicalErrorType::FStringError(err.error),
                location: err.location,
            },
        }
    }
}

#[cfg(any())]
mod tests {
    use super::*;
    use crate::{ast, Parse};

    fn parse_fstring(source: &str) -> Result<Vec<Expr>, LexicalError> {
        StringParser::new(
            source,
            StringKind::FString,
            false,
            TextSize::default(),
            TextSize::default() + source.text_len() + TextSize::from(3), // 3 for prefix and quotes
        )
        .parse()
    }

    #[test]
    fn test_parse_fstring() {
        let source = "{a}{ b }{{foo}}";
        let parse_ast = parse_fstring(source).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_nested_spec() {
        let source = "{foo:{spec}}";
        let parse_ast = parse_fstring(source).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_not_nested_spec() {
        let source = "{foo:spec}";
        let parse_ast = parse_fstring(source).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_empty_fstring() {
        insta::assert_debug_snapshot!(parse_fstring("").unwrap());
    }

    #[test]
    fn test_fstring_parse_self_documenting_base() {
        let src = "{user=}";
        let parse_ast = parse_fstring(src).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_parse_self_documenting_base_more() {
        let src = "mix {user=} with text and {second=}";
        let parse_ast = parse_fstring(src).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_parse_self_documenting_format() {
        let src = "{user=:>10}";
        let parse_ast = parse_fstring(src).unwrap();

        insta::assert_debug_snapshot!(parse_ast);
    }

    fn parse_fstring_error(source: &str) -> FStringErrorType {
        parse_fstring(source)
            .map_err(|e| match e.error {
                LexicalErrorType::FStringError(e) => e,
                e => unreachable!("Expected FStringError: {:?}", e),
            })
            .expect_err("Expected error")
    }

    #[test]
    fn test_parse_invalid_fstring() {
        use FStringErrorType::*;
        assert_eq!(parse_fstring_error("{5!a"), UnclosedLbrace);
        assert_eq!(
            parse_fstring_error("{5!a1}"),
            InvalidConversionCharacter("a1".to_owned())
        );
        assert_eq!(parse_fstring_error("{5!"), UnclosedLbrace);
        assert_eq!(parse_fstring_error("abc{!a 'cat'}"), EmptyExpression('!'));
        assert_eq!(parse_fstring_error("{!a"), EmptyExpression('!'));
        assert_eq!(parse_fstring_error("{ !a}"), EmptyExpression('!'));

        assert_eq!(parse_fstring_error("{5!}"), MissingConversionCharacter);
        assert_eq!(parse_fstring_error("{5!:}"), MissingConversionCharacter);
        assert_eq!(parse_fstring_error("{5! s}"), ConversionNotAdjacent);
        assert_eq!(
            parse_fstring_error("{5!x}"),
            InvalidConversionCharacter("x".to_owned())
        );
        assert_eq!(
            parse_fstring_error("{5!ss}"),
            InvalidConversionCharacter("ss".to_owned())
        );
        assert_eq!(parse_fstring_error("{5!3}"), InvalidConversionFlag);
        assert_eq!(parse_fstring_error("{5!s x}"), ExpectedColonOrRbrace);

        // CPython permits replacement fields nested two deep through format
        // specs (`MAX_EXPR_NESTING`); only a third nesting level is an error.
        assert!(parse_fstring("{a:{a:{b}}}").is_ok());
        assert_eq!(
<<<<<<< HEAD
            parse_fstring_error("{a:{a:{b:{c}}}}"),
=======
            parse_fstring_error("{a:{a:{a:{b}}}}"),
>>>>>>> main
            ExpressionNestedTooDeeply
        );

        assert_eq!(parse_fstring_error("{a:b}}"), SingleRbrace);
        assert_eq!(parse_fstring_error("}"), SingleRbrace);
        assert_eq!(parse_fstring_error("{a:{b}"), UnclosedLbrace);
        assert_eq!(parse_fstring_error("{"), UnclosedLbrace);

        assert_eq!(parse_fstring_error("{}"), EmptyExpression('}'));

        // TODO: check for InvalidExpression enum?
        assert!(parse_fstring("{class}").is_err());
    }

    #[test]
    fn test_parse_fstring_not_equals() {
        let source = "{1 != 2}";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_equals() {
        let source = "{42 == 42}";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_self_doc_prec_space() {
        let source = "{x   =}";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_self_doc_trailing_space() {
        let source = "{x=   }";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_yield_expr() {
        let source = "{yield}";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_fstring_escaped_brackets() {
        let source = "\\{{x\\}}";
        let parse_ast = parse_fstring(source).unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_string_concat() {
        let source = "'Hello ' 'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_u_string_concat_1() {
        let source = "'Hello ' u'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_u_string_concat_2() {
        let source = "u'Hello ' 'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_f_string_concat_1() {
        let source = "'Hello ' f'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_f_string_concat_2() {
        let source = "'Hello ' f'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_f_string_concat_3() {
        let source = "'Hello ' f'world{\"!\"}'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_u_f_string_concat_1() {
        let source = "u'Hello ' f'world'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_u_f_string_concat_2() {
        let source = "u'Hello ' f'world' '!'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_parse_string_triple_quotes_with_kind() {
        let source = "u'''Hello, world!'''";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_single_quoted_byte() {
        // single quote
        let source = r##"b'\x00\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b\x0c\r\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f !"#$%&\'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~\x7f\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff'"##;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_double_quoted_byte() {
        // double quote
        let source = r##"b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b\x0c\r\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~\x7f\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff""##;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_escape_char_in_byte_literal() {
        // backslash does not escape
        let source = r##"b"omkmok\Xaa""##; // spell-checker:ignore omkmok
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_raw_byte_literal_1() {
        let source = r"rb'\x1z'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_raw_byte_literal_2() {
        let source = r"rb'\\'";
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_escape_octet() {
        let source = r##"b'\43a\4\1234'"##;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_escaped_newline() {
        let source = r#"f"\n{x}""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_unescaped_newline() {
        let source = r#"f"""
{x}""""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_escaped_character() {
        let source = r#"f"\\{x}""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_raw_fstring() {
        let source = r#"rf"{x}""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_triple_quoted_raw_fstring() {
        let source = r#"rf"""{x}""""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    #[test]
    fn test_fstring_line_continuation() {
        let source = r#"rf"\
{x}""#;
        let parse_ast = ast::Suite::parse(source, "<test>").unwrap();
        insta::assert_debug_snapshot!(parse_ast);
    }

    macro_rules! test_aliases_parse {
        ($($name:ident: $alias:expr,)*) => {
        $(
            #[test]
            fn $name() {
                let source = format!(r#""\N{{{0}}}""#, $alias);
                let parse_ast = ast::Suite::parse(&source, "<test>").unwrap();
                insta::assert_debug_snapshot!(parse_ast);
            }
        )*
        }
    }

    test_aliases_parse! {
        test_backspace_alias: "BACKSPACE",
        test_bell_alias: "BEL",
        test_carriage_return_alias: "CARRIAGE RETURN",
        test_delete_alias: "DELETE",
        test_escape_alias: "ESCAPE",
        test_form_feed_alias: "FORM FEED",
        test_hts_alias: "HTS",
        test_character_tabulation_with_justification_alias: "CHARACTER TABULATION WITH JUSTIFICATION",
    }
}

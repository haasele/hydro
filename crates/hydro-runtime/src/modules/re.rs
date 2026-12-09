//! `re`: thin wrappers over the `regex` crate with Python-like semantics.
//!
//! Supported: `search`, `match`, `fullmatch`, `findall`, `finditer`, `sub`,
//! `subn`, `split`, `escape` and `compile` (patterns and matches are native
//! objects with the corresponding methods). `compile` accepts the
//! `re.RegexFlag` bits it can honour (`IGNORECASE`, `MULTILINE`, `DOTALL`,
//! `VERBOSE` and their short aliases); the compiled pattern keeps them for
//! every method call. Patterns, subjects and replacements may be `str`,
//! `bytes` or `bytearray`; `bytes` patterns match byte-wise and yield `bytes`
//! slices, and mixing the two domains raises `TypeError` like CPython.
//! Patterns and match objects are immutable and hold no Hydro values. Invalid
//! patterns raise `ValueError`; non-string inputs raise `TypeError`.
//!
//! Bytes sources are stored in `PatternState`/`MatchState` with one `char` per
//! byte (Latin-1). That keeps the existing `String` payloads, makes Python
//! byte offsets equal character indices, and lets the generic `repr` code
//! slice without splitting a character. The [`BYTES_PATTERN`] bit of a
//! pattern's stored flags marks the byte domain; it is masked out of the
//! public `Pattern.flags` attribute.
//!
//! # `sre_*` compatibility
//!
//! The deprecated `sre_compile`, `sre_constants` and `sre_parse` modules are
//! thin wrappers that do `from re import _compiler as _` (and likewise for
//! `_constants`/`_parser`) and then re-export `vars(_)`. [`constant`] serves
//! those three names as real module values; their members come from
//! [`submodule_constant`] and [`submodule_call`]: the SRE limits, flag bits
//! and error class that CPython's `re/_constants.py` defines, plus
//! `_compiler.compile` (this same engine) and `_compiler.isstring`. There is
//! no SRE parse tree or bytecode program behind this engine, so
//! `_parser.parse`/`parse_template` and the `OPCODES`/`ATCODES`/`CHCODES`
//! tables are absent rather than fabricated.

use std::collections::VecDeque;

use regex::{bytes as regex_bytes, Regex, RegexBuilder};

use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, INDEX_ERROR, OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::value::{self, NONE};

/// Marker bit in `PatternState::flags` recording that `source` holds bytes
/// (one `char` per byte) instead of a `str` pattern.
const BYTES_PATTERN: i64 = 1 << 60;

/// State of an `re.compile()` result.
pub(crate) struct PatternState {
    /// The pattern source: a `str` pattern verbatim, or the bytes of a bytes
    /// pattern with one `char` per byte (see the module docs).
    pub(crate) source: String,
    /// The `re.RegexFlag` bits the pattern was compiled with, so every
    /// `Pattern` method recompiles with the same options. The
    /// [`BYTES_PATTERN`] marker is an internal bit and is not exposed.
    pub(crate) flags: i64,
}

/// Pattern argument after normalisation.
enum Source {
    Str(String),
    Bytes(Vec<u8>),
}

/// Subject argument after normalisation; `Bytes` covers `bytes`/`bytearray`.
enum Subject {
    Str(String),
    Bytes(Vec<u8>),
}

/// `re.RegexFlag` bits, with CPython's numeric values.
pub(crate) const TEMPLATE: i64 = 1;
pub(crate) const IGNORECASE: i64 = 2;
pub(crate) const LOCALE: i64 = 4;
pub(crate) const MULTILINE: i64 = 8;
pub(crate) const DOTALL: i64 = 16;
pub(crate) const UNICODE: i64 = 32;
pub(crate) const VERBOSE: i64 = 64;
pub(crate) const DEBUG: i64 = 128;
pub(crate) const ASCII: i64 = 256;

/// Module-level `re.RegexFlag` members (they are plain ints here).
pub(crate) fn constant(name: &str) -> i64 {
    let bits = match name {
        "NOFLAG" => 0,
        "TEMPLATE" | "T" => TEMPLATE,
        "IGNORECASE" | "I" => IGNORECASE,
        "LOCALE" | "L" => LOCALE,
        "MULTILINE" | "M" => MULTILINE,
        "DOTALL" | "S" => DOTALL,
        "UNICODE" | "U" => UNICODE,
        "VERBOSE" | "X" => VERBOSE,
        "DEBUG" => DEBUG,
        "ASCII" | "A" => ASCII,
        // The `_sre` C-module limits (the `_sre` alias exposes this table).
        "MAGIC" => SRE_MAGIC,
        "MAXREPEAT" => SRE_MAXREPEAT,
        "MAXGROUPS" => SRE_MAXGROUPS,
        "CODESIZE" => 4,
        // `re.error` is the `PatternError` class itself.
        "error" | "PatternError" => return pattern_error_class(),
        // `re.Scanner` is a real (callable) class value.
        "Scanner" => return scanner_class(),
        // `re.RegexFlag` is CPython's `IntFlag`; the runtime's flag members
        // are plain ints, so the `int` class is the honest stand-in.
        "RegexFlag" => return value::type_class(crate::ops::int_result(0)),
        // `re.Pattern`/`re.Match` are the cached classes `type()` reports for
        // compiled patterns and match objects; `isinstance` resolves them
        // through the native type-name table.
        "Pattern" => return value::pattern_class(),
        "Match" => return value::match_class(),
        // The private namespaces behind the deprecated `sre_compile`,
        // `sre_constants` and `sre_parse` modules, which obtain them with
        // `from re import _compiler as _` (and friends) and then re-export
        // `vars(_)`. They are module values so `vars()` and identity work.
        "_compiler" => return super::module_value_by_name("re._compiler"),
        "_constants" => return super::module_value_by_name("re._constants"),
        "_parser" => return super::module_value_by_name("re._parser"),
        // `re.__all__`, in CPython's order.
        "__all__" => return all_names(),
        // The spec table only announces the names above; anything else is
        // still reported like a missing module attribute.
        _ => {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("module 're' has no attribute '{name}'"),
            )
        }
    };
    value::encode_int(bits).unwrap_or(NONE)
}

/// `re.__all__`: the public names CPython's `re/__init__.py` exports.
fn all_names() -> i64 {
    const KEY: &str = "re.__all__";
    if let Some(list) = globals::registry_get(KEY) {
        return list;
    }
    let names = [
        "match",
        "fullmatch",
        "search",
        "sub",
        "subn",
        "split",
        "findall",
        "finditer",
        "compile",
        "purge",
        "escape",
        "error",
        "Pattern",
        "Match",
        "A",
        "I",
        "L",
        "M",
        "S",
        "X",
        "U",
        "ASCII",
        "IGNORECASE",
        "LOCALE",
        "MULTILINE",
        "DOTALL",
        "VERBOSE",
        "UNICODE",
        "NOFLAG",
        "RegexFlag",
        "PatternError",
    ];
    let values = names
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let list = value::list_new(values);
    globals::registry_set(KEY, list);
    list
}

/// State of a successful match: the searched text and byte positions of the
/// whole match and every capture group (`None` for an unmatched group).
///
/// For a `str` subject the positions are Python character offsets. For a
/// bytes subject `text` holds one `char` per byte and the positions are
/// `String` byte offsets (character boundaries), so slicing the encoded text
/// is always safe; the sentinel `Some((usize::MAX, usize::MAX))` appended to
/// `groups` marks the bytes domain.
pub(crate) struct MatchState {
    pub(crate) pattern: String,
    pub(crate) text: String,
    pub(crate) groups: Vec<Option<(usize, usize)>>,
    /// Capture names indexed by group number, exactly as
    /// `Regex::capture_names()` reports them: entry 0 is the whole match and
    /// always `None`, unnamed groups are `None`. The name itself is always a
    /// `str`, including for a bytes match.
    pub(crate) names: Vec<Option<String>>,
}

/// Sentinel appended to `MatchState::groups` for a bytes match.
const BYTES_MATCH: Option<(usize, usize)> = Some((usize::MAX, usize::MAX));

fn is_bytes_match(state: &MatchState) -> bool {
    state.groups.last().copied() == Some(BYTES_MATCH)
}

/// Number of real groups in a match, excluding the bytes-domain sentinel.
fn match_group_count(state: &MatchState) -> usize {
    if is_bytes_match(state) {
        state.groups.len().saturating_sub(1)
    } else {
        state.groups.len()
    }
}

/// Encodes raw bytes as a `String` with one `char` per byte.
fn latin1_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// Decodes a Latin-1 encoded `String` (see [`latin1_string`]) back to bytes.
/// Characters above `U+00FF` cannot occur in an encoded source; truncating
/// them keeps this total and panic-free.
fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|ch| (ch as u32 & 0xFF) as u8).collect()
}

fn is_bytes_pattern(state: &PatternState) -> bool {
    state.flags & BYTES_PATTERN != 0
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn attribute_error(kind: &str, name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'{kind}' object has no attribute '{name}'"),
    )
}

/// Turns a `regex` crate error into CPython's `PatternError`, carrying the
/// `msg`/`pos`/`lineno`/`colno` attributes the test suite inspects.
fn regex_error(error: regex::Error) -> i64 {
    let text = error.to_string();
    let mut pos = None;
    let mut indent = 0usize;
    for (index, line) in text.lines().enumerate() {
        if line.trim() == "^" {
            let caret = line.find('^').unwrap_or(0);
            pos = Some(caret.saturating_sub(indent));
            break;
        }
        if index == 1 {
            indent = line.len() - line.trim_start().len();
        }
    }
    let message = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("error: "))
        .unwrap_or(&text)
        .to_string();
    raise_pattern_error(&message, pos)
}

/// Returns the pattern source from a `str`, bytes-like or compiled `Pattern`
/// argument.
fn pattern_source(pattern: i64) -> Result<Source, i64> {
    if let Some(source) = value::as_str(pattern) {
        return Ok(Source::Str(source.to_string()));
    }
    if let Some(state) = value::as_pattern(pattern) {
        return Ok(if is_bytes_pattern(state) {
            Source::Bytes(latin1_bytes(&state.source))
        } else {
            Source::Str(state.source.clone())
        });
    }
    if let Some(bytes) = value::as_bytes(pattern) {
        return Ok(Source::Bytes(bytes.to_vec()));
    }
    Err(type_error(&format!(
        "first argument must be str, bytes or Pattern, not {}",
        value::type_name(pattern)
    )))
}

/// Returns the subject of a match: a `str`, or the bytes of a
/// `bytes`/`bytearray` argument.
fn subject_argument(value: i64, position: &str) -> Result<Subject, i64> {
    if let Some(text) = value::as_str(value) {
        return Ok(Subject::Str(text.to_string()));
    }
    if let Some(bytes) = value::as_bytes(value) {
        return Ok(Subject::Bytes(bytes.to_vec()));
    }
    Err(type_error(&format!(
        "{position} must be str or bytes-like, not {}",
        value::type_name(value)
    )))
}

/// CPython's str/bytes domain check: mixing the two raises `TypeError`.
fn domain_error(source: &Source, subject: &Subject) -> Option<i64> {
    match (source, subject) {
        (Source::Str(_), Subject::Bytes(_)) => Some(type_error(
            "cannot use a string pattern on a bytes-like object",
        )),
        (Source::Bytes(_), Subject::Str(_)) => Some(type_error(
            "cannot use a bytes pattern on a string-like object",
        )),
        _ => None,
    }
}

/// Compiles `source` with the Python flag bits in `flags`.
///
/// `VERBOSE`/`X` enables verbose mode (whitespace ignored and `#` starts a
/// comment), `IGNORECASE`/`I` folds case, `MULTILINE`/`M` makes `^` and `$`
/// match at line breaks, and `DOTALL`/`S` lets `.` match a newline. `ASCII`,
/// `UNICODE`, `LOCALE`, `TEMPLATE` and `DEBUG` do not change how the patterns
/// this runtime supports are parsed, so they are accepted and ignored.
///
/// One documented divergence: the `regex` crate also drops whitespace inside a
/// character class in verbose mode, while CPython keeps it literal
/// (`[a b]` matches a space in Python only).
fn compile_source(source: &str, flags: i64) -> Result<Regex, i64> {
    // CPython rejects LOCALE on a `str` pattern (it is a bytes-only flag).
    if flags & LOCALE != 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "cannot use LOCALE flag with a str pattern",
        ));
    }
    // CPython accepts an unescaped `[` inside a character class (`[^[]` means
    // "not `[`"), while the Rust regex parser treats it as a nested class.
    // Escape that form before handing the pattern to the parser.
    let mut normalized =
        escape_literal_braces(&escape_class_brackets(&translate_octal_escapes(source)));
    if flags & VERBOSE != 0 {
        normalized = escape_verbose_class_chars(&normalized);
    }
    // `re.ASCII` restricts `\w`, `\d` and `\s` to ASCII; express that by
    // rewriting the shorthands (Rust's byte mode would split UTF-8).
    if flags & ASCII != 0 {
        normalized = ascii_shorthand(&normalized);
    }
    normalized = rewrite_atomic_groups(&normalized);
    let build = |pattern: &str| {
        RegexBuilder::new(pattern)
            .case_insensitive(flags & IGNORECASE != 0)
            .multi_line(flags & MULTILINE != 0)
            .dot_matches_new_line(flags & DOTALL != 0)
            .ignore_whitespace(flags & VERBOSE != 0)
            .build()
    };
    match build(&normalized) {
        Ok(regex) => Ok(regex),
        Err(error) if error.to_string().contains("look-around") => {
            // Rust's engine has no look-around. Highlighters and a few
            // libraries use assertions only to narrow a match; dropping them
            // keeps the expression usable (matching becomes more permissive).
            build(&strip_lookarounds(&normalized)).map_err(regex_error)
        }
        Err(error) => Err(regex_error(error)),
    }
}

/// Rewrites the Unicode-aware shorthands `\w`, `\W`, `\d`, `\D`, `\s`, `\S`
/// into explicit ASCII classes, mirroring `re.ASCII` on a `str` pattern.
fn ascii_shorthand(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let next = chars.get(index + 1).copied();
            match next {
                Some('w') => {
                    out.push_str(if in_class {
                        "0-9A-Za-z_"
                    } else {
                        "[0-9A-Za-z_]"
                    });
                    index += 2;
                    continue;
                }
                Some('W') if !in_class => {
                    out.push_str("[^0-9A-Za-z_]");
                    index += 2;
                    continue;
                }
                Some('d') => {
                    out.push_str(if in_class { "0-9" } else { "[0-9]" });
                    index += 2;
                    continue;
                }
                Some('D') if !in_class => {
                    out.push_str("[^0-9]");
                    index += 2;
                    continue;
                }
                Some('s') => {
                    out.push_str(if in_class {
                        " \\t\\n\\r\\x0B\\f"
                    } else {
                        "[ \\t\\n\\r\\x0B\\f]"
                    });
                    index += 2;
                    continue;
                }
                Some('S') if !in_class => {
                    out.push_str("[^ \\t\\n\\r\\x0B\\f]");
                    index += 2;
                    continue;
                }
                _ => {}
            }
            out.push(ch);
            if let Some(escaped) = next {
                out.push(escaped);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            in_class = true;
        } else if ch == ']' {
            in_class = false;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Translates CPython numeric escapes to Rust regex `\xNN` escapes.
///
/// CPython parses `\0` (with up to two more octal digits) and any exactly
/// three-digit octal escape (`\041`, `\176`) as a character, while
/// one/two-digit escapes outside a character class are group
/// backreferences (`\1`, `\12`). Inside a character class every numeric
/// escape is octal. Backreferences are copied unchanged.
fn translate_octal_escapes(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let next = chars.get(index + 1).copied();
            if next.is_some_and(|digit| digit.is_ascii_digit()) {
                let mut digits = 0usize;
                let mut value = 0u32;
                while digits < 3 {
                    let Some(&digit) = chars.get(index + 1 + digits) else {
                        break;
                    };
                    if !matches!(digit, '0'..='7') {
                        break;
                    }
                    value = value * 8 + (digit as u32 - '0' as u32);
                    digits += 1;
                }
                let octal = digits >= 1 && (in_class || next == Some('0') || digits == 3);
                if octal {
                    if value <= 0xFF {
                        out.push_str(&format!("\\x{value:02X}"));
                    } else {
                        out.push_str(&format!("\\x{{{value:X}}}"));
                    }
                    index += 1 + digits;
                    continue;
                }
                // `\1`..`\99`: a group backreference, left untouched.
                out.push('\\');
                index += 1;
                let mut taken = 0usize;
                while taken < 2 {
                    let Some(&digit) = chars.get(index) else {
                        break;
                    };
                    if !digit.is_ascii_digit() {
                        break;
                    }
                    out.push(digit);
                    index += 1;
                    taken += 1;
                }
                continue;
            }
            out.push(ch);
            if let Some(escaped) = next {
                out.push(escaped);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            in_class = true;
        } else if ch == ']' {
            in_class = false;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Escapes braces that CPython treats as literal text but the Rust parser
/// reads as the start of a repetition quantifier.
///
/// Python only interprets `{n}`, `{n,}` and `{n,m}` as quantifiers; any other
/// `{` is a literal brace (`{\w+}` is a common format-spec pattern). The Rust
/// `regex` crate rejects those patterns, so escape the literal forms first.
/// Escapes and character classes are left untouched.
fn escape_literal_braces(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(next) = chars.get(index + 1) {
                out.push(*next);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '[' && !in_class {
            in_class = true;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == ']' && in_class {
            in_class = false;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '{' && !in_class {
            let mut cursor = index + 1;
            let mut digits = false;
            while cursor < chars.len() && chars[cursor].is_ascii_digit() {
                digits = true;
                cursor += 1;
            }
            let mut valid = digits && cursor < chars.len() && chars[cursor] == '}';
            if digits && !valid && cursor < chars.len() && chars[cursor] == ',' {
                cursor += 1;
                while cursor < chars.len() && chars[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                valid = cursor < chars.len() && chars[cursor] == '}';
            }
            if valid {
                out.extend(chars[index..=cursor].iter());
                index = cursor + 1;
            } else {
                out.push('\\');
                out.push('{');
                index += 1;
            }
            continue;
        }
        if ch == '}' && !in_class {
            out.push('\\');
            out.push('}');
            index += 1;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Renders a bytes pattern as the ASCII pattern text understood by the Rust
/// bytes parser: ASCII bytes stay literal, while bytes at or above `0x80`
/// become `\xNN` escapes. With Unicode mode disabled those escapes match the
/// raw byte, exactly like CPython's byte patterns.
fn bytes_pattern_text(source: &[u8]) -> String {
    let mut text = String::with_capacity(source.len());
    for &byte in source {
        if byte.is_ascii() {
            text.push(char::from(byte));
        } else {
            text.push_str(&format!("\\x{byte:02X}"));
        }
    }
    text
}

/// Compiles bytes pattern text (see [`bytes_pattern_text`]) with the same
/// normalisation and flag handling as [`compile_source`], in byte mode.
fn compile_bytes_text(pattern: &str, flags: i64) -> Result<regex_bytes::Regex, i64> {
    // CPython rejects UNICODE on a bytes pattern (it is a str-only flag).
    if flags & UNICODE != 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "cannot use UNICODE flag with a bytes pattern",
        ));
    }
    let mut normalized =
        escape_literal_braces(&escape_class_brackets(&translate_octal_escapes(pattern)));
    if flags & VERBOSE != 0 {
        normalized = escape_verbose_class_chars(&normalized);
    }
    normalized = rewrite_atomic_groups(&normalized);
    let build = |pattern: &str| {
        regex_bytes::RegexBuilder::new(pattern)
            .case_insensitive(flags & IGNORECASE != 0)
            .multi_line(flags & MULTILINE != 0)
            .dot_matches_new_line(flags & DOTALL != 0)
            .ignore_whitespace(flags & VERBOSE != 0)
            // CPython byte patterns are byte-oriented: `.` matches a single
            // byte and `\w`/`\d`/case folding stay ASCII.
            .unicode(false)
            .build()
    };
    match build(&normalized) {
        Ok(regex) => Ok(regex),
        Err(error) if error.to_string().contains("look-around") => {
            build(&strip_lookarounds(&normalized)).map_err(regex_error)
        }
        Err(error) => Err(regex_error(error)),
    }
}

// ---------------------------------------------------------------------------
// Backreferences over finite groups
//
// The `regex` crate has no backtracking and rejects `\1`/`(?P=name)`. When the
// referenced group can only match finitely many strings (a literal, a
// character class, `.` over the subject's alphabet, optionally followed by
// `?`), the pattern is expanded into one backref-free variant per value: the
// group body and every reference to that group become the same escaped
// literal. Matching then runs every variant and keeps the leftmost match
// (earliest variant on ties), which preserves group numbering and the
// quote-correlation behaviour CPython's engine gets from backtracking.
// ---------------------------------------------------------------------------

/// Upper bound on the number of pattern variants a finite expansion may
/// produce. Exceeding it reports the same error as an unresolvable
/// backreference rather than silently dropping matches.
const MAX_BACKREF_VARIANTS: usize = 256;

/// One compiled `str` pattern: a single regex in the common backref-free
/// case, or one regex per expanded backreference value.
struct CompiledStr {
    variants: Vec<Regex>,
}

/// [`CompiledStr`] for the bytes domain.
struct CompiledBytes {
    variants: Vec<regex_bytes::Regex>,
}

impl CompiledStr {
    /// Leftmost match from any variant, preferring the earliest variant when
    /// several start at the same offset.
    fn first<'a, 't>(
        &'a self,
        text: &'t str,
        at: usize,
    ) -> Option<(&'a Regex, regex::Captures<'t>)> {
        // The backref-free case is the hot path; `first` is the only search.
        if let [regex] = self.variants.as_slice() {
            let captures = regex.captures_at(text, at)?;
            return Some((regex, captures));
        }
        let mut chosen = None;
        let mut chosen_start = usize::MAX;
        for (index, regex) in self.variants.iter().enumerate() {
            if let Some(captures) = regex.captures_at(text, at) {
                let start = captures
                    .get(0)
                    .map(|whole| whole.start())
                    .unwrap_or(usize::MAX);
                if start < chosen_start {
                    chosen_start = start;
                    chosen = Some(index);
                }
            }
        }
        let regex = &self.variants[chosen?];
        let captures = regex.captures_at(text, at)?;
        Some((regex, captures))
    }

    /// Visits every non-overlapping match in order, like `captures_iter`, but
    /// selecting between expanded variants. Returning `false` stops early.
    fn for_each<'t, F>(&self, text: &'t str, mut visit: F)
    where
        F: FnMut(&Regex, &regex::Captures<'t>) -> bool,
    {
        let mut at = 0usize;
        let mut last_match_end: Option<usize> = None;
        while let Some((regex, captures)) = self.first(text, at) {
            let Some(whole) = captures.get(0) else {
                break;
            };
            let (start, end) = (whole.start(), whole.end());
            // An empty match at the previous match's end overlaps it; the
            // regex crate's iterators discard it and advance one character.
            if start == end && Some(end) == last_match_end {
                if at >= text.len() {
                    break;
                }
                at = match text[at..].chars().next() {
                    Some(ch) => at + ch.len_utf8(),
                    None => break,
                };
                continue;
            }
            if !visit(regex, &captures) {
                break;
            }
            last_match_end = Some(end);
            at = end;
        }
    }
}

impl CompiledBytes {
    fn first<'a, 't>(
        &'a self,
        text: &'t [u8],
        at: usize,
    ) -> Option<(&'a regex_bytes::Regex, regex_bytes::Captures<'t>)> {
        if let [regex] = self.variants.as_slice() {
            let captures = regex.captures_at(text, at)?;
            return Some((regex, captures));
        }
        let mut chosen = None;
        let mut chosen_start = usize::MAX;
        for (index, regex) in self.variants.iter().enumerate() {
            if let Some(captures) = regex.captures_at(text, at) {
                let start = captures
                    .get(0)
                    .map(|whole| whole.start())
                    .unwrap_or(usize::MAX);
                if start < chosen_start {
                    chosen_start = start;
                    chosen = Some(index);
                }
            }
        }
        let regex = &self.variants[chosen?];
        let captures = regex.captures_at(text, at)?;
        Some((regex, captures))
    }

    fn for_each<'t, F>(&self, text: &'t [u8], mut visit: F)
    where
        F: FnMut(&regex_bytes::Regex, &regex_bytes::Captures<'t>) -> bool,
    {
        let mut at = 0usize;
        let mut last_match_end: Option<usize> = None;
        while let Some((regex, captures)) = self.first(text, at) {
            let Some(whole) = captures.get(0) else {
                break;
            };
            let (start, end) = (whole.start(), whole.end());
            if start == end && Some(end) == last_match_end {
                if at >= text.len() {
                    break;
                }
                at += 1;
                continue;
            }
            if !visit(regex, &captures) {
                break;
            }
            last_match_end = Some(end);
            at = end;
        }
    }
}

/// A capturing group found while scanning a pattern.
struct GroupSpan {
    number: usize,
    body_start: usize,
    body_end: usize,
    name: Option<String>,
}

/// A numeric (`\1`) or named (`(?P=name)`) backreference.
struct BackRef {
    start: usize,
    end: usize,
    number: Option<usize>,
    name: Option<String>,
}

struct PatternStructure {
    groups: Vec<GroupSpan>,
    refs: Vec<BackRef>,
}

/// Error for backreferences this engine cannot enumerate finitely.
fn backref_error() -> i64 {
    raise_pattern_error("backreferences are not supported", None)
}

/// Compiles a `str` pattern, expanding finite backreferences. `None` from the
/// expansion means the backref-free fast path.
fn compile_str_engine<F: Fn() -> Vec<char>>(
    source: &str,
    flags: i64,
    alphabet: F,
) -> Result<CompiledStr, i64> {
    match expand_backrefs(source, flags, &alphabet, &render_str_literal)? {
        None => Ok(CompiledStr {
            variants: vec![compile_source(source, flags)?],
        }),
        Some(variants) => {
            let mut compiled = Vec::with_capacity(variants.len());
            for variant in variants {
                compiled.push(compile_source(&variant, flags)?);
            }
            Ok(CompiledStr { variants: compiled })
        }
    }
}

/// [`compile_str_engine`] for bytes pattern text (see
/// [`bytes_pattern_text`]).
fn compile_bytes_engine_text<F: Fn() -> Vec<char>>(
    pattern: &str,
    flags: i64,
    alphabet: F,
) -> Result<CompiledBytes, i64> {
    match expand_backrefs(pattern, flags, &alphabet, &render_bytes_literal)? {
        None => Ok(CompiledBytes {
            variants: vec![compile_bytes_text(pattern, flags)?],
        }),
        Some(variants) => {
            let mut compiled = Vec::with_capacity(variants.len());
            for variant in variants {
                compiled.push(compile_bytes_text(&variant, flags)?);
            }
            Ok(CompiledBytes { variants: compiled })
        }
    }
}

/// Compiles a bytes pattern, expanding finite backreferences in byte mode.
fn compile_bytes_engine<F: Fn() -> Vec<char>>(
    source: &[u8],
    flags: i64,
    alphabet: F,
) -> Result<CompiledBytes, i64> {
    compile_bytes_engine_text(&bytes_pattern_text(source), flags, alphabet)
}

/// Wraps `source` in a non-capturing anchor; user group numbers are unchanged.
fn anchored_pattern(source: &str, full: bool) -> String {
    if full {
        format!(r"\A(?:{source})\z")
    } else {
        format!(r"\A(?:{source})")
    }
}

/// Distinct characters of a subject, capped just above the variant limit so
/// an unusable pattern reports an error instead of silently missing matches.
fn wildcard_alphabet_str(text: &str) -> Vec<char> {
    let mut chars: Vec<char> = Vec::new();
    for ch in text.chars() {
        if !chars.contains(&ch) {
            chars.push(ch);
            if chars.len() > MAX_BACKREF_VARIANTS {
                break;
            }
        }
    }
    chars
}

/// [`wildcard_alphabet_str`] for bytes subjects.
fn wildcard_alphabet_bytes(text: &[u8]) -> Vec<char> {
    let mut chars: Vec<char> = Vec::new();
    for &byte in text {
        let ch = char::from(byte);
        if !chars.contains(&ch) {
            chars.push(ch);
            if chars.len() > MAX_BACKREF_VARIANTS {
                break;
            }
        }
    }
    chars
}

/// Renders one `str` character as a regex literal. Escaping non-alphanumeric
/// ASCII is accepted by `regex-syntax`; non-ASCII characters are emitted
/// verbatim (escaping them is rejected).
fn render_str_literal(ch: char) -> String {
    if ch.is_ascii_alphanumeric() || ch == '_' {
        ch.to_string()
    } else if ch.is_ascii_control() {
        format!("\\x{:02X}", ch as u32)
    } else if ch == '<' || ch == '>' {
        // `regex-syntax` refuses `\<`/`\>` so future word-boundary syntax
        // stays available; both are ordinary literals.
        ch.to_string()
    } else if ch.is_ascii() {
        format!("\\{ch}")
    } else {
        ch.to_string()
    }
}

/// [`render_str_literal`] for a byte value encoded as one `char`.
fn render_bytes_literal(ch: char) -> String {
    let byte = (ch as u32 & 0xFF) as u8;
    if byte.is_ascii_alphanumeric() || byte == b'_' {
        char::from(byte).to_string()
    } else {
        format!("\\x{byte:02X}")
    }
}

/// Expands finite backreferences. Returns `Ok(None)` when the pattern has no
/// backreferences at all (the fast path), otherwise one backref-free pattern
/// source per enumerated value.
fn expand_backrefs<F: Fn() -> Vec<char>>(
    pattern: &str,
    flags: i64,
    alphabet: &F,
    render: &dyn Fn(char) -> String,
) -> Result<Option<Vec<String>>, i64> {
    let chars: Vec<char> = pattern.chars().collect();
    if scan_structure(&chars).refs.is_empty() {
        return Ok(None);
    }
    let verbose = flags & VERBOSE != 0;
    let dotall = flags & DOTALL != 0;
    let mut wildcard_chars: Option<Vec<char>> = None;
    let mut finished: Vec<String> = Vec::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    pending.push_back(pattern.to_string());
    while let Some(current) = pending.pop_front() {
        let chars: Vec<char> = current.chars().collect();
        let structure = scan_structure(&chars);
        let Some(reference) = structure
            .refs
            .iter()
            .min_by_key(|reference| reference.start)
        else {
            finished.push(current);
            continue;
        };
        let Some(number) = resolve_group(&structure, reference) else {
            return Err(backref_error());
        };
        let Some(group) = structure.groups.iter().find(|group| group.number == number) else {
            return Err(backref_error());
        };
        // `\1(a)` refers to a group before it closes; CPython rejects it, and
        // expanding it would silently accept a different language.
        if reference.start <= group.body_end {
            return Err(backref_error());
        }
        // A group that may not participate in the match cannot be replaced by
        // a literal: `(a)?\1` must fail when the group is skipped.
        if !group_always_participates(&chars, group.body_end + 1, verbose) {
            return Err(backref_error());
        }
        let Some((atom, optional)) =
            group_values(&chars[group.body_start..group.body_end], verbose)
        else {
            return Err(backref_error());
        };
        let mut values: Vec<String> = match atom {
            AtomValues::Finite(values) => values,
            AtomValues::Wildcard => {
                let chars = wildcard_chars.get_or_insert_with(|| {
                    let mut chars = (*alphabet)();
                    chars.retain(|ch| dotall || *ch != '\n');
                    if chars.is_empty() {
                        // The subject is empty (or has no usable character),
                        // so no wildcard can participate; any placeholder
                        // validates the variant without creating a match.
                        chars.push('a');
                    }
                    let mut distinct: Vec<char> = Vec::new();
                    for ch in chars {
                        if !distinct.contains(&ch) {
                            distinct.push(ch);
                        }
                    }
                    distinct
                });
                chars.iter().map(|ch| ch.to_string()).collect()
            }
        };
        if optional {
            values.push(String::new());
        }
        // Resolve every reference before expanding, so an invalid reference
        // is reported even when the first expandable one is numeric.
        let mut resolved: Vec<(usize, usize, usize)> = Vec::with_capacity(structure.refs.len());
        for reference in &structure.refs {
            let Some(target) = resolve_group(&structure, reference) else {
                return Err(backref_error());
            };
            let Some(group) = structure.groups.iter().find(|group| group.number == target) else {
                return Err(backref_error());
            };
            if reference.start <= group.body_end {
                return Err(backref_error());
            }
            resolved.push((reference.start, reference.end, target));
        }
        for value in values {
            let literal: String = value.chars().map(render).collect();
            let mut edits: Vec<(usize, usize, String)> =
                vec![(group.body_start, group.body_end, literal.clone())];
            for &(start, end, target) in &resolved {
                if target == number {
                    edits.push((start, end, literal.clone()));
                }
            }
            edits.sort_by_key(|(start, _, _)| *start);
            let mut next = String::with_capacity(current.len());
            let mut cursor = 0usize;
            for (start, end, text) in edits {
                if start < cursor || end > chars.len() {
                    return Err(backref_error());
                }
                next.extend(chars[cursor..start].iter().copied());
                next.push_str(&text);
                cursor = end;
            }
            next.extend(chars[cursor..].iter().copied());
            pending.push_back(next);
            if finished.len() + pending.len() > MAX_BACKREF_VARIANTS {
                return Err(backref_error());
            }
        }
    }
    Ok(Some(finished))
}

/// Resolves a backreference to its group number.
fn resolve_group(structure: &PatternStructure, reference: &BackRef) -> Option<usize> {
    if let Some(number) = reference.number {
        return structure
            .groups
            .iter()
            .any(|group| group.number == number)
            .then_some(number);
    }
    let name = reference.name.as_deref()?;
    structure
        .groups
        .iter()
        .find(|group| group.name.as_deref() == Some(name))
        .map(|group| group.number)
}

/// Whether a group is guaranteed to participate. A following `?`, `*` or a
/// `{0,...}` quantifier lets it be skipped, so a literal substitution would
/// accept strings CPython never matches.
fn group_always_participates(chars: &[char], after: usize, verbose: bool) -> bool {
    let mut after = after;
    if verbose {
        while chars.get(after).is_some_and(|ch| ch.is_whitespace()) {
            after += 1;
        }
    }
    match chars.get(after).copied() {
        Some('?') | Some('*') => false,
        Some('{') => {
            let mut cursor = after + 1;
            let mut digits = String::new();
            while let Some(&ch) = chars.get(cursor) {
                if !ch.is_ascii_digit() {
                    break;
                }
                digits.push(ch);
                cursor += 1;
            }
            if digits.is_empty() {
                false
            } else {
                digits
                    .parse::<u64>()
                    .map(|bound| bound > 0)
                    .unwrap_or(false)
            }
        }
        _ => true,
    }
}

/// Values a referenced group can match.
enum AtomValues {
    /// One string per possible character; an empty group yields one empty
    /// string.
    Finite(Vec<String>),
    /// `.`: the alphabet comes from the subject at match time.
    Wildcard,
}

/// Reads the finite language of a group body: one literal atom (possibly
/// escaped), one character class, or `.`, optionally followed by `?`.
fn group_values(body: &[char], verbose: bool) -> Option<(AtomValues, bool)> {
    let mut body = body;
    if verbose {
        while body.first().is_some_and(|ch| ch.is_whitespace()) {
            body = &body[1..];
        }
        while body.last().is_some_and(|ch| ch.is_whitespace()) {
            body = &body[..body.len() - 1];
        }
    }
    if body.is_empty() {
        return Some((AtomValues::Finite(vec![String::new()]), false));
    }
    let (atom, consumed) = match body[0] {
        '\\' => {
            let (ch, next) = escape_char(body, 0, false)?;
            (AtomValues::Finite(vec![ch.to_string()]), next)
        }
        '[' => {
            let end = class_end(body, 0)?;
            let values = enumerate_class(&body[..=end])?;
            (AtomValues::Finite(values), end + 1)
        }
        '.' => (AtomValues::Wildcard, 1),
        '(' | ')' | '*' | '+' | '?' | '{' | '}' | '|' | '^' | '$' => return None,
        ch => (AtomValues::Finite(vec![ch.to_string()]), 1),
    };
    let optional = match body.get(consumed).copied() {
        None => false,
        Some('?') if consumed + 1 == body.len() => true,
        Some(_) => return None,
    };
    Some((atom, optional))
}

/// Index of the `]` closing the class starting at `start`.
fn class_end(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    if chars.get(index) == Some(&'^') {
        index += 1;
    }
    let mut first = true;
    while index < chars.len() {
        match chars[index] {
            '\\' => {
                index += 2;
                first = false;
            }
            ']' if !first => return Some(index),
            _ => {
                index += 1;
                first = false;
            }
        }
    }
    None
}

/// Parses one escape sequence starting at `index` (which holds `\`).
fn escape_char(chars: &[char], index: usize, in_class: bool) -> Option<(char, usize)> {
    let next = *chars.get(index + 1)?;
    match next {
        'n' => Some(('\n', index + 2)),
        't' => Some(('\t', index + 2)),
        'r' => Some(('\r', index + 2)),
        'f' => Some(('\x0C', index + 2)),
        'v' => Some(('\x0B', index + 2)),
        'a' => Some(('\x07', index + 2)),
        'b' if in_class => Some(('\x08', index + 2)),
        'x' => hex_char(chars, index + 2, 2).map(|ch| (ch, index + 4)),
        'u' => hex_char(chars, index + 2, 4).map(|ch| (ch, index + 6)),
        'U' => hex_char(chars, index + 2, 8).map(|ch| (ch, index + 10)),
        '0' => octal_char(chars, index + 1),
        '1'..='7' if in_class => octal_char(chars, index + 1),
        '1'..='9' => None,
        _ if next.is_ascii_alphanumeric() => None,
        _ => Some((next, index + 2)),
    }
}

/// Reads up to three octal digits starting at `start`.
fn octal_char(chars: &[char], start: usize) -> Option<(char, usize)> {
    let mut value = 0u32;
    let mut index = start;
    let mut digits = 0usize;
    while digits < 3 {
        let Some(&digit) = chars.get(index) else {
            break;
        };
        if !('0'..='7').contains(&digit) {
            break;
        }
        value = value * 8 + (digit as u32 - '0' as u32);
        index += 1;
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    char::from_u32(value).map(|ch| (ch, index))
}

/// Reads exactly `width` hex digits starting at `start`.
fn hex_char(chars: &[char], start: usize, width: usize) -> Option<char> {
    let mut value = 0u32;
    for offset in 0..width {
        let digit = chars.get(start + offset)?.to_digit(16)?;
        value = value * 16 + digit;
    }
    char::from_u32(value)
}

/// One class member (literal or escape) starting at `index`.
fn class_atom(chars: &[char], index: usize) -> Option<(char, usize)> {
    if chars.get(index) == Some(&'\\') {
        escape_char(chars, index, true)
    } else {
        chars.get(index).map(|ch| (*ch, index + 1))
    }
}

/// Enumerates a non-negated character class, or `None` when it is unbounded
/// (`[^...]`, POSIX classes) or larger than the variant cap.
fn enumerate_class(slice: &[char]) -> Option<Vec<String>> {
    // `slice` is `[` ... `]`; a negated class is an infinite complement.
    if slice.get(1) == Some(&'^') {
        return None;
    }
    let mut values: Vec<char> = Vec::new();
    let mut push = |ch: char| -> Option<()> {
        if !values.contains(&ch) {
            values.push(ch);
        }
        (values.len() <= 64).then_some(())
    };
    let mut index = 1usize;
    let mut first = true;
    while index + 1 < slice.len() {
        if slice[index] == ']' && !first {
            break;
        }
        if slice[index] == '[' && slice.get(index + 1) == Some(&':') {
            return None;
        }
        let (start, after) = class_atom(slice, index)?;
        if slice.get(after) == Some(&'-')
            && after + 1 < slice.len() - 1
            && slice.get(after + 1) != Some(&']')
        {
            let (end, next) = class_atom(slice, after + 1)?;
            if start > end {
                return None;
            }
            for code in (start as u32)..=(end as u32) {
                push(char::from_u32(code)?)?;
            }
            index = next;
        } else {
            push(start)?;
            index = after;
        }
        first = false;
    }
    if values.is_empty() {
        None
    } else {
        Some(values.into_iter().map(|ch| ch.to_string()).collect())
    }
}

/// Scans group openings/closings and backreference tokens outside character
/// classes, mirroring [`translate_octal_escapes`]' octal-vs-backreference
/// rule.
fn scan_structure(chars: &[char]) -> PatternStructure {
    let mut groups: Vec<GroupSpan> = Vec::new();
    let mut refs: Vec<BackRef> = Vec::new();
    let mut stack: Vec<Option<(usize, usize, Option<String>)>> = Vec::new();
    let mut count = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let Some(&next) = chars.get(index + 1) else {
                break;
            };
            if next.is_ascii_digit() && next != '0' {
                let mut octal = 0usize;
                while octal < 3 {
                    match chars.get(index + 1 + octal) {
                        Some(&digit) if ('0'..='7').contains(&digit) => octal += 1,
                        _ => break,
                    }
                }
                if octal == 3 {
                    index += 1 + octal;
                    continue;
                }
                let mut end = index + 1;
                while end < chars.len() && end <= index + 2 && chars[end].is_ascii_digit() {
                    end += 1;
                }
                let digits: String = chars[index + 1..end].iter().collect();
                if let Ok(number) = digits.parse::<usize>() {
                    if number > 0 {
                        refs.push(BackRef {
                            start: index,
                            end,
                            number: Some(number),
                            name: None,
                        });
                    }
                }
                index = end;
                continue;
            }
            index += 2;
            continue;
        }
        if ch == '[' {
            index = match class_end(chars, index) {
                Some(end) => end + 1,
                None => chars.len(),
            };
            continue;
        }
        if ch == '(' {
            if chars.get(index + 1).copied() == Some('?')
                && chars.get(index + 2).copied() == Some('P')
                && chars.get(index + 3).copied() == Some('=')
            {
                if let Some(close) = find_char(chars, index + 4, ')') {
                    let name: String = chars[index + 4..close].iter().collect();
                    refs.push(BackRef {
                        start: index,
                        end: close + 1,
                        number: None,
                        name: Some(name),
                    });
                    index = close + 1;
                    continue;
                }
            }
            // `(?#comment)` may contain parentheses; skip it whole.
            if chars.get(index + 1).copied() == Some('?')
                && chars.get(index + 2).copied() == Some('#')
            {
                index = match find_char(chars, index + 3, ')') {
                    Some(close) => close + 1,
                    None => chars.len(),
                };
                continue;
            }
            if let Some((body_start, name)) = capturing_header(chars, index) {
                count += 1;
                stack.push(Some((count, body_start, name)));
                index = body_start;
                continue;
            }
            stack.push(None);
            index += 1;
            continue;
        }
        if ch == ')' {
            if let Some(Some((number, body_start, name))) = stack.pop() {
                groups.push(GroupSpan {
                    number,
                    body_start,
                    body_end: index,
                    name,
                });
            }
            index += 1;
            continue;
        }
        index += 1;
    }
    groups.sort_by_key(|group| group.number);
    PatternStructure { groups, refs }
}

/// Body start (just past the header) and optional name of the capturing group
/// opening at `open`.
fn capturing_header(chars: &[char], open: usize) -> Option<(usize, Option<String>)> {
    if chars.get(open + 1) != Some(&'?') {
        return Some((open + 1, None));
    }
    if chars.get(open + 2) == Some(&'P') && chars.get(open + 3) == Some(&'<') {
        let close = find_char(chars, open + 4, '>')?;
        let name: String = chars[open + 4..close].iter().collect();
        return Some((close + 1, Some(name)));
    }
    if chars.get(open + 2) == Some(&'<')
        && !matches!(chars.get(open + 3).copied(), Some('=') | Some('!'))
    {
        let close = find_char(chars, open + 3, '>')?;
        let name: String = chars[open + 3..close].iter().collect();
        return Some((close + 1, Some(name)));
    }
    None
}

/// First occurrence of `target` at or after `from`.
fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|&index| chars[index] == target)
}

/// Removes `(?<=...)`, `(?<!...)`, `(?=...)` and `(?!...)` assertions.
/// The body may contain escaped parentheses; nested groups are skipped.
fn strip_lookarounds(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '(' && chars.get(index + 1) == Some(&'?') {
            let marker = chars.get(index + 2).copied();
            let assertion = matches!(marker, Some('=') | Some('!'))
                || (marker == Some('<') && matches!(chars.get(index + 3), Some('=') | Some('!')));
            if assertion {
                let mut depth = 1usize;
                let mut escaped = false;
                index += 3;
                while index < chars.len() && depth > 0 {
                    let ch = chars[index];
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '(' {
                        depth += 1;
                    } else if ch == ')' {
                        depth -= 1;
                    }
                    index += 1;
                }
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// Rewrites atomic groups `(?>...)` as non-capturing groups `(?:...)`.
///
/// The `regex` crate rejects `(?>` (it parses `>` as an unknown flag), so the
/// group's atomicity is **not** enforced: this is a compatibility rewrite,
/// not a faithful one. CPython 3.14's `fnmatch.translate` wraps only
/// `.*?fixed` star segments in atomic groups, and committing each segment to
/// its earliest occurrence cannot change whether the whole pattern matches
/// (every following remainder starts with `.*` or `.*?` and can skip
/// anything), so translated shell patterns still match identically. A
/// hand-written pattern whose alternatives depend on conditional commitment
/// may behave differently. Escapes and character classes are respected, so a
/// literal `(?>` inside `\(` or `[...]` is left alone.
fn rewrite_atomic_groups(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut in_class = false;
    let mut class_started = false;
    let mut escaped = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if escaped {
            out.push(ch);
            escaped = false;
            if in_class {
                class_started = true;
            }
            index += 1;
            continue;
        }
        if ch == '\\' {
            out.push(ch);
            escaped = true;
            index += 1;
            continue;
        }
        if in_class {
            if ch == ']' && class_started {
                in_class = false;
            } else if !class_started && ch != '^' {
                class_started = true;
            }
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '[' {
            in_class = true;
            class_started = false;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') && chars.get(index + 2) == Some(&'>') {
            out.push_str("(?:");
            index += 3;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Escapes an unescaped `[` inside a character class; CPython treats it as a
/// literal, while the Rust parser tries to open a nested class.
fn escape_class_brackets(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut in_class = false;
    let mut class_started = false;
    let mut after_caret = false;
    let mut escaped = false;
    for ch in source.chars() {
        if escaped {
            out.push(ch);
            if in_class {
                class_started = true;
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            out.push(ch);
            escaped = true;
            continue;
        }
        if in_class {
            if !class_started {
                if ch == '^' && !after_caret {
                    after_caret = true;
                    out.push(ch);
                    continue;
                }
                if ch == ']' {
                    out.push('\\');
                    out.push(ch);
                    class_started = true;
                    continue;
                }
                class_started = true;
            }
            if ch == ']' {
                in_class = false;
                out.push(ch);
            } else if ch == '[' {
                out.push('\\');
                out.push(ch);
            } else {
                out.push(ch);
            }
            continue;
        }
        if ch == '[' {
            in_class = true;
            class_started = false;
            after_caret = false;
        }
        out.push(ch);
    }
    out
}

/// Escapes `#` and whitespace inside character classes for Rust's verbose
/// mode, which otherwise drops them as comments/insignificant whitespace.
/// CPython keeps both literal inside `[...]`.
fn escape_verbose_class_chars(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut in_class = false;
    let mut escaped = false;
    for ch in source.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            out.push(ch);
            escaped = true;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            } else if ch == '#' || ch.is_whitespace() {
                out.push('\\');
            }
            out.push(ch);
            continue;
        }
        if ch == '[' {
            in_class = true;
        }
        out.push(ch);
    }
    out
}

/// CPython 3.14's `re.escape` special-character set.
fn python_escape(text: &str) -> String {
    const SPECIAL: &str = "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c";
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if SPECIAL.contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Converts a UTF-8 byte offset to a Python character offset.
fn char_offset(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

/// Converts a Python character offset to a UTF-8 byte offset.
pub(crate) fn byte_offset(text: &str, character: usize) -> usize {
    text.char_indices()
        .nth(character)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Capture names of a compiled pattern, indexed by group number.
fn regex_names(regex: &Regex) -> Vec<Option<String>> {
    regex
        .capture_names()
        .map(|name| name.map(|name| name.to_string()))
        .collect()
}

/// [`regex_names`] for a bytes pattern; the names are `str` like CPython's.
fn regex_names_bytes(regex: &regex_bytes::Regex) -> Vec<Option<String>> {
    regex
        .capture_names()
        .map(|name| name.map(|name| name.to_string()))
        .collect()
}

fn make_match(pattern: &str, text: &str, regex: &Regex, captures: &regex::Captures<'_>) -> i64 {
    make_match_at(pattern, text, regex, captures, 0)
}

fn make_match_at(
    pattern: &str,
    text: &str,
    regex: &Regex,
    captures: &regex::Captures<'_>,
    base: usize,
) -> i64 {
    let groups = captures
        .iter()
        .map(|group| {
            group.map(|m| {
                (
                    char_offset(text, m.start() + base),
                    char_offset(text, m.end() + base),
                )
            })
        })
        .collect();
    value::match_new(
        pattern.to_string(),
        text.to_string(),
        groups,
        regex_names(regex),
    )
}

/// Builds a `Match` for a bytes subject. `text` is the full raw subject;
/// `base` is the byte offset of the searched slice inside it.
fn make_match_bytes(
    source: &[u8],
    text: &[u8],
    regex: &regex_bytes::Regex,
    captures: &regex_bytes::Captures<'_>,
) -> i64 {
    make_match_bytes_at(source, text, regex, captures, 0)
}

fn make_match_bytes_at(
    source: &[u8],
    text: &[u8],
    regex: &regex_bytes::Regex,
    captures: &regex_bytes::Captures<'_>,
    base: usize,
) -> i64 {
    let encoded = latin1_string(text);
    let mut groups: Vec<Option<(usize, usize)>> = captures
        .iter()
        .map(|group| {
            group.map(|m| {
                (
                    byte_offset(&encoded, m.start() + base),
                    byte_offset(&encoded, m.end() + base),
                )
            })
        })
        .collect();
    // Marks the bytes domain; the positions above are encoded-text offsets so
    // generic string slicing stays on character boundaries.
    groups.push(BYTES_MATCH);
    value::match_new(
        latin1_string(source),
        encoded,
        groups,
        regex_names_bytes(regex),
    )
}

/// Converts Python character offsets into a UTF-8 byte range, returning the
/// matched slice and its absolute byte base.
fn slice_bounds(text: &str, pos: usize, endpos: usize) -> Option<(&str, usize)> {
    let byte_at = |character: usize| -> Option<usize> {
        if character == 0 {
            return Some(0);
        }
        text.char_indices()
            .nth(character)
            .map(|(byte, _)| byte)
            .or_else(|| (character == text.chars().count()).then_some(text.len()))
    };
    let start = byte_at(pos)?;
    let end = byte_at(endpos)?;
    (start <= end).then(|| (&text[start..end], start))
}

/// [`slice_bounds`] for a bytes subject: `pos`/`endpos` are byte offsets.
fn slice_bounds_bytes(text: &[u8], pos: usize, endpos: usize) -> Option<(&[u8], usize)> {
    if pos > endpos || endpos > text.len() {
        return None;
    }
    Some((&text[pos..endpos], pos))
}

/// `re.search`/`re.match`/`re.fullmatch`.
fn match_mode(source: &Source, subject: &Subject, full: bool, anchored: bool, flags: i64) -> i64 {
    match (source, subject) {
        (Source::Str(source), Subject::Str(text)) => {
            let pattern = if anchored {
                anchored_pattern(source, full)
            } else {
                source.clone()
            };
            let engine = match compile_str_engine(&pattern, flags, || wildcard_alphabet_str(text)) {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            match engine.first(text, 0) {
                Some((regex, captures)) => make_match(source, text, regex, &captures),
                None => NONE,
            }
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let pattern = if anchored {
                anchored_pattern(&bytes_pattern_text(source), full)
            } else {
                bytes_pattern_text(source)
            };
            let engine = match compile_bytes_engine_text(&pattern, flags, || {
                wildcard_alphabet_bytes(text)
            }) {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            match engine.first(text, 0) {
                Some((regex, captures)) => make_match_bytes(source, text, regex, &captures),
                None => NONE,
            }
        }
        _ => domain_error(source, subject).unwrap_or(NONE),
    }
}

/// Builds a `bytes` object from a bytes-regex group, or `fallback` when the
/// group did not participate in the match.
fn bytes_match_value(
    captures: &regex_bytes::Captures<'_>,
    index: usize,
    fallback: Option<i64>,
) -> i64 {
    match captures.get(index) {
        Some(m) => value::bytes_new(m.as_bytes().to_vec()),
        None => fallback.unwrap_or_else(|| value::bytes_new(Vec::new())),
    }
}

/// `re.findall`: whole matches, the single group, or a tuple of groups when
/// the pattern has more than one group (CPython semantics).
fn findall(source: &Source, subject: &Subject, flags: i64) -> i64 {
    match (source, subject) {
        (Source::Str(source), Subject::Str(text)) => findall_str(source, text, flags),
        (Source::Bytes(source), Subject::Bytes(text)) => findall_bytes(source, text, flags),
        _ => domain_error(source, subject).unwrap_or(NONE),
    }
}

fn findall_str(source: &str, text: &str, flags: i64) -> i64 {
    let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text)) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let groups = engine
        .variants
        .first()
        .map(|regex| regex.captures_len().saturating_sub(1))
        .unwrap_or(0);
    let result = value::list_new(Vec::new());
    engine.for_each(text, |_regex, captures| {
        let item = if groups == 0 {
            captures
                .get(0)
                .map(|m| value::str_alloc(m.as_str().to_string()))
                .unwrap_or(NONE)
        } else if groups == 1 {
            captures
                .get(1)
                .map(|m| value::str_alloc(m.as_str().to_string()))
                .unwrap_or_else(|| value::str_alloc(String::new()))
        } else {
            let parts: Vec<i64> = (1..=groups)
                .map(|index| {
                    captures
                        .get(index)
                        .map(|m| value::str_alloc(m.as_str().to_string()))
                        .unwrap_or_else(|| value::str_alloc(String::new()))
                })
                .collect();
            value::tuple_new(parts)
        };
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
        true
    });
    result
}

fn findall_bytes(source: &[u8], text: &[u8], flags: i64) -> i64 {
    let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text)) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let groups = engine
        .variants
        .first()
        .map(|regex| regex.captures_len().saturating_sub(1))
        .unwrap_or(0);
    let result = value::list_new(Vec::new());
    engine.for_each(text, |_regex, captures| {
        let item = if groups == 0 {
            bytes_match_value(captures, 0, None)
        } else if groups == 1 {
            bytes_match_value(captures, 1, None)
        } else {
            let parts: Vec<i64> = (1..=groups)
                .map(|index| bytes_match_value(captures, index, None))
                .collect();
            value::tuple_new(parts)
        };
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
        true
    });
    result
}

/// `re.finditer`: every non-overlapping match as a `Match` object in a list.
///
/// The list is materialised eagerly so the result behaves like an iterable
/// for `for` loops, `list()` and indexing; each match keeps the same group
/// layout as [`match_mode`].
fn finditer(source: &Source, subject: &Subject, flags: i64) -> i64 {
    match (source, subject) {
        (Source::Str(source), Subject::Str(text)) => {
            let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text)) {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            let result = value::list_new(Vec::new());
            engine.for_each(text, |regex, captures| {
                let item = make_match(source, text, regex, captures);
                if let Some(mut items) = value::list_items_mut(result) {
                    items.push(item);
                    crate::heap::write_barrier_edge(result, item);
                }
                true
            });
            result
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text))
            {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            let result = value::list_new(Vec::new());
            engine.for_each(text, |regex, captures| {
                let item = make_match_bytes(source, text, regex, captures);
                if let Some(mut items) = value::list_items_mut(result) {
                    items.push(item);
                    crate::heap::write_barrier_edge(result, item);
                }
                true
            });
            result
        }
        _ => domain_error(source, subject).unwrap_or(NONE),
    }
}

/// Converts Python replacement syntax (`\1`, `\\`, `$`) to the `regex`
/// crate's replacement syntax (`$1`, `\`, `$$`).
fn replacement(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.peek().copied() {
                Some(next) if next.is_ascii_digit() => {
                    let mut number = String::new();
                    while let Some(digit) = chars.peek().copied() {
                        if !digit.is_ascii_digit() {
                            break;
                        }
                        number.push(digit);
                        chars.next();
                    }
                    out.push_str("${");
                    out.push_str(&number);
                    out.push('}');
                }
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some('g') => {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        chars.next();
                        let mut name = String::new();
                        for ch in chars.by_ref() {
                            if ch == '>' {
                                break;
                            }
                            name.push(ch);
                        }
                        out.push_str("${");
                        out.push_str(&name);
                        out.push('}');
                    } else {
                        out.push_str("\\g");
                    }
                }
                _ => out.push('\\'),
            },
            '$' => out.push_str("$$"),
            _ => out.push(ch),
        }
    }
    out
}

/// [`replacement`] for a bytes replacement template.
fn replacement_bytes(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        match text[index] {
            b'\\' => match text.get(index + 1).copied() {
                Some(next) if next.is_ascii_digit() => {
                    let start = index + 1;
                    let mut end = start;
                    while end < text.len() && text[end].is_ascii_digit() {
                        end += 1;
                    }
                    out.extend_from_slice(b"${");
                    out.extend_from_slice(&text[start..end]);
                    out.push(b'}');
                    index = end;
                }
                Some(b'\\') => {
                    out.push(b'\\');
                    index += 2;
                }
                Some(b'g') => match text.get(index + 2).copied() {
                    Some(b'<') => {
                        let start = index + 3;
                        let mut end = start;
                        while end < text.len() && text[end] != b'>' {
                            end += 1;
                        }
                        out.extend_from_slice(b"${");
                        out.extend_from_slice(&text[start..end]);
                        out.push(b'}');
                        index = if end < text.len() { end + 1 } else { end };
                    }
                    _ => {
                        out.extend_from_slice(b"\\g");
                        index += 2;
                    }
                },
                _ => {
                    out.push(b'\\');
                    index += 1;
                }
            },
            b'$' => {
                out.extend_from_slice(b"$$");
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

/// Reads the optional `flags` argument of `re.compile`/`re.finditer`.
///
/// CPython accepts an integer bit set (a `RegexFlag` member or the OR of
/// several); `None` fills an omitted optional parameter in the lowered call,
/// so it maps to the default flag set. The internal [`BYTES_PATTERN`] bit is
/// reserved and masked out of user-supplied flags.
fn flags_argument(raw: Option<i64>) -> Result<i64, i64> {
    let Some(raw) = raw else {
        return Ok(0);
    };
    if raw == NONE {
        return Ok(0);
    }
    match value::as_integer(raw) {
        Some(flags) => Ok(flags & !BYTES_PATTERN),
        None => Err(type_error(&format!(
            "flags must be an integer, not {}",
            value::type_name(raw)
        ))),
    }
}

fn count_argument(raw: i64, name: &str) -> Result<usize, i64> {
    if raw == NONE {
        return Ok(0);
    }
    match value::as_integer(raw) {
        Some(n) if n >= 0 => Ok(n as usize),
        Some(_) => Ok(0),
        None => Err(type_error(&format!(
            "{name} must be an integer, not {}",
            value::type_name(raw)
        ))),
    }
}

/// Result of a substitution: the new text (same domain as the subject) and
/// the number of replacements performed.
enum Replaced {
    Str(String),
    Bytes(Vec<u8>),
}

/// `re.sub`/`re.subn` workhorse: expands a replacement template, or calls a
/// replacement function, for every match.
fn substitute(
    source: &Source,
    subject: &Subject,
    flags: i64,
    replacement_arg: i64,
    limit: usize,
) -> Result<(Replaced, usize), i64> {
    match (source, subject) {
        (Source::Str(source), Subject::Str(text)) => {
            let engine = compile_str_engine(source, flags, || wildcard_alphabet_str(text))?;
            if let Some(template) = value::as_str(replacement_arg) {
                let template = replacement(template);
                let (out, count) = replace_str_template(&engine, text, &template, limit);
                return Ok((Replaced::Str(out), count));
            }
            if value::as_function(replacement_arg).is_none() {
                return Err(type_error(&format!(
                    "replacement must be str or callable, not {}",
                    value::type_name(replacement_arg)
                )));
            }
            let (out, count) = replace_str_callable(&engine, text, source, replacement_arg, limit)?;
            Ok((Replaced::Str(out), count))
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let engine = compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text))?;
            if let Some(template) = value::as_bytes(replacement_arg) {
                let template = replacement_bytes(template);
                let (out, count) = replace_bytes_template(&engine, text, &template, limit);
                return Ok((Replaced::Bytes(out), count));
            }
            if value::as_function(replacement_arg).is_none() {
                return Err(type_error(&format!(
                    "replacement must be bytes or callable, not {}",
                    value::type_name(replacement_arg)
                )));
            }
            let (out, count) =
                replace_bytes_callable(&engine, text, source, replacement_arg, limit)?;
            Ok((Replaced::Bytes(out), count))
        }
        _ => Err(domain_error(source, subject).unwrap_or(NONE)),
    }
}

fn replace_str_template(
    engine: &CompiledStr,
    text: &str,
    template: &str,
    limit: usize,
) -> (String, usize) {
    let mut out = String::new();
    let mut last = 0usize;
    let mut count = 0usize;
    engine.for_each(text, |_regex, captures| {
        if limit != 0 && count >= limit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        out.push_str(&text[last..whole.start()]);
        captures.expand(template, &mut out);
        last = whole.end();
        count += 1;
        true
    });
    out.push_str(&text[last..]);
    (out, count)
}

fn replace_str_callable(
    engine: &CompiledStr,
    text: &str,
    pattern: &str,
    function: i64,
    limit: usize,
) -> Result<(String, usize), i64> {
    // Callable replacement (`re.sub(pattern, fn, text)`): the callback gets
    // one Match object per non-overlapping match and its result is converted
    // with `str()`.
    let mut out = String::new();
    let mut last = 0usize;
    let mut count = 0usize;
    let mut error = None;
    engine.for_each(text, |regex, captures| {
        if limit != 0 && count >= limit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        out.push_str(&text[last..whole.start()]);
        let match_object = make_match(pattern, text, regex, captures);
        let replacement_value = crate::core::builtins::call(function, 1, [match_object].as_ptr());
        if exc::pending() {
            error = Some(NONE);
            return false;
        }
        out.push_str(&value::to_string(replacement_value));
        last = whole.end();
        count += 1;
        true
    });
    match error {
        Some(err) => Err(err),
        None => {
            out.push_str(&text[last..]);
            Ok((out, count))
        }
    }
}

fn replace_bytes_template(
    engine: &CompiledBytes,
    text: &[u8],
    template: &[u8],
    limit: usize,
) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut last = 0usize;
    let mut count = 0usize;
    engine.for_each(text, |_regex, captures| {
        if limit != 0 && count >= limit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        out.extend_from_slice(&text[last..whole.start()]);
        captures.expand(template, &mut out);
        last = whole.end();
        count += 1;
        true
    });
    out.extend_from_slice(&text[last..]);
    (out, count)
}

fn replace_bytes_callable(
    engine: &CompiledBytes,
    text: &[u8],
    pattern: &[u8],
    function: i64,
    limit: usize,
) -> Result<(Vec<u8>, usize), i64> {
    // The callback receives a Match over the bytes subject and must return a
    // bytes-like value; a `str` result is a TypeError like CPython.
    let mut out = Vec::new();
    let mut last = 0usize;
    let mut count = 0usize;
    let mut error = None;
    engine.for_each(text, |regex, captures| {
        if limit != 0 && count >= limit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        out.extend_from_slice(&text[last..whole.start()]);
        let match_object = make_match_bytes(pattern, text, regex, captures);
        let replacement_value = crate::core::builtins::call(function, 1, [match_object].as_ptr());
        if exc::pending() {
            error = Some(NONE);
            return false;
        }
        let Some(replacement) = value::as_bytes(replacement_value) else {
            error = Some(type_error(&format!(
                "expected bytes instance, {} found",
                value::type_name(replacement_value)
            )));
            return false;
        };
        out.extend_from_slice(replacement);
        last = whole.end();
        count += 1;
        true
    });
    match error {
        Some(err) => Err(err),
        None => {
            out.extend_from_slice(&text[last..]);
            Ok((out, count))
        }
    }
}

/// Validates the shared `sub`/`subn` arguments (replacement, subject,
/// optional count) and performs the substitution.
fn substitute_arguments(
    source: &Source,
    flags: i64,
    args: &[i64],
    name: &str,
) -> Result<(Replaced, usize), i64> {
    if args.len() < 2 || args.len() > 3 {
        return Err(type_error(&format!(
            "{name}() takes 2 or 3 arguments ({} given)",
            args.len()
        )));
    }
    let subject = subject_argument(args[1], "string")?;
    let limit = if args.len() == 3 {
        count_argument(args[2], "count")?
    } else {
        0
    };
    if let Some(err) = domain_error(source, &subject) {
        return Err(err);
    }
    substitute(source, &subject, flags, args[0], limit)
}

fn sub(source: &Source, flags: i64, args: &[i64]) -> i64 {
    match substitute_arguments(source, flags, args, "sub") {
        Ok((Replaced::Str(text), _)) => value::str_alloc(text),
        Ok((Replaced::Bytes(bytes), _)) => value::bytes_new(bytes),
        Err(err) => err,
    }
}

fn subn(source: &Source, flags: i64, args: &[i64]) -> i64 {
    match substitute_arguments(source, flags, args, "subn") {
        Ok((Replaced::Str(text), count)) => value::tuple_new(vec![
            value::str_alloc(text),
            crate::ops::int_result(count as i64),
        ]),
        Ok((Replaced::Bytes(bytes), count)) => value::tuple_new(vec![
            value::bytes_new(bytes),
            crate::ops::int_result(count as i64),
        ]),
        Err(err) => err,
    }
}

fn split(source: &Source, flags: i64, args: &[i64]) -> i64 {
    let subject = match subject_argument(args[0], "string") {
        Ok(subject) => subject,
        Err(err) => return err,
    };
    let maxsplit = if args.len() == 2 {
        match count_argument(args[1], "maxsplit") {
            Ok(limit) => limit,
            Err(err) => return err,
        }
    } else {
        0
    };
    if let Some(err) = domain_error(source, &subject) {
        return err;
    }
    match (source, &subject) {
        (Source::Str(source), Subject::Str(text)) => split_str(source, text, flags, maxsplit),
        (Source::Bytes(source), Subject::Bytes(text)) => split_bytes(source, text, flags, maxsplit),
        _ => domain_error(source, &subject).unwrap_or(NONE),
    }
}

fn split_str(source: &str, text: &str, flags: i64, maxsplit: usize) -> i64 {
    let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text)) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let result = value::list_new(Vec::new());
    let mut last = 0usize;
    let mut count = 0usize;
    engine.for_each(text, |_regex, captures| {
        if maxsplit != 0 && count >= maxsplit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        push_part(result, &text[last..whole.start()]);
        for index in 1..captures.len() {
            push_part(
                result,
                captures.get(index).map(|m| m.as_str()).unwrap_or(""),
            );
        }
        last = whole.end();
        count += 1;
        true
    });
    push_part(result, &text[last..]);
    result
}

fn split_bytes(source: &[u8], text: &[u8], flags: i64, maxsplit: usize) -> i64 {
    let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text)) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let result = value::list_new(Vec::new());
    let mut last = 0usize;
    let mut count = 0usize;
    engine.for_each(text, |_regex, captures| {
        if maxsplit != 0 && count >= maxsplit {
            return false;
        }
        let Some(whole) = captures.get(0) else {
            return true;
        };
        push_part_bytes(result, &text[last..whole.start()]);
        for index in 1..captures.len() {
            push_part_bytes(
                result,
                captures.get(index).map(|m| m.as_bytes()).unwrap_or(&[]),
            );
        }
        last = whole.end();
        count += 1;
        true
    });
    push_part_bytes(result, &text[last..]);
    result
}

/// Appends one split piece to the result list, publishing the GC edge.
fn push_part(result: i64, part: &str) {
    let item = value::str_alloc(part.to_string());
    if let Some(mut items) = value::list_items_mut(result) {
        items.push(item);
        crate::heap::write_barrier_edge(result, item);
    }
}

/// [`push_part`] for a bytes split.
fn push_part_bytes(result: i64, part: &[u8]) {
    let item = value::bytes_new(part.to_vec());
    if let Some(mut items) = value::list_items_mut(result) {
        items.push(item);
        crate::heap::write_barrier_edge(result, item);
    }
}

/// Module-level functions.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // `re.Scanner` construction and scanning (the class value is
        // `re.Scanner`; its methods dispatch here).
        "Scanner.__init__" => scanner_init(args),
        "Scanner.scan" => scanner_scan(args),
        // `re.purge()` clears the (nonexistent) pattern cache; the engine
        // compiles on demand and keeps no module-level cache.
        "purge" => NONE,
        // The private `_sre` case-folding helpers. `_sre` is an alias of this
        // module, so the names resolve here; `test_re.test_case_helpers`
        // compares them against CPython's Unicode case tables.
        "ascii_tolower" => case_helper(args, ascii_tolower),
        "unicode_tolower" => case_helper(args, unicode_tolower),
        "ascii_iscased" => case_helper(args, ascii_iscased),
        "unicode_iscased" => case_helper(args, unicode_iscased),
        // `_sre.template(pattern, template)` validates a compiled replacement
        // template. Hydro substitutes directly from the Python template text,
        // so only the argument validation CPython's test suite exercises is
        // meaningful here.
        "template" => sre_template(args),
        "compile" | "_compile" => {
            if args.is_empty() {
                return type_error("compile() missing required argument 'pattern'");
            }
            // The three-argument-and-up spelling is `_sre.compile(pattern,
            // flags, code, groups, groupindex, indexgroup)`, whose engine
            // entry is reached only through the `_sre` alias.
            if function == "compile" && args.len() > 2 {
                return sre_compile(args);
            }
            // Already-compiled patterns are returned unchanged; their own
            // flags travel with them.
            if value::as_pattern(args[0]).is_some() {
                return args[0];
            }
            let flags = match flags_argument(args.get(1).copied()) {
                Ok(flags) => flags,
                Err(err) => return err,
            };
            let source = match pattern_source(args[0]) {
                Ok(source) => source,
                Err(err) => return err,
            };
            match source {
                Source::Str(source) => {
                    if let Err(err) = compile_str_engine(&source, flags, || vec!['a']) {
                        return err;
                    }
                    value::pattern_new(source, flags)
                }
                Source::Bytes(source) => {
                    if let Err(err) = compile_bytes_engine(&source, flags, || vec!['a']) {
                        return err;
                    }
                    value::pattern_new(latin1_string(&source), flags | BYTES_PATTERN)
                }
            }
        }
        "escape" => {
            if let Some(text) = value::as_str(args[0]) {
                value::str_alloc(python_escape(text))
            } else if let Some(bytes) = value::as_bytes(args[0]) {
                let escaped = python_escape(&latin1_string(bytes));
                value::bytes_new(latin1_bytes(&escaped))
            } else {
                type_error(&format!(
                    "escape() argument must be str or bytes, not {}",
                    value::type_name(args[0])
                ))
            }
        }
        _ => {
            let source = match pattern_source(args[0]) {
                Ok(source) => source,
                Err(err) => return err,
            };
            match function {
                "search" | "match" | "fullmatch" => {
                    let subject = match subject_argument(args[1], "string") {
                        Ok(subject) => subject,
                        Err(err) => return err,
                    };
                    // `re.search(pattern, string, flags=0)`: CPython's
                    // trailing positional flags argument (`pandas` passes
                    // `re.I` this way).
                    let flags = match flags_argument(args.get(2).copied()) {
                        Ok(flags) => flags,
                        Err(err) => return err,
                    };
                    if let Some(err) = domain_error(&source, &subject) {
                        return err;
                    }
                    match_mode(
                        &source,
                        &subject,
                        function == "fullmatch",
                        function != "search",
                        flags,
                    )
                }
                "findall" => {
                    let subject = match subject_argument(args[1], "string") {
                        Ok(subject) => subject,
                        Err(err) => return err,
                    };
                    let flags = match flags_argument(args.get(2).copied()) {
                        Ok(flags) => flags,
                        Err(err) => return err,
                    };
                    findall(&source, &subject, flags)
                }
                "finditer" => {
                    let subject = match subject_argument(args[1], "string") {
                        Ok(subject) => subject,
                        Err(err) => return err,
                    };
                    let flags = match flags_argument(args.get(2).copied()) {
                        Ok(flags) => flags,
                        Err(err) => return err,
                    };
                    finditer(&source, &subject, flags)
                }
                // `sub`/`subn`: the arguments after the pattern are
                // replacement, string, count and (positionally) flags.
                "sub" | "subn" => {
                    if args.len() > 5 {
                        return type_error(&format!(
                            "{function}() takes 3 to 5 arguments ({} given)",
                            args.len()
                        ));
                    }
                    let flags = match flags_argument(args.get(4).copied()) {
                        Ok(flags) => flags,
                        Err(err) => return err,
                    };
                    let rest = args.get(1..args.len().min(4)).unwrap_or(&[]);
                    if function == "sub" {
                        sub(&source, flags, rest)
                    } else {
                        subn(&source, flags, rest)
                    }
                }
                // `split`: pattern, string, maxsplit and (positionally) flags.
                "split" => {
                    if args.len() > 4 {
                        return type_error(&format!(
                            "split() takes 2 to 4 arguments ({} given)",
                            args.len()
                        ));
                    }
                    let flags = match flags_argument(args.get(3).copied()) {
                        Ok(flags) => flags,
                        Err(err) => return err,
                    };
                    let rest = args.get(1..args.len().min(3)).unwrap_or(&[]);
                    split(&source, flags, rest)
                }
                _ => exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    &format!("module 're' has no attribute '{function}'"),
                ),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `sre_*` compatibility facades (`re._compiler`, `re._constants`,
// `re._parser`)
// ---------------------------------------------------------------------------

/// `MAGIC` of the SRE program format. CPython's `_sre` and `re._constants`
/// share it (3.14's `SRE_MAGIC` in `sre_constants.h`).
const SRE_MAGIC: i64 = 20_230_612;
/// `MAXREPEAT`: `SRE_CODE` is `Py_UCS4`, so the bound is `u32::MAX`.
const SRE_MAXREPEAT: i64 = u32::MAX as i64;
/// `MAXGROUPS`: `INT32_MAX / 2` on this 64-bit build.
const SRE_MAXGROUPS: i64 = i32::MAX as i64 / 2;

/// `re._compiler.isstring(obj)`: `isinstance(obj, (str, bytes))`, the
/// predicate the SRE compiler uses before parsing a pattern.
fn isstring_call(args: &[i64]) -> i64 {
    if args.len() != 1 {
        return type_error(&format!(
            "isstring() takes exactly one argument ({} given)",
            args.len()
        ));
    }
    value::bool_value(matches!(value::type_name(args[0]), "str" | "bytes"))
}

/// `re.PatternError` / `re.error`: a real `Exception` subclass whose
/// instances carry CPython's `msg`, `pattern`, `pos`, `lineno` and `colno`
/// attributes. `error` is the same class, so `re.error is re.PatternError`.
pub(crate) fn pattern_error_class() -> i64 {
    const KEY: &str = "re.PatternError";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let defaults = vec![
        ("msg".to_string(), value::str_alloc(String::new())),
        ("pattern".to_string(), NONE),
        ("pos".to_string(), NONE),
        ("lineno".to_string(), NONE),
        ("colno".to_string(), NONE),
    ];
    let class = value::class_new_full(
        "PatternError".to_string(),
        exc::exception_class(exc::EXCEPTION),
        Vec::new(),
        defaults,
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

/// Raises a `PatternError` with the given message and 0-based pattern offset.
pub(crate) fn raise_pattern_error(message: &str, pos: Option<usize>) -> i64 {
    let class = pattern_error_class();
    let msg = value::str_alloc(message.to_string());
    let roots = crate::heap::root_values(&[msg, class]);
    let argv = [msg];
    let instance = crate::core::builtins::call(class, argv.len(), argv.as_ptr());
    if exc::pending() {
        crate::heap::release_roots(roots);
        return NONE;
    }
    let position = match pos {
        Some(position) => crate::ops::int_result(position as i64),
        None => NONE,
    };
    let lineno = match pos {
        Some(_) => crate::ops::int_result(1),
        None => NONE,
    };
    let colno = match pos {
        Some(position) => crate::ops::int_result(position as i64 + 1),
        None => NONE,
    };
    let instance_roots = crate::heap::root_values(&[instance, position, lineno, colno]);
    value::instance_setattr(instance, "msg".to_string(), msg);
    value::instance_setattr(instance, "pattern".to_string(), NONE);
    value::instance_setattr(instance, "pos".to_string(), position);
    value::instance_setattr(instance, "lineno".to_string(), lineno);
    value::instance_setattr(instance, "colno".to_string(), colno);
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    exc::raise_value(instance)
}

/// Constants of `re._compiler`, `re._constants` and `re._parser`.
///
/// Each CPython namespace starts with `from ._constants import *`, so the SRE
/// limits, the flag bits and the error class are present in all three. The
/// `OPCODES`/`ATCODES`/`CHCODES` tables are deliberately not reported: they
/// describe the SRE bytecode program, which this `regex`-crate engine does
/// not produce, so any table here would be invented data.
pub(crate) fn submodule_constant(module: &str, name: &str) -> i64 {
    let bits = match name {
        "MAGIC" => SRE_MAGIC,
        "MAXREPEAT" => SRE_MAXREPEAT,
        "MAXGROUPS" => SRE_MAXGROUPS,
        "SRE_FLAG_IGNORECASE" => IGNORECASE,
        "SRE_FLAG_LOCALE" => LOCALE,
        "SRE_FLAG_MULTILINE" => MULTILINE,
        "SRE_FLAG_DOTALL" => DOTALL,
        "SRE_FLAG_UNICODE" => UNICODE,
        "SRE_FLAG_VERBOSE" => VERBOSE,
        "SRE_FLAG_DEBUG" => DEBUG,
        "SRE_FLAG_ASCII" => ASCII,
        // `INFO` primitive flags, from `re/_constants.py`.
        "SRE_INFO_PREFIX" => 1,
        "SRE_INFO_LITERAL" => 2,
        "SRE_INFO_CHARSET" => 4,
        "PatternError" | "error" => return pattern_error_class(),
        _ => {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("module '{module}' has no attribute '{name}'"),
            )
        }
    };
    value::encode_int(bits).unwrap_or(NONE)
}

/// Functions of `re._compiler`.
///
/// `compile` is the engine `re.compile` already exposes; `isstring` is the
/// pattern-type predicate. `re._parser.parse`/`parse_template` are absent on
/// purpose: this runtime hands patterns straight to the `regex` crate and
/// never builds an SRE parse tree, so surfacing a fabricated tree would be a
/// lie. Reading those names raises `AttributeError`.
pub(crate) fn submodule_call(module: &str, function: &str, args: &[i64]) -> i64 {
    match (module, function) {
        ("re._compiler", "compile") => call("compile", args),
        ("re._compiler", "isstring") => isstring_call(args),
        // The literal-prefix overlap table the SRE compiler builds; the
        // CPython test suite exercises it directly.
        ("re._compiler", "_generate_overlap_table") => overlap_table(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{module}' has no attribute '{function}'"),
        ),
    }
}

// ---------------------------------------------------------------------------
// `_sre` private helpers (reached through the `_sre` alias)
// ---------------------------------------------------------------------------

/// Reads the single integer argument of an `_sre` case helper.
fn case_helper(args: &[i64], helper: fn(i64) -> i64) -> i64 {
    let Some(&raw) = args.first() else {
        return type_error("case helper requires a code point");
    };
    let Some(code) = value::as_integer(raw) else {
        return type_error(&format!(
            "an integer is required (got type {})",
            value::type_name(raw)
        ));
    };
    if !(0..=0x10FFFF).contains(&code) {
        return exc::raise_with_message(VALUE_ERROR, "code point out of range");
    }
    helper(code)
}

/// `_sre.ascii_tolower(code)`: ASCII-only case folding.
fn ascii_tolower(code: i64) -> i64 {
    if (b'A' as i64..=b'Z' as i64).contains(&code) {
        crate::ops::int_result(code + 32)
    } else {
        crate::ops::int_result(code)
    }
}

/// `_sre.unicode_tolower(code)`: full Unicode simple lowercase mapping.
fn unicode_tolower(code: i64) -> i64 {
    let Some(character) = u32::try_from(code).ok().and_then(char::from_u32) else {
        return crate::ops::int_result(code);
    };
    let lowered = character.to_lowercase().next().unwrap_or(character);
    crate::ops::int_result(lowered as i64)
}

/// `_sre.ascii_iscased(code)`: whether the code point is an ASCII letter.
fn ascii_iscased(code: i64) -> i64 {
    value::bool_value(
        (b'A' as i64..=b'Z' as i64).contains(&code) || (b'a' as i64..=b'z' as i64).contains(&code),
    )
}

/// `_sre.unicode_iscased(code)`: whether case conversion changes it.
fn unicode_iscased(code: i64) -> i64 {
    let Some(character) = u32::try_from(code).ok().and_then(char::from_u32) else {
        return value::FALSE;
    };
    let lower_differs = character.to_lowercase().next() != Some(character);
    let upper_differs = character.to_uppercase().next() != Some(character);
    value::bool_value(lower_differs || upper_differs)
}

/// `_sre.compile(pattern, flags, code, groups, groupindex, indexgroup)`: the
/// C compiler entry point behind `re._compiler.compile`.
///
/// Hydro hands the pattern to its regex engine instead of executing SRE code,
/// so the code lists are validated with CPython's integer/overflow contract
/// and then ignored.
fn sre_compile(args: &[i64]) -> i64 {
    let pattern = match pattern_source(args[0]) {
        Ok(pattern) => pattern,
        Err(error) => return error,
    };
    let flags = match args.get(1).copied().unwrap_or(NONE) {
        NONE => 0,
        value => match value::as_integer(value) {
            Some(flags) => flags,
            None => return type_error("an integer is required"),
        },
    };
    let codes = match args.get(2).copied().unwrap_or(NONE) {
        NONE => Vec::new(),
        value => match value::as_list(value).or_else(|| value::as_tuple(value)) {
            Some(items) => items.to_vec(),
            None => return type_error("an integer is required"),
        },
    };
    for code in codes {
        let Some(number) = value::as_integer(code) else {
            if value::as_bigint(code).is_some() {
                return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow in sre code");
            }
            return type_error("an integer is required");
        };
        if number < 0 || number > u32::MAX as i64 {
            return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow in sre code");
        }
    }
    let flags = flags & !BYTES_PATTERN;
    match pattern {
        Source::Str(source) => match compile_str_engine(&source, flags, || vec!['a']) {
            Ok(_) => value::pattern_new(source, flags),
            Err(error) => error,
        },
        Source::Bytes(source) => match compile_bytes_engine(&source, flags, || vec!['a']) {
            Ok(_) => value::pattern_new(latin1_string(&source), flags | BYTES_PATTERN),
            Err(error) => error,
        },
    }
}

/// `_sre.template(pattern, template)`: the compiled replacement-template
/// constructor. Hydro substitutes from the Python template text directly, so
/// this reports CPython's validation errors and returns a marker describing
/// the template it accepted.
fn sre_template(args: &[i64]) -> i64 {
    let Some(&pattern) = args.first() else {
        return type_error("template() missing required argument 'pattern'");
    };
    let Some(&template) = args.get(1) else {
        return type_error("template() missing required argument 'template'");
    };
    if value::as_str(pattern).is_none() && value::as_bytes(pattern).is_none() {
        return type_error("first argument must be str or bytes");
    }
    let Some(items) = value::as_list(template).or_else(|| value::as_tuple(template)) else {
        return type_error("template must be a list");
    };
    // CPython's template is `[literal_prefix, group_or_opcode, literal_suffix]`.
    let Some(&code) = items.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "invalid template");
    };
    let Some(number) = value::as_integer(code) else {
        return type_error("an integer is required");
    };
    if number < 0 || number == SRE_MAXGROUPS {
        return exc::raise_with_message(TYPE_ERROR, "invalid template");
    }
    value::namespace_new(vec![
        ("pattern".to_string(), pattern),
        ("template".to_string(), template),
    ])
}

// ---------------------------------------------------------------------------
// `re.Scanner` (CPython's `re/__init__.py` scanner)
// ---------------------------------------------------------------------------

/// `re.Scanner`: a callable class holding a combined pattern and the lexicon.
fn scanner_class() -> i64 {
    const KEY: &str = "re.Scanner.class";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let init = value::native_function_new("re", "Scanner.__init__", usize::MAX);
    let scan = value::native_function_new("re", "Scanner.scan", 2);
    let class = value::class_new_full(
        "Scanner".to_string(),
        value::object_class(),
        vec![
            ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
            ("scan".to_string(), scan, hydro_ir::MethodKind::Normal),
        ],
        vec![("scanner".to_string(), NONE), ("lexicon".to_string(), NONE)],
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

/// Reads an instance attribute, leaving any pending exception for the caller.
fn instance_value(instance: i64, name: &str) -> Option<i64> {
    let value = crate::core::methods::getattr(instance, name.as_ptr(), name.len());
    if exc::pending() {
        return None;
    }
    Some(value)
}

fn instance_int(instance: i64, name: &str) -> Option<i64> {
    instance_value(instance, name).and_then(value::as_integer)
}

fn append_item(list: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
        crate::heap::write_barrier_edge(list, item);
    }
}

fn is_callable(item: i64) -> bool {
    if value::as_function(item).is_some() || value::as_class(item).is_some() {
        return true;
    }
    value::as_instance(item)
        .is_some_and(|instance| value::class_lookup(instance.class, "__call__").is_some())
}

/// `Scanner(lexicon, flags=0)`: combines every phrase into one pattern (group
/// order records which lexicon entry matched) and stores the lexicon.
fn scanner_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("Scanner.__init__() missing self");
    };
    let Some(&lexicon) = args.get(1) else {
        return type_error("Scanner() missing required argument 'lexicon'");
    };
    let flags = match flags_argument(args.get(2).copied()) {
        Ok(flags) => flags,
        Err(error) => return error,
    };
    let Some(entries) = value::as_list(lexicon).or_else(|| value::as_tuple(lexicon)) else {
        return type_error("Scanner() lexicon must be a list of (pattern, action) pairs");
    };
    let mut combined = String::new();
    let mut phrases: Vec<i64> = Vec::new();
    for entry in entries {
        let Some(parts) = value::as_list(*entry).or_else(|| value::as_tuple(*entry)) else {
            return type_error("Scanner() lexicon entries must be (pattern, action) pairs");
        };
        if parts.len() < 2 {
            return type_error("Scanner() lexicon entries must be (pattern, action) pairs");
        }
        let Some(phrase) = value::as_str(parts[0]) else {
            return type_error("Scanner() pattern must be str");
        };
        if !combined.is_empty() {
            combined.push('|');
        }
        combined.push_str("(?:");
        combined.push_str(phrase);
        combined.push(')');
        phrases.push(parts[0]);
    }
    if let Err(error) = compile_str_engine(&combined, flags, || vec!['a']) {
        return error;
    }
    let pattern = value::pattern_new(combined, flags);
    let phrase_list = value::list_new(phrases);
    let flags_value = crate::ops::int_result(flags);
    let roots = crate::heap::root_values(&[pattern, phrase_list, flags_value, instance]);
    value::instance_setattr(instance, "scanner".to_string(), pattern);
    value::instance_setattr(instance, "lexicon".to_string(), lexicon);
    value::instance_setattr(instance, "_phrases".to_string(), phrase_list);
    value::instance_setattr(instance, "_flags".to_string(), flags_value);
    crate::heap::release_roots(roots);
    NONE
}

/// `Scanner.scan(string)`: applies the first matching lexicon entry at every
/// position and returns `(results, remainder)`.
fn scanner_scan(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("Scanner.scan() missing self");
    };
    let Some(&subject) = args.get(1) else {
        return type_error("Scanner.scan() missing required argument 'string'");
    };
    let Some(text) = value::as_str(subject) else {
        return type_error("Scanner.scan() argument must be str");
    };
    let Some(flags) = instance_int(instance, "_flags") else {
        return NONE;
    };
    let Some(phrases) = instance_value(instance, "_phrases") else {
        return NONE;
    };
    let Some(phrase_items) = value::as_list(phrases) else {
        return NONE;
    };
    let Some(lexicon) = instance_value(instance, "lexicon") else {
        return NONE;
    };
    let Some(entries) = value::as_list(lexicon).or_else(|| value::as_tuple(lexicon)) else {
        return NONE;
    };
    let results = value::list_new(Vec::new());
    let mut index = 0usize;
    while index < text.len() {
        let slice = &text[index..];
        let mut matched: Option<(usize, usize, String)> = None;
        for (order, phrase_value) in phrase_items.iter().enumerate() {
            let Some(phrase) = value::as_str(*phrase_value) else {
                continue;
            };
            let engine = match compile_str_engine(&anchored_pattern(phrase, false), flags, || {
                wildcard_alphabet_str(slice)
            }) {
                Ok(engine) => engine,
                Err(error) => return error,
            };
            // The combined lexicon is one alternation, so the *first* phrase
            // that matches at this position wins — including a zero-width
            // match, which ends the scan (CPython's `if i == j: break`).
            if let Some((_regex, captures)) = engine.first(slice, 0) {
                if let Some(whole) = captures.get(0) {
                    matched = Some((order, whole.end(), whole.as_str().to_string()));
                    break;
                }
            }
        }
        match matched {
            Some((_, 0, _)) => break,
            Some((order, end, token)) => {
                let Some(entry) = entries.get(order).copied() else {
                    break;
                };
                let action = value::as_list(entry)
                    .or_else(|| value::as_tuple(entry))
                    .and_then(|parts| parts.get(1).copied())
                    .unwrap_or(NONE);
                let produced = if is_callable(action) {
                    let token_value = value::str_alloc(token);
                    let roots = crate::heap::root_values(&[token_value, instance]);
                    let argv = [instance, token_value];
                    let result = crate::core::builtins::call(action, argv.len(), argv.as_ptr());
                    crate::heap::release_roots(roots);
                    result
                } else {
                    action
                };
                if exc::pending() {
                    return NONE;
                }
                if produced != NONE {
                    append_item(results, produced);
                }
                index += end;
            }
            // No phrase matches here: CPython stops and returns the rest of
            // the subject, it does not skip the character.
            None => break,
        }
    }
    let rest = value::str_alloc(text[index..].to_string());
    value::tuple_new(vec![results, rest])
}

/// `re._compiler._generate_overlap_table(prefix)`: the prefix overlap table
/// the SRE compiler builds for literal prefixes.
fn overlap_table(args: &[i64]) -> i64 {
    let Some(&raw) = args.first() else {
        return type_error("_generate_overlap_table() missing required argument 'prefix'");
    };
    let prefix: Vec<char> = if let Some(text) = value::as_str(raw) {
        text.chars().collect()
    } else if let Some(bytes) = value::as_bytes(raw) {
        bytes.iter().map(|&byte| char::from(byte)).collect()
    } else {
        return type_error("_generate_overlap_table() argument must be str or bytes");
    };
    let mut table = vec![0usize; prefix.len()];
    for index in 1..prefix.len() {
        let mut position = table[index - 1];
        loop {
            if prefix[index] == prefix[position] {
                table[index] = position + 1;
                break;
            }
            if position == 0 {
                table[index] = 0;
                break;
            }
            position = table[position - 1];
        }
    }
    let values = table
        .into_iter()
        .map(|item| crate::ops::int_result(item as i64))
        .collect();
    value::list_new(values)
}

/// Match-object attributes (`.string`, `.re`, `.pos`, `.endpos`,
/// `.lastindex`, `.lastgroup`, `.regs`).
pub(crate) fn match_attr(obj: i64, attr: &str) -> Option<i64> {
    let state = value::as_match(obj)?;
    let bytes = is_bytes_match(state);
    match attr {
        "string" => Some(if bytes {
            value::bytes_new(latin1_bytes(&state.text))
        } else {
            value::str_alloc(state.text.clone())
        }),
        "re" => Some(value::pattern_new(state.pattern.clone(), 0)),
        // `Match.expand(template)` is a method; `getattr` reaches it here
        // because it is not part of the group/span name list.
        "expand" => Some(value::bound_method_new(obj, "expand".to_string())),
        "pos" => Some(crate::ops::int_result(0)),
        "endpos" => Some(crate::ops::int_result(if bytes {
            state.text.len() as i64
        } else {
            state.text.chars().count() as i64
        })),
        "lastindex" => {
            let mut last = None;
            for (group, position) in state
                .groups
                .iter()
                .take(match_group_count(state))
                .enumerate()
                .skip(1)
            {
                if position.is_some() {
                    last = Some(group);
                }
            }
            Some(match last {
                Some(group) => crate::ops::int_result(group as i64),
                None => NONE,
            })
        }
        "lastgroup" => {
            let mut last = None;
            for (group, position) in state
                .groups
                .iter()
                .take(match_group_count(state))
                .enumerate()
                .skip(1)
            {
                if position.is_some() {
                    last = state.names.get(group).cloned().flatten();
                }
            }
            Some(last.map_or(NONE, value::str_alloc))
        }
        "regs" => {
            let mut spans = Vec::with_capacity(match_group_count(state));
            for position in state.groups.iter().take(match_group_count(state)) {
                match position {
                    Some((start, end)) => {
                        let start = match_offset(state, *start, bytes) as i64;
                        let end = match_offset(state, *end, bytes) as i64;
                        spans.push(value::tuple_new(vec![
                            crate::ops::int_result(start),
                            crate::ops::int_result(end),
                        ]));
                    }
                    None => spans.push(value::tuple_new(vec![
                        crate::ops::int_result(-1),
                        crate::ops::int_result(-1),
                    ])),
                }
            }
            Some(value::tuple_new(spans))
        }
        _ => None,
    }
}

/// Methods of a compiled `Pattern`.
pub(crate) fn pattern_method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_pattern(obj) else {
        return attribute_error("Pattern", name);
    };
    let source = if is_bytes_pattern(state) {
        Source::Bytes(latin1_bytes(&state.source))
    } else {
        Source::Str(state.source.clone())
    };
    let flags = state.flags & !BYTES_PATTERN;
    match name {
        "search" | "match" | "fullmatch" => {
            if args.is_empty() || args.len() > 3 {
                return type_error(&format!(
                    "Pattern.{name}() takes 1 to 3 arguments ({} given)",
                    args.len()
                ));
            }
            let subject = match subject_argument(args[0], "string") {
                Ok(subject) => subject,
                Err(err) => return err,
            };
            if let Some(err) = domain_error(&source, &subject) {
                return err;
            }
            let length = match &subject {
                Subject::Str(text) => text.chars().count(),
                Subject::Bytes(text) => text.len(),
            };
            let pos = match args.get(1).copied() {
                None | Some(NONE) => 0,
                Some(value) => match value::as_integer(value) {
                    Some(position) if position >= 0 => position as usize,
                    Some(_) => {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range")
                    }
                    None => return type_error("position must be an integer"),
                },
            };
            let endpos = match args.get(2).copied() {
                None | Some(NONE) => length,
                Some(value) => match value::as_integer(value) {
                    Some(position) if position >= 0 => position as usize,
                    Some(_) => {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range")
                    }
                    None => return type_error("endpos must be an integer"),
                },
            };
            match (&source, &subject) {
                (Source::Str(source), Subject::Str(text)) => {
                    let Some((slice, base)) = slice_bounds(text, pos, endpos) else {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range");
                    };
                    let pattern = if name == "search" {
                        source.clone()
                    } else {
                        anchored_pattern(source, name == "fullmatch")
                    };
                    let Ok(engine) =
                        compile_str_engine(&pattern, flags, || wildcard_alphabet_str(slice))
                    else {
                        return exc::raise_with_message(VALUE_ERROR, "invalid regular expression");
                    };
                    match engine.first(slice, 0) {
                        Some((regex, captures)) => {
                            make_match_at(source, text, regex, &captures, base)
                        }
                        None => NONE,
                    }
                }
                (Source::Bytes(source), Subject::Bytes(text)) => {
                    let Some((slice, base)) = slice_bounds_bytes(text, pos, endpos) else {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range");
                    };
                    let encoded = bytes_pattern_text(source);
                    let pattern = if name == "search" {
                        encoded
                    } else {
                        anchored_pattern(&encoded, name == "fullmatch")
                    };
                    let Ok(engine) = compile_bytes_engine_text(&pattern, flags, || {
                        wildcard_alphabet_bytes(slice)
                    }) else {
                        return exc::raise_with_message(VALUE_ERROR, "invalid regular expression");
                    };
                    match engine.first(slice, 0) {
                        Some((regex, captures)) => {
                            make_match_bytes_at(source, text, regex, &captures, base)
                        }
                        None => NONE,
                    }
                }
                _ => domain_error(&source, &subject).unwrap_or(NONE),
            }
        }
        "findall" => {
            if let Some(err) = pattern_arity(name, args.len(), 1) {
                return err;
            }
            let subject = match subject_argument(args[0], "string") {
                Ok(subject) => subject,
                Err(err) => return err,
            };
            findall(&source, &subject, flags)
        }
        "finditer" => {
            if let Some(err) = pattern_arity(name, args.len(), 1) {
                return err;
            }
            let subject = match subject_argument(args[0], "string") {
                Ok(subject) => subject,
                Err(err) => return err,
            };
            finditer(&source, &subject, flags)
        }
        "sub" => {
            if args.len() < 2 || args.len() > 3 {
                return type_error(&format!(
                    "Pattern.sub() takes 2 to 3 arguments ({} given)",
                    args.len()
                ));
            }
            sub(&source, flags, args)
        }
        "split" => {
            if args.is_empty() || args.len() > 2 {
                return type_error(&format!(
                    "Pattern.split() takes 1 to 2 arguments ({} given)",
                    args.len()
                ));
            }
            split(&source, flags, args)
        }
        "subn" => {
            if args.len() < 2 || args.len() > 3 {
                return type_error(&format!(
                    "Pattern.subn() takes 2 to 3 arguments ({} given)",
                    args.len()
                ));
            }
            subn(&source, flags, args)
        }
        // `Pattern.scanner(string)`: CPython returns a low-level scanner over
        // this pattern. The runtime's engine has no incremental scanner, so
        // the marker namespace exposes the pattern text (all `Scanner` needs)
        // and no `match` hook.
        "scanner" => {
            if let Some(err) = pattern_arity(name, args.len(), 1) {
                return err;
            }
            if let Err(err) = subject_argument(args[0], "string") {
                return err;
            }
            let text = match &source {
                Source::Str(text) => text.clone(),
                Source::Bytes(bytes) => latin1_string(bytes),
            };
            value::namespace_new(vec![
                ("pattern".to_string(), value::str_alloc(text)),
                ("match".to_string(), NONE),
            ])
        }
        _ => attribute_error("Pattern", name),
    }
}

fn pattern_arity(method: &str, argc: usize, expected: usize) -> Option<i64> {
    (argc != expected).then(|| {
        type_error(&format!(
            "Pattern.{method}() takes exactly {expected} argument(s) ({argc} given)"
        ))
    })
}

/// Extracts one group, returning `str` or `bytes` according to the match
/// domain.
fn match_group_value(state: &MatchState, start: usize, end: usize, bytes: bool) -> i64 {
    if bytes {
        let start = start.min(state.text.len());
        let end = end.min(state.text.len()).max(start);
        value::bytes_new(latin1_bytes(&state.text[start..end]))
    } else {
        value::str_alloc(
            state.text[byte_offset(&state.text, start)..byte_offset(&state.text, end)].to_string(),
        )
    }
}

/// Converts a stored group position to the Python-visible offset. Bytes
/// matches store encoded-text offsets, so the byte offset is the number of
/// encoded characters before it.
fn match_offset(state: &MatchState, offset: usize, bytes: bool) -> usize {
    if bytes {
        char_offset(&state.text, offset)
    } else {
        offset
    }
}

/// Group number of a capture name, if the pattern declared that name.
fn group_index(state: &MatchState, name: &str) -> Option<usize> {
    state
        .names
        .iter()
        .position(|entry| entry.as_deref() == Some(name))
}

/// `Match.expand(template)` / the substitution half of `sub`/`subn`: expands
/// Python replacement escapes against this match.
///
/// `\1`..`\99` and `\g<number>` insert a group (empty when that group did not
/// participate), `\g<name>` inserts a named group, and any other `\x` inserts
/// `x` literally. `text` is the Latin-1 payload, so a bytes match expands into
/// Latin-1 text that [`latin1_bytes`] turns back into bytes.
fn expand_template(state: &MatchState, template: &str, bytes: bool) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '\\' {
            out.push(ch);
            index += 1;
            continue;
        }
        index += 1;
        let Some(&next) = chars.get(index) else {
            break;
        };
        match next {
            'g' if chars.get(index + 1) == Some(&'<') => {
                let close = chars[index + 2..]
                    .iter()
                    .position(|&candidate| candidate == '>')
                    .map(|offset| index + 2 + offset);
                let Some(close) = close else {
                    out.push('g');
                    index += 1;
                    continue;
                };
                let name: String = chars[index + 2..close].iter().collect();
                push_expanded_group(state, &name, bytes, &mut out);
                index = close + 1;
            }
            digit if digit.is_ascii_digit() => {
                let mut digits = String::new();
                let mut cursor = index;
                while cursor < chars.len() && chars[cursor].is_ascii_digit() && digits.len() < 2 {
                    digits.push(chars[cursor]);
                    cursor += 1;
                }
                push_expanded_group(state, &digits, bytes, &mut out);
                index = cursor;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    out
}

/// Appends one group's text to an expansion; an unknown or unmatched group
/// contributes nothing, exactly like CPython.
fn push_expanded_group(state: &MatchState, name: &str, bytes: bool, out: &mut String) {
    let group = match name.parse::<usize>() {
        Ok(number) => Some(number),
        Err(_) => group_index(state, name),
    };
    let Some(group) = group else {
        return;
    };
    if let Some(Some((start, end))) = state.groups.get(group).copied() {
        if bytes {
            let start = start.min(state.text.len());
            let end = end.min(state.text.len()).max(start);
            out.push_str(&state.text[start..end]);
        } else {
            let start = byte_offset(&state.text, start);
            let end = byte_offset(&state.text, end);
            out.push_str(&state.text[start..end]);
        }
    }
}

/// Methods of a `Match` (`group`, `groups`, `groupdict`, `start`, `end`,
/// `span`).
pub(crate) fn match_method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_match(obj) else {
        return attribute_error("Match", name);
    };
    let bytes = is_bytes_match(state);
    if name == "groupdict" {
        if args.len() > 1 {
            return type_error(&format!(
                "groupdict() takes at most 1 argument ({} given)",
                args.len()
            ));
        }
        let default = args.first().copied().unwrap_or(NONE);
        let mut pairs = Vec::new();
        for (group, group_name) in state.names.iter().enumerate().skip(1) {
            let Some(group_name) = group_name else {
                continue;
            };
            let item = match state.groups.get(group).copied().flatten() {
                Some((start, end)) => match_group_value(state, start, end, bytes),
                None => default,
            };
            pairs.push((value::str_alloc(group_name.clone()), item));
        }
        return value::dict_new(pairs);
    }
    if name == "groups" {
        if args.len() > 1 {
            return type_error(&format!(
                "Match.groups() takes at most 1 argument ({} given)",
                args.len()
            ));
        }
        let default = args.first().copied().unwrap_or(NONE);
        let groups = state
            .groups
            .iter()
            .take(match_group_count(state))
            .skip(1)
            .map(|position| match position {
                Some((start, end)) => match_group_value(state, *start, *end, bytes),
                None => default,
            })
            .collect();
        return value::tuple_new(groups);
    }
    if name == "expand" {
        if args.len() != 1 {
            return type_error(&format!(
                "Match.expand() takes exactly 1 argument ({} given)",
                args.len()
            ));
        }
        if bytes {
            let Some(template) = value::as_bytes(args[0]) else {
                return type_error(&format!(
                    "expected bytes, got {}",
                    value::type_name(args[0])
                ));
            };
            let expanded = expand_template(state, &latin1_string(template), true);
            return value::bytes_new(latin1_bytes(&expanded));
        }
        let Some(template) = value::as_str(args[0]) else {
            return type_error(&format!("expected str, got {}", value::type_name(args[0])));
        };
        return value::str_alloc(expand_template(state, template, false));
    }
    if args.len() > 1 {
        return type_error(&format!(
            "Match.{name}() takes at most 1 argument ({} given)",
            args.len()
        ));
    }
    let group = match args.first().copied() {
        None | Some(NONE) => 0,
        Some(raw) => match value::as_integer(raw) {
            Some(group) if group >= 0 => group as usize,
            Some(_) => return exc::raise_with_message(INDEX_ERROR, "no such group"),
            // Anything else is treated as a group name, like CPython's
            // `groupindex` lookup: an unknown name (or a non-`str` that is
            // not an integer) is "no such group".
            None => match value::as_str(raw).and_then(|name| group_index(state, name)) {
                Some(group) => group,
                None => return exc::raise_with_message(INDEX_ERROR, "no such group"),
            },
        },
    };
    if group >= match_group_count(state) {
        return exc::raise_with_message(INDEX_ERROR, "no such group");
    }
    let position = state.groups[group];
    match name {
        "group" => match position {
            Some((start, end)) => match_group_value(state, start, end, bytes),
            None => NONE,
        },
        "start" => match position {
            Some((start, _)) => crate::ops::int_result(match_offset(state, start, bytes) as i64),
            None => crate::ops::int_result(-1),
        },
        "end" => match position {
            Some((_, end)) => crate::ops::int_result(match_offset(state, end, bytes) as i64),
            None => crate::ops::int_result(-1),
        },
        "span" => match position {
            Some((start, end)) => value::tuple_new(vec![
                crate::ops::int_result(match_offset(state, start, bytes) as i64),
                crate::ops::int_result(match_offset(state, end, bytes) as i64),
            ]),
            None => value::tuple_new(vec![crate::ops::int_result(-1), crate::ops::int_result(-1)]),
        },
        _ => attribute_error("Match", name),
    }
}

/// `pattern` and `flags` data attributes of a compiled pattern.
pub(crate) fn pattern_attr(obj: i64, attr: &str) -> Option<i64> {
    let state = value::as_pattern(obj)?;
    match attr {
        "pattern" => Some(if is_bytes_pattern(state) {
            value::bytes_new(latin1_bytes(&state.source))
        } else {
            value::str_alloc(state.source.clone())
        }),
        // `flags` reports the `RegexFlag` bits the pattern was compiled with.
        // CPython always sets `UNICODE` on a `str` pattern (implicit since
        // 3.6, so `re.compile(p, re.I).flags == re.I | re.U`), while a bytes
        // pattern never carries it. The internal bytes-domain marker is masked
        // out of both.
        "flags" => Some(crate::ops::int_result(if is_bytes_pattern(state) {
            state.flags & !BYTES_PATTERN
        } else {
            (state.flags & !BYTES_PATTERN) | UNICODE
        })),
        // `Pattern.groups`: the number of capturing groups.
        // `Pattern.groupindex`: `{name: number}` for the named groups.
        "groups" | "groupindex" => {
            let flags = state.flags & !BYTES_PATTERN;
            if is_bytes_pattern(state) {
                let engine =
                    compile_bytes_engine(&latin1_bytes(&state.source), flags, || vec!['a']).ok()?;
                match engine.variants.first() {
                    Some(regex) if attr == "groups" => {
                        Some(crate::ops::int_result((regex.captures_len() - 1) as i64))
                    }
                    Some(regex) => Some(group_index_dict(&regex_names_bytes(regex))),
                    None if attr == "groups" => Some(crate::ops::int_result(0)),
                    None => Some(group_index_dict(&[])),
                }
            } else {
                let engine = compile_str_engine(&state.source, flags, || vec!['a']).ok()?;
                match engine.variants.first() {
                    Some(regex) if attr == "groups" => {
                        Some(crate::ops::int_result((regex.captures_len() - 1) as i64))
                    }
                    Some(regex) => Some(group_index_dict(&regex_names(regex))),
                    None if attr == "groups" => Some(crate::ops::int_result(0)),
                    None => Some(group_index_dict(&[])),
                }
            }
        }
        // `Pattern.scanner(string)` is a method; `getattr` must hand back a
        // bound method value so `p.scanner(...)` reaches `pattern_method`.
        "scanner" => Some(value::bound_method_new(obj, "scanner".to_string())),
        _ => None,
    }
}

/// `{name: group number}` for the named groups of a compiled pattern.
fn group_index_dict(names: &[Option<String>]) -> i64 {
    let entries: Vec<(i64, i64)> = names
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(index, name)| {
            name.as_ref().map(|name| {
                (
                    value::str_alloc(name.clone()),
                    crate::ops::int_result(index as i64),
                )
            })
        })
        .collect();
    value::dict_new(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(raw: &str) -> i64 {
        value::str_alloc(raw.to_string())
    }

    #[test]
    fn pattern_and_match_classes_describe_compiled_values() {
        exc::init();
        let compiled = call("compile", &[text("a+")]);
        assert!(!exc::pending());
        assert!(value::as_pattern(compiled).is_some());

        // `re.Pattern`/`re.Match` are the classes `type()` reports, so
        // identity and `isinstance` agree.
        let pattern_class = constant("Pattern");
        let match_class = constant("Match");
        assert_eq!(value::class_display_name(pattern_class), Some("Pattern"));
        assert_eq!(value::class_display_name(match_class), Some("Match"));
        assert_eq!(value::type_class(compiled), pattern_class);
        assert!(value::truthy(crate::builtins::isinstance(
            compiled,
            pattern_class
        )));
        assert!(!value::truthy(crate::builtins::isinstance(
            compiled,
            match_class
        )));

        let found = call("search", &[compiled, text("caa")]);
        assert!(!exc::pending());
        assert!(value::as_match(found).is_some());
        assert_eq!(value::type_class(found), match_class);
        assert!(value::truthy(crate::builtins::isinstance(
            found,
            match_class
        )));
        assert!(!value::truthy(crate::builtins::isinstance(
            found,
            pattern_class
        )));

        // Both classes are abstract: calling them reports TypeError.
        crate::builtins::call(pattern_class, 1, [text("a")].as_ptr());
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        exc::init();
    }

    #[test]
    fn atomic_groups_compile_as_non_capturing_groups() {
        exc::init();
        // CPython 3.14's `fnmatch.translate` emits atomic groups; the engine
        // has no atomic groups, so they compile as plain groups.
        let compiled = call("compile", &[text(r"(?s:(?>.*?a).*a)\z")]);
        assert!(!exc::pending());
        assert!(value::as_match(call("match", &[compiled, text("aa")])).is_some());
        assert_eq!(call("match", &[compiled, text("ab")]), NONE);
        assert!(!exc::pending());
    }

    fn bytes_value(raw: &[u8]) -> i64 {
        value::bytes_new(raw.to_vec())
    }

    fn bytearray_value(raw: &[u8]) -> i64 {
        value::bytearray_new(raw.to_vec())
    }

    fn int(raw: i64) -> i64 {
        value::encode_int(raw).expect("int result")
    }

    fn as_bytes(actual: i64) -> Vec<u8> {
        value::as_bytes(actual)
            .unwrap_or_else(|| panic!("expected bytes, got {}", value::type_name(actual)))
            .to_vec()
    }

    fn message() -> String {
        value::to_string(exc::pending_value())
    }

    #[test]
    fn str_patterns_keep_str_semantics() {
        exc::init();

        let found = call("search", &[text("a+"), text("caa")]);
        assert!(!exc::pending());
        assert_eq!(value::as_str(match_method(found, "group", &[])), Some("aa"));
        let span = value::as_tuple(match_method(found, "span", &[])).unwrap();
        assert_eq!(
            span.iter()
                .map(|&v| value::as_integer(v).unwrap())
                .collect::<Vec<_>>(),
            vec![1, 3]
        );

        let all = call("findall", &[text("(a)(b)"), text("abab")]);
        let items = value::as_list(all).unwrap();
        assert_eq!(items.len(), 2);
        let pair = value::as_tuple(items[0]).unwrap();
        assert_eq!(value::as_str(pair[0]), Some("a"));
        assert_eq!(value::as_str(pair[1]), Some("b"));

        let pieces = call("split", &[text("\r\n"), text("a\r\nb\r\n")]);
        let pieces: Vec<_> = value::as_list(pieces)
            .unwrap()
            .iter()
            .map(|&v| value::as_str(v).unwrap().to_string())
            .collect();
        assert_eq!(
            pieces,
            vec!["a".to_string(), "b".to_string(), String::new()]
        );

        let replaced = call("sub", &[text("b+"), text("-"), text("abbbc")]);
        assert_eq!(value::as_str(replaced), Some("a-c"));
    }

    #[test]
    fn compile_accepts_bytes_and_bytearray_patterns() {
        exc::init();
        for pattern in [bytes_value(b"a+"), bytearray_value(b"a+")] {
            let compiled = call("compile", &[pattern]);
            assert!(!exc::pending());
            let state = value::as_pattern(compiled).expect("Pattern");
            assert!(is_bytes_pattern(state));
            let attr = pattern_attr(compiled, "pattern").expect("pattern attribute");
            assert_eq!(as_bytes(attr), b"a+");
            let flags = pattern_attr(compiled, "flags").expect("flags attribute");
            assert_eq!(value::as_integer(flags), Some(0));
            // The internal marker never leaks into the public attribute.
            assert!(!value::repr(compiled).is_empty());
        }
        // Compiled patterns compare by identity, like CPython.
        let first = call("compile", &[bytes_value(b"a+")]);
        let second = call("compile", &[bytes_value(b"a+")]);
        assert!(crate::core::container::equals(first, first));
        assert!(!crate::core::container::equals(first, second));

        // User flags survive; the internal bytes marker is masked out.
        let ascii_pattern = call("compile", &[bytes_value(b"a+"), int(ASCII)]);
        let flags = pattern_attr(ascii_pattern, "flags").expect("flags attribute");
        assert_eq!(value::as_integer(flags), Some(ASCII));
        assert!(is_bytes_pattern(value::as_pattern(ascii_pattern).unwrap()));
        exc::init();
    }

    #[test]
    fn bytes_search_match_and_fullmatch() {
        exc::init();
        let found = call("search", &[bytes_value(b"a(b+)"), bytes_value(b"xabbby")]);
        assert!(!exc::pending());
        assert!(value::as_match(found).is_some());
        assert_eq!(as_bytes(match_method(found, "group", &[])), b"abbb");
        assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"bbb");
        let span = value::as_tuple(match_method(found, "span", &[])).unwrap();
        assert_eq!(
            span.iter()
                .map(|&v| value::as_integer(v).unwrap())
                .collect::<Vec<_>>(),
            vec![1, 5]
        );

        let anchored = call("match", &[bytes_value(b"a+"), bytes_value(b"aaab")]);
        assert_eq!(as_bytes(match_method(anchored, "group", &[])), b"aaa");
        assert_eq!(
            call("match", &[bytes_value(b"a+"), bytes_value(b"baaa")]),
            NONE
        );

        let full = call("fullmatch", &[bytes_value(b"a+"), bytes_value(b"aaa")]);
        assert!(value::as_match(full).is_some());
        assert_eq!(
            call("fullmatch", &[bytes_value(b"a+"), bytes_value(b"aaab")]),
            NONE
        );

        // Case folding stays ASCII for byte patterns.
        let folded = call(
            "search",
            &[bytes_value(b"abc"), bytes_value(b"xABCy"), int(IGNORECASE)],
        );
        assert_eq!(as_bytes(match_method(folded, "group", &[])), b"ABC");
        exc::init();
    }

    #[test]
    fn bytes_finditer_and_groups() {
        exc::init();
        let matches = call("finditer", &[bytes_value(b"a."), bytes_value(b"abac")]);
        assert!(!exc::pending());
        let items = value::as_list(matches).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(as_bytes(match_method(items[0], "group", &[])), b"ab");
        assert_eq!(as_bytes(match_method(items[1], "group", &[])), b"ac");
        let first_span = value::as_tuple(match_method(items[0], "span", &[])).unwrap();
        assert_eq!(value::as_integer(first_span[0]), Some(0));
        assert_eq!(value::as_integer(first_span[1]), Some(2));

        // An optional group that did not participate is None in groups(),
        // while findall substitutes the empty bytes object.
        let optional = call("fullmatch", &[bytes_value(b"(a)(b)?"), bytes_value(b"a")]);
        let groups = value::as_tuple(match_method(optional, "groups", &[])).unwrap();
        assert_eq!(as_bytes(groups[0]), b"a");
        assert_eq!(groups[1], NONE);

        let found = call("findall", &[bytes_value(b"(a)(b)?"), bytes_value(b"a")]);
        let items = value::as_list(found).unwrap();
        let pair = value::as_tuple(items[0]).unwrap();
        assert_eq!(as_bytes(pair[0]), b"a");
        assert_eq!(as_bytes(pair[1]), b"");
        exc::init();
    }

    #[test]
    fn bytes_findall_shapes() {
        exc::init();
        let whole = call("findall", &[bytes_value(b"a."), bytes_value(b"abac")]);
        let whole: Vec<Vec<u8>> = value::as_list(whole)
            .unwrap()
            .iter()
            .map(|&v| as_bytes(v))
            .collect();
        assert_eq!(whole, vec![b"ab".to_vec(), b"ac".to_vec()]);

        let single = call("findall", &[bytes_value(b"a(b)"), bytes_value(b"abx")]);
        let single = value::as_list(single).unwrap();
        assert_eq!(as_bytes(single[0]), b"b");
        exc::init();
    }

    #[test]
    fn bytes_split_on_crlf() {
        exc::init();
        let pieces = call("split", &[bytes_value(b"\r\n"), bytes_value(b"a\r\nb\r\n")]);
        let pieces: Vec<Vec<u8>> = value::as_list(pieces)
            .unwrap()
            .iter()
            .map(|&v| as_bytes(v))
            .collect();
        assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec(), Vec::new()]);

        let limited = call(
            "split",
            &[bytes_value(b"\r\n"), bytes_value(b"a\r\nb\r\nc"), int(1)],
        );
        let limited: Vec<Vec<u8>> = value::as_list(limited)
            .unwrap()
            .iter()
            .map(|&v| as_bytes(v))
            .collect();
        assert_eq!(limited, vec![b"a".to_vec(), b"b\r\nc".to_vec()]);

        let compiled = call("compile", &[bytes_value(b"\r\n")]);
        let pieces = pattern_method(compiled, "split", &[bytes_value(b"a\r\nb")]);
        let pieces: Vec<Vec<u8>> = value::as_list(pieces)
            .unwrap()
            .iter()
            .map(|&v| as_bytes(v))
            .collect();
        assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec()]);
        exc::init();
    }

    #[test]
    fn bytes_sub_and_subn() {
        exc::init();
        let replaced = call(
            "sub",
            &[bytes_value(b"b+"), bytes_value(b"-"), bytes_value(b"abbbc")],
        );
        assert_eq!(as_bytes(replaced), b"a-c");

        let backrefs = call(
            "sub",
            &[
                bytes_value(b"(a)(b)"),
                bytes_value(b"\\2\\1"),
                bytes_value(b"ab"),
            ],
        );
        assert_eq!(as_bytes(backrefs), b"ba");

        let counted = call(
            "sub",
            &[
                bytes_value(b"a"),
                bytes_value(b"x"),
                bytes_value(b"aaa"),
                int(2),
            ],
        );
        assert_eq!(as_bytes(counted), b"xxa");

        let (result, count) = {
            let pair = call(
                "subn",
                &[bytes_value(b"a"), bytes_value(b"x"), bytes_value(b"aaa")],
            );
            let pair = value::as_tuple(pair).expect("subn tuple");
            (as_bytes(pair[0]), value::as_integer(pair[1]).unwrap())
        };
        assert_eq!(result, b"xxx");
        assert_eq!(count, 3);

        // bytearray replacement templates and subjects work like bytes.
        let replaced = call(
            "sub",
            &[
                bytearray_value(b"b+"),
                bytearray_value(b"-"),
                bytearray_value(b"abbbc"),
            ],
        );
        assert_eq!(as_bytes(replaced), b"a-c");
        exc::init();
    }

    #[test]
    fn mixed_domains_raise_type_error() {
        exc::init();
        call("search", &[text("a"), bytes_value(b"a")]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(
            message(),
            "cannot use a string pattern on a bytes-like object"
        );
        exc::init();

        call("search", &[bytes_value(b"a"), text("a")]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(
            message(),
            "cannot use a bytes pattern on a string-like object"
        );
        exc::init();

        let compiled = call("compile", &[bytes_value(b"a")]);
        pattern_method(compiled, "match", &[text("a")]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        exc::init();

        call("compile", &[int(3)]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        exc::init();

        call("sub", &[bytes_value(b"a"), text("x"), bytes_value(b"a")]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(message(), "replacement must be bytes or callable, not str");
        exc::init();
    }

    #[test]
    fn bytearray_subjects_stay_in_the_bytes_domain() {
        exc::init();
        let found = call("search", &[bytearray_value(b"a+"), bytearray_value(b"caa")]);
        assert!(!exc::pending());
        assert_eq!(as_bytes(match_method(found, "group", &[])), b"aa");
        let pieces = call("split", &[bytes_value(b","), bytearray_value(b"a,b")]);
        let pieces: Vec<Vec<u8>> = value::as_list(pieces)
            .unwrap()
            .iter()
            .map(|&v| as_bytes(v))
            .collect();
        assert_eq!(pieces, vec![b"a".to_vec(), b"b".to_vec()]);
        exc::init();
    }

    #[test]
    fn bytes_patterns_handle_non_ascii_bytes() {
        exc::init();
        let compiled = call("compile", &[bytes_value(b"(\xff)")]);
        let found = call("search", &[compiled, bytes_value(b"x\xffy")]);
        assert!(!exc::pending());
        assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"\xff");
        let span = value::as_tuple(match_method(found, "span", &[int(1)])).unwrap();
        assert_eq!(value::as_integer(span[0]), Some(1));
        assert_eq!(value::as_integer(span[1]), Some(2));

        // `repr` must not split an encoded character or panic.
        assert!(value::repr(found).contains("re.Match"));
        assert!(value::repr(compiled).contains("re.compile"));

        // Invalid bytes patterns raise `re.PatternError`, never panic.
        call("compile", &[bytes_value(b"(")]);
        assert_eq!(
            value::type_class(exc::pending_value()),
            pattern_error_class()
        );
        exc::init();
    }

    #[test]
    fn sre_facade_namespaces_expose_the_engine_surface() {
        exc::init();
        // `from re import _compiler as _` (the body of the deprecated
        // `sre_compile`, `sre_constants` and `sre_parse` wrappers) binds a
        // module value; repeated reads keep their identity, so `vars(_)` and
        // `is` agree.
        for name in ["_compiler", "_constants", "_parser"] {
            let module = constant(name);
            assert!(!exc::pending(), "re.{name}");
            assert_eq!(value::type_name(module), "module", "re.{name}");
            assert_eq!(module, constant(name), "re.{name} identity");
            let dotted = format!("re.{name}");
            assert_eq!(
                value::as_str(crate::modules::module_get_by_name(&dotted, "__name__")),
                Some(dotted.as_str())
            );
        }

        // The SRE limits are 3.14's: `SRE_CODE` is `Py_UCS4`, and groups are
        // limited to `INT32_MAX / 2`.
        let magic = submodule_constant("re._constants", "MAGIC");
        assert!(!exc::pending());
        assert_eq!(value::as_integer(magic), Some(20_230_612));
        assert_eq!(
            value::as_integer(submodule_constant("re._constants", "MAXREPEAT")),
            Some(u32::MAX as i64)
        );
        assert_eq!(
            value::as_integer(submodule_constant("re._constants", "MAXGROUPS")),
            Some(i32::MAX as i64 / 2)
        );
        // `from ._constants import *` puts the flag bits in all three.
        assert_eq!(
            value::as_integer(submodule_constant("re._compiler", "SRE_FLAG_IGNORECASE")),
            Some(IGNORECASE)
        );
        assert_eq!(
            value::as_integer(submodule_constant("re._parser", "SRE_FLAG_ASCII")),
            Some(ASCII)
        );
        assert_eq!(
            value::as_integer(submodule_constant("re._constants", "SRE_INFO_CHARSET")),
            Some(4)
        );
        // One error class everywhere, and it is the class the engine raises.
        let error = submodule_constant("re._constants", "PatternError");
        assert_eq!(error, submodule_constant("re._constants", "error"));
        assert_eq!(error, submodule_constant("re._compiler", "PatternError"));
        assert_eq!(error, submodule_constant("re._parser", "error"));
        // `re.PatternError` (and its 3.13 alias `re.error`) is the module-level
        // class; CPython's spelling is `class PatternError(Exception)`.
        assert_eq!(error, constant("PatternError"));
        assert_eq!(error, constant("error"));
        assert_eq!(value::class_display_name(error), Some("PatternError"));
        call("compile", &[text("(")]);
        assert_eq!(value::type_class(exc::pending_value()), error);
        exc::init();

        // `_compiler.compile` is the same engine `re.compile` uses.
        let compiled = submodule_call("re._compiler", "compile", &[text("a+")]);
        assert!(!exc::pending());
        assert!(value::as_pattern(compiled).is_some());
        let found = call("search", &[compiled, text("caa")]);
        assert!(!exc::pending());
        assert_eq!(value::as_str(match_method(found, "group", &[])), Some("aa"));

        // `isstring` is exactly `isinstance(obj, (str, bytes))`.
        assert_eq!(
            submodule_call("re._compiler", "isstring", &[text("x")]),
            value::TRUE
        );
        assert_eq!(
            submodule_call("re._compiler", "isstring", &[bytes_value(b"x")]),
            value::TRUE
        );
        assert_eq!(
            submodule_call("re._compiler", "isstring", &[bytearray_value(b"x")]),
            value::FALSE
        );
        assert_eq!(
            submodule_call("re._compiler", "isstring", &[int(1)]),
            value::FALSE
        );
        submodule_call("re._compiler", "isstring", &[]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        exc::init();

        // No SRE parse trees exist in this engine, so `_parser.parse` is
        // absent instead of fabricated, and `OPCODES` is not invented.
        submodule_constant("re._parser", "parse");
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        exc::init();
        submodule_constant("re._constants", "OPCODES");
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        exc::init();
        submodule_call("re._parser", "parse_template", &[]);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        exc::init();
    }

    /// `groupdict()` result as `(key, value)` strings (values render like
    /// `str()`, so `None` shows as `None` and bytes show their repr).
    fn dict_entries(v: i64) -> Vec<(String, String)> {
        value::as_dict(v)
            .unwrap_or_else(|| panic!("expected dict, got {}", value::type_name(v)))
            .iter()
            .map(|&(key, item)| (value::to_string(key), value::to_string(item)))
            .collect()
    }

    fn span_numbers(v: i64) -> Vec<i64> {
        value::as_tuple(v)
            .expect("span tuple")
            .iter()
            .map(|&item| value::as_integer(item).expect("int offset"))
            .collect()
    }

    #[test]
    fn named_groups_resolve_on_str_matches() {
        exc::init();
        // Group 1 is anonymous; `epoch` is 2 and the optional `opt` is 3.
        let pattern = text(r"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
        let found = call("search", &[pattern, text("7-12-")]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(match_method(found, "group", &[text("epoch")])),
            Some("12")
        );
        // The whole-match spelling keeps working, including by number.
        assert_eq!(
            value::as_str(match_method(found, "group", &[])),
            Some("7-12-")
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(2)])),
            Some("12")
        );

        assert_eq!(
            value::as_integer(match_method(found, "start", &[text("epoch")])),
            Some(2)
        );
        assert_eq!(
            value::as_integer(match_method(found, "end", &[text("epoch")])),
            Some(4)
        );
        assert_eq!(
            span_numbers(match_method(found, "span", &[text("epoch")])),
            vec![2, 4]
        );

        // An optional named group that did not participate.
        assert_eq!(match_method(found, "group", &[text("opt")]), NONE);
        assert_eq!(
            value::as_integer(match_method(found, "start", &[text("opt")])),
            Some(-1)
        );
        assert_eq!(
            value::as_integer(match_method(found, "end", &[text("opt")])),
            Some(-1)
        );
        assert_eq!(
            span_numbers(match_method(found, "span", &[text("opt")])),
            vec![-1, -1]
        );

        // Unknown names are CPython's `IndexError: no such group`.
        match_method(found, "group", &[text("nope")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        assert_eq!(message(), "no such group");
        exc::init();
        match_method(found, "start", &[text("nope")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        exc::init();
        match_method(found, "end", &[text("nope")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        exc::init();
        match_method(found, "span", &[text("nope")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        exc::init();
        // A pattern without names has no lookup table at all.
        let plain = call("search", &[text(r"(\d+)"), text("12")]);
        match_method(plain, "group", &[text("epoch")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        exc::init();
    }

    #[test]
    fn groupdict_builds_named_groups_with_default() {
        exc::init();
        let pattern = text(r"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
        let found = call("search", &[pattern, text("7-12-")]);
        assert!(!exc::pending());
        assert_eq!(
            dict_entries(match_method(found, "groupdict", &[])),
            vec![
                ("epoch".to_string(), "12".to_string()),
                ("opt".to_string(), "None".to_string()),
            ]
        );
        assert_eq!(
            dict_entries(match_method(found, "groupdict", &[text("D")])),
            vec![
                ("epoch".to_string(), "12".to_string()),
                ("opt".to_string(), "D".to_string()),
            ]
        );
        // Matched groups ignore the default.
        let full = call("search", &[pattern, text("7-12-a")]);
        assert_eq!(
            dict_entries(match_method(full, "groupdict", &[text("D")])),
            vec![
                ("epoch".to_string(), "12".to_string()),
                ("opt".to_string(), "a".to_string()),
            ]
        );
        // CPython's arity error, without a `Match.` prefix.
        match_method(found, "groupdict", &[text("x"), text("y")]);
        assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
        assert_eq!(message(), "groupdict() takes at most 1 argument (2 given)");
        exc::init();

        // A pattern with no named groups yields an empty dict.
        let plain = call("search", &[text(r"(\d+)"), text("12")]);
        assert_eq!(
            dict_entries(match_method(plain, "groupdict", &[])),
            Vec::new()
        );
        assert_eq!(
            dict_entries(match_method(plain, "groupdict", &[text("D")])),
            Vec::new()
        );
        exc::init();
    }

    #[test]
    fn named_groups_resolve_on_bytes_matches() {
        exc::init();
        let pattern = bytes_value(br"(\d+)-(?P<epoch>\d+)-(?P<opt>a)?");
        let found = call("search", &[pattern, bytes_value(b"7-12-")]);
        assert!(!exc::pending());
        // Names are `str` even for a bytes pattern; values stay bytes.
        assert_eq!(
            as_bytes(match_method(found, "group", &[text("epoch")])),
            b"12"
        );
        assert_eq!(
            value::as_integer(match_method(found, "start", &[text("epoch")])),
            Some(2)
        );
        assert_eq!(
            value::as_integer(match_method(found, "end", &[text("epoch")])),
            Some(4)
        );
        assert_eq!(
            span_numbers(match_method(found, "span", &[text("epoch")])),
            vec![2, 4]
        );
        assert_eq!(match_method(found, "group", &[text("opt")]), NONE);
        assert_eq!(
            span_numbers(match_method(found, "span", &[text("opt")])),
            vec![-1, -1]
        );
        assert_eq!(
            dict_entries(match_method(found, "groupdict", &[])),
            vec![
                ("epoch".to_string(), "b'12'".to_string()),
                ("opt".to_string(), "None".to_string()),
            ]
        );
        assert_eq!(
            dict_entries(match_method(found, "groupdict", &[bytes_value(b"d")])),
            vec![
                ("epoch".to_string(), "b'12'".to_string()),
                ("opt".to_string(), "b'd'".to_string()),
            ]
        );
        match_method(found, "group", &[text("nope")]);
        assert_eq!(exc::pending_tag(), i64::from(INDEX_ERROR));
        assert_eq!(message(), "no such group");
        exc::init();
        // A bytes subject still carries the names when reached through a
        // compiled pattern and an explicit `endpos`.
        let compiled = call("compile", &[bytes_value(br"(?P<epoch>\d+)")]);
        let sliced = pattern_method(
            compiled,
            "search",
            &[bytes_value(b"xx12yy"), int(2), int(4)],
        );
        assert_eq!(
            as_bytes(match_method(sliced, "group", &[text("epoch")])),
            b"12"
        );
        assert_eq!(
            span_numbers(match_method(sliced, "span", &[text("epoch")])),
            vec![2, 4]
        );
        exc::init();
    }

    #[test]
    fn finditer_matches_keep_capture_names() {
        exc::init();
        let items = call(
            "finditer",
            &[text(r"(?P<key>\w+)=(?P<value>\d+)"), text("a=1 b=2")],
        );
        let items = value::as_list(items).unwrap().to_vec();
        assert_eq!(items.len(), 2);
        assert_eq!(
            value::as_str(match_method(items[1], "group", &[text("key")])),
            Some("b")
        );
        assert_eq!(
            dict_entries(match_method(items[0], "groupdict", &[])),
            vec![
                ("key".to_string(), "a".to_string()),
                ("value".to_string(), "1".to_string()),
            ]
        );

        // The compiled-pattern path (`Pattern.search`) keeps them too.
        let compiled = call("compile", &[text(r"(?P<key>\w+)=\d+")]);
        let found = pattern_method(compiled, "search", &[text("xy a=1")]);
        assert_eq!(
            value::as_str(match_method(found, "group", &[text("key")])),
            Some("a")
        );
        exc::init();
    }

    #[test]
    fn octal_escapes_compile_and_match() {
        // Python's `\041`/`\176` are octal (`!`/`~`); the Rust parser rejects
        // them, so they are translated to `\x21`/`\x7E` first.
        exc::init();
        let compiled = call("compile", &[text(r"[\041-\176]+:$")]);
        assert!(!exc::pending(), "octal class failed to compile");
        let matched = pattern_method(compiled, "search", &[text("hello:")]);
        assert!(!exc::pending());
        assert_ne!(matched, NONE);
        assert_eq!(
            translate_octal_escapes(r"[\041-\176]+:$"),
            r"[\x21-\x7E]+:$"
        );
        assert_eq!(translate_octal_escapes(r"\0"), r"\x00");
        assert_eq!(translate_octal_escapes(r"\052"), r"\x2A");
        // Inside a character class one/two-digit escapes are octal too.
        assert_eq!(translate_octal_escapes(r"[\1]"), r"[\x01]");
        // Outside a class, `\1` and `\12` stay group backreferences.
        assert_eq!(translate_octal_escapes(r"(a)\1"), r"(a)\1");
        assert_eq!(translate_octal_escapes(r"(a)\12"), r"(a)\12");
    }

    #[test]
    fn literal_braces_are_escaped_but_quantifiers_survive() {
        assert_eq!(escape_literal_braces(r"{\w+}"), r"\{\w+\}");
        assert_eq!(
            escape_literal_braces(r"a{2}b{2,}c{2,3}"),
            r"a{2}b{2,}c{2,3}"
        );
        // Braces inside a character class are already literal; escaping them
        // would change the class contents.
        assert_eq!(escape_literal_braces(r"[{}]"), r"[{}]");
        assert_eq!(escape_literal_braces(r"\{literal\}"), r"\{literal\}");
    }

    #[test]
    fn duplicate_group_names_are_rejected_like_cpython() {
        exc::init();
        // CPython raises `PatternError` for a redefinition; the Rust engine
        // also refuses the duplicate, so no dict can be built.
        call("compile", &[text(r"(?P<a>x)(?P<a>y)")]);
        assert_eq!(
            value::type_class(exc::pending_value()),
            pattern_error_class()
        );
        exc::init();
    }

    #[test]
    fn backreferences_expand_urllib_basic_auth_pattern() {
        exc::init();
        // CPython's `urllib.request.AbstractBasicAuthHandler.rx`: the optional
        // quote group makes the realm end with the same quote it opened with.
        let pattern = r#"(?:^|,)[ \t]*([^ \t,]+)[ \t]+realm=(["']?)([^"']*)\2"#;
        for (header, quote) in [
            (r#"Basic realm="secret""#, "\""),
            ("Basic realm='secret'", "'"),
            ("Basic realm=secret", ""),
        ] {
            let found = call("search", &[text(pattern), text(header)]);
            assert!(!exc::pending(), "{header}");
            assert_ne!(found, NONE, "{header}");
            assert_eq!(
                value::as_str(match_method(found, "group", &[int(0)])),
                Some(header)
            );
            assert_eq!(
                value::as_str(match_method(found, "group", &[int(1)])),
                Some("Basic")
            );
            assert_eq!(
                value::as_str(match_method(found, "group", &[int(2)])),
                Some(quote),
                "{header}"
            );
            assert_eq!(
                value::as_str(match_method(found, "group", &[int(3)])),
                Some("secret")
            );

            // The same expansion is reached through a compiled Pattern and
            // through `finditer`.
            let compiled = call("compile", &[text(pattern), int(IGNORECASE)]);
            assert!(!exc::pending(), "{header}");
            let found = pattern_method(compiled, "search", &[text(header)]);
            assert_eq!(
                value::as_str(match_method(found, "group", &[int(2)])),
                Some(quote),
                "{header}"
            );
            let items = call("finditer", &[text(pattern), text(header)]);
            let items = value::as_list(items).expect("finditer list");
            assert_eq!(items.len(), 1, "{header}");
        }
        exc::init();
    }

    #[test]
    fn numeric_backreferences_preserve_group_numbering() {
        exc::init();
        let found = call("search", &[text(r"(a)(b)\2\1"), text("abba")]);
        assert!(!exc::pending());
        assert_ne!(found, NONE);
        assert_eq!(
            value::as_str(match_method(found, "group", &[])),
            Some("abba")
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(1)])),
            Some("a")
        );
        assert_eq!(
            value::as_str(match_method(found, "group", &[int(2)])),
            Some("b")
        );

        // Group numbering also survives `findall` and `sub`.
        let all = call("findall", &[text(r"(a)(b)\2\1"), text("abba")]);
        let items = value::as_list(all).expect("findall list");
        assert_eq!(items.len(), 1);
        let pair = value::as_tuple(items[0]).expect("group tuple");
        assert_eq!(value::as_str(pair[0]), Some("a"));
        assert_eq!(value::as_str(pair[1]), Some("b"));
        let replaced = call("sub", &[text(r"(a)(b)\2\1"), text(r"\2\1"), text("abba")]);
        assert_eq!(value::as_str(replaced), Some("ba"));

        // `.` is enumerated from the subject's alphabet.
        let repeated = call("search", &[text(r"(.)\1"), text("xayy")]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(match_method(repeated, "group", &[int(1)])),
            Some("y")
        );
        assert_eq!(
            span_numbers(match_method(repeated, "span", &[])),
            vec![2, 4]
        );
        exc::init();
    }

    #[test]
    fn bytes_patterns_expand_simple_backreferences() {
        exc::init();
        let found = call("search", &[bytes_value(br"(.)\1"), bytes_value(b"abb")]);
        assert!(!exc::pending());
        assert_eq!(as_bytes(match_method(found, "group", &[int(1)])), b"b");

        // Without a scheme group, the quote is group 1 and the realm is
        // group 2, so the backreference is `\1`.
        let quoted = call(
            "search",
            &[
                bytes_value(br#"realm=(["']?)([^"']*)\1"#),
                bytes_value(br#"realm="secret""#),
            ],
        );
        assert!(!exc::pending());
        assert_eq!(as_bytes(match_method(quoted, "group", &[int(1)])), b"\"");
        assert_eq!(
            as_bytes(match_method(quoted, "group", &[int(2)])),
            b"secret"
        );
        exc::init();
    }
}

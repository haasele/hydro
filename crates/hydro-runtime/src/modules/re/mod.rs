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

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};

use std::sync::{Arc, LazyLock, Mutex};

use regex::{bytes as regex_bytes, Regex, RegexBuilder};

use super::ModuleDef;
use super::*;
mod specs;
use specs::function_spec;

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

/// Pattern argument after normalisation. `str`/`bytes` heap payloads are
/// borrowed immutably; only a compiled bytes pattern (stored as Latin-1) is
/// decoded into an owned buffer.
enum Source {
    Str(&'static str),
    Bytes(Cow<'static, [u8]>),
}

/// Subject argument after normalisation; `Bytes` covers `bytes`/`bytearray`.
/// Plain `str`/`bytes` payloads are borrowed; a `bytearray` is copied so a
/// replacement callback cannot mutate the subject under an active scan.
enum Subject {
    Str(&'static str),
    Bytes(Cow<'static, [u8]>),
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
        "_compiler" => return crate::modules::module_value_by_name("re._compiler"),
        "_constants" => return crate::modules::module_value_by_name("re._constants"),
        "_parser" => return crate::modules::module_value_by_name("re._parser"),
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
    pub(crate) pattern: Arc<str>,
    /// The searched subject. Shared between every match produced from the same
    /// subject (`re.finditer`/callable `re.sub`); CPython's `Match.string`
    /// also references one subject object instead of copying it per match.
    pub(crate) text: Arc<str>,
    pub(crate) groups: Vec<Option<(usize, usize)>>,
    /// Capture names indexed by group number, exactly as
    /// `Regex::capture_names()` reports them: entry 0 is the whole match and
    /// always `None`, unnamed groups are `None`. The name itself is always a
    /// `str`, including for a bytes match. Shared across matches from one
    /// pattern.
    pub(crate) names: Arc<[Option<String>]>,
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

/// Resolves a `Match.group`/`start`/`end`/`span` argument to a group number.
///
/// An integer selects by position; a string is looked up in `groupindex`; an
/// unknown name or an out-of-range number is "no such group", exactly like
/// CPython.
fn resolve_match_group(state: &MatchState, raw: i64) -> Result<usize, i64> {
    let group = match raw {
        NONE => 0,
        _ => match value::as_integer(raw) {
            Some(group) if group >= 0 => group as usize,
            Some(_) => return Err(exc::raise_with_message(INDEX_ERROR, "no such group")),
            None => match value::as_str(raw).and_then(|name| group_index(state, name)) {
                Some(group) => group,
                None => return Err(exc::raise_with_message(INDEX_ERROR, "no such group")),
            },
        },
    };
    if group >= match_group_count(state) {
        return Err(exc::raise_with_message(INDEX_ERROR, "no such group"));
    }
    Ok(group)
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
/// `msg`/`pattern`/`pos`/`lineno`/`colno` attributes the test suite inspects.
fn regex_error(error: regex::Error, pattern: &str) -> i64 {
    let text = error.to_string();
    let mut pos = None;
    let mut indent = 0usize;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        // The marker line is one or more carets under the offending span.
        if !trimmed.is_empty() && trimmed.chars().all(|ch| ch == '^') {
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
    let message = cpython_pattern_message(&message, pattern, pos);
    raise_pattern_error(Some(pattern), &message, pos)
}

/// Translates the `regex` crate's parser wording into CPython's `sre`
/// `PatternError` messages.
///
/// The two engines reject the same constructs but word the diagnostics
/// differently; the official tests and `re.PatternError.msg` expect CPython's
/// spelling. Messages without a known counterpart are returned unchanged.
fn cpython_pattern_message(message: &str, pattern: &str, pos: Option<usize>) -> String {
    let char_at = |index: usize| pattern.chars().nth(index);
    match message {
        "unclosed group" => "missing ), unterminated subpattern".to_string(),
        "unopened group" => "unbalanced parenthesis".to_string(),
        "unclosed character class" => "unterminated character set".to_string(),
        "repetition operator missing expression" => "nothing to repeat".to_string(),
        "invalid repetition count range, the start must be <= the end" => {
            "min repeat greater than max repeat".to_string()
        }
        "incomplete escape sequence, reached end of pattern prematurely" => {
            "bad escape (end of pattern)".to_string()
        }
        "unrecognized escape sequence" => {
            // The caret may point at the backslash or at the escaped
            // character; CPython names the escaped character.
            let escaped = pos.and_then(|position| {
                if char_at(position) == Some('\\') {
                    char_at(position + 1)
                } else {
                    char_at(position)
                }
            });
            match escaped {
                Some(escaped) => format!("bad escape \\{escaped}"),
                None => "bad escape".to_string(),
            }
        }
        "invalid capture group character" => match pos.and_then(char_at) {
            Some(bad) => format!("bad character in group name '{bad}'"),
            None => "bad character in group name".to_string(),
        },
        "unclosed capture group name" => "missing >, unterminated name".to_string(),
        "invalid character class range, the start must be <= the end" => {
            "bad character range".to_string()
        }
        other => other.to_string(),
    }
}

/// Returns the pattern source from a `str`, bytes-like or compiled `Pattern`
/// argument.
fn pattern_source(pattern: i64) -> Result<Source, i64> {
    if let Some(source) = value::as_str(pattern) {
        return Ok(Source::Str(source));
    }
    if let Some(state) = value::as_pattern(pattern) {
        return Ok(if is_bytes_pattern(state) {
            Source::Bytes(Cow::Owned(latin1_bytes(&state.source)))
        } else {
            Source::Str(state.source.as_str())
        });
    }
    if let Some(bytes) = value::as_bytes(pattern) {
        if value::as_bytearray(pattern).is_some() {
            return Ok(Source::Bytes(Cow::Owned(bytes.to_vec())));
        }
        return Ok(Source::Bytes(Cow::Borrowed(bytes)));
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
        return Ok(Subject::Str(text));
    }
    if let Some(bytes) = value::as_bytes(value) {
        // A bytearray can be mutated by a callable replacement while the
        // iteration borrow is live, so keep the copy CPython's snapshot
        // semantics require. Immutable bytes are borrowed directly.
        if value::as_bytearray(value).is_some() {
            return Ok(Subject::Bytes(Cow::Owned(bytes.to_vec())));
        }
        return Ok(Subject::Bytes(Cow::Borrowed(bytes)));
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

/// Removes Python's inline `(?a...)` ASCII flag, which Rust's engine does not
/// recognise. The restriction is dropped (shorthands stay Unicode-aware),
/// matching the permissive tolerance used for look-around and inline
/// conditionals; the pattern remains valid and deterministic.
fn rewrite_inline_ascii_flags(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(&next) = chars.get(index + 1) {
                out.push(next);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') {
            let mut scan = index + 2;
            let mut letters = String::new();
            while let Some(&candidate) = chars.get(scan) {
                if candidate.is_ascii_alphabetic() || candidate == '-' {
                    letters.push(candidate);
                    scan += 1;
                } else {
                    break;
                }
            }
            if !letters.is_empty()
                && matches!(chars.get(scan), Some(':') | Some(')'))
            {
                let terminator = chars[scan];
                let cleaned: String = letters.chars().filter(|c| *c != 'a').collect();
                out.push('(');
                out.push('?');
                if terminator == ':' {
                    out.push_str(&cleaned);
                    out.push(':');
                } else if cleaned.is_empty() {
                    // `(?a)` becomes an empty non-capturing group.
                    out.push_str(":)");
                } else {
                    out.push_str(&cleaned);
                    out.push(')');
                }
                index = scan + 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Drops possessive quantifiers (`++`, `*+`, `?+`, `{m,n}+`), which the Rust
/// engine rejects. Removing the possessive marker keeps the accepted language
/// (it only forbids backtracking, which this engine does not perform).
fn rewrite_possessive_quantifiers(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(&next) = chars.get(index + 1) {
                out.push(next);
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
        if !in_class
            && matches!(ch, '*' | '+' | '?')
            && chars.get(index + 1) == Some(&'+')
        {
            out.push(ch);
            index += 2;
            continue;
        }
        if !in_class && ch == '}' && chars.get(index + 1) == Some(&'+') {
            // Only a `{m,n}` repetition can be possessive; a literal `}` is not.
            let mut start = index;
            let mut is_repeat = false;
            while start > 0 {
                start -= 1;
                match chars[start] {
                    '{' => {
                        let body: String = chars[start + 1..index].iter().collect();
                        is_repeat = !body.is_empty()
                            && body.chars().all(|c| c.is_ascii_digit() || c == ',');
                        break;
                    }
                    c if c.is_ascii_digit() || c == ',' => {}
                    _ => break,
                }
            }
            if is_repeat {
                out.push(ch);
                index += 2;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Rejects CPython's incompatible `re.ASCII | re.UNICODE` combination on a
/// `str` pattern.
fn check_str_flag_conflicts(flags: i64) -> Result<(), i64> {
    if flags & ASCII != 0 && flags & UNICODE != 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "ASCII and UNICODE flags are incompatible",
        ));
    }
    Ok(())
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
    check_str_flag_conflicts(flags)?;
    // CPython rejects LOCALE on a `str` pattern (it is a bytes-only flag).
    if flags & LOCALE != 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "cannot use LOCALE flag with a str pattern",
        ));
    }
    // In verbose mode strip `#` comments before the bracket/escape passes:
    // those passes do not know about comments, so a `[`, `]` or `\` inside a
    // comment would corrupt how the rest of the pattern is normalised.
    // CPython also allows a comment to end at end-of-pattern; Rust's verbose
    // parser rejects that, so removing them here keeps both in agreement.
    let comment_free;
    let source = if flags & VERBOSE != 0 {
        comment_free = strip_verbose_comments(source);
        comment_free.as_str()
    } else {
        source
    };
    let conditional_free = translate_guaranteed_conditionals(source, flags);
    let source = conditional_free.as_deref().unwrap_or(source);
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
    normalized = rewrite_possessive_quantifiers(&rewrite_inline_ascii_flags(
        &rewrite_atomic_groups(&normalized),
    ));
    let ascii_casefold = flags & ASCII != 0 && flags & IGNORECASE != 0;
    let ascii_pattern = ascii_casefold.then(|| format!("(?i-u){}", unicode_dots(&normalized)));
    let build = |pattern: &str, case_insensitive: bool| {
        RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .multi_line(flags & MULTILINE != 0)
            .dot_matches_new_line(flags & DOTALL != 0)
            .ignore_whitespace(flags & VERBOSE != 0)
            .build()
    };
    let build_checked = |pattern: &str, case_insensitive: bool| match build(pattern, case_insensitive)
    {
        Ok(regex) => Ok(regex),
        Err(error) if error.to_string().contains("look-around") || has_lookaround(pattern) => {
            // Rust's engine has no look-around. Highlighters and a few
            // libraries use assertions only to narrow a match; dropping them
            // keeps the expression usable (matching becomes more permissive).
            build(&strip_lookarounds(pattern), case_insensitive)
                .map_err(|error| regex_error(error, source))
        }
        Err(error) => Err(regex_error(error, source)),
    };
    if let Some(pattern) = ascii_pattern.as_deref() {
        // `(?-u)` turns off Unicode case folding, which is exactly CPython's
        // `re.ASCII | re.IGNORECASE`; a pattern using constructs that need
        // Unicode mode falls back to the ordinary engine.
        if let Ok(regex) = build_checked(pattern, false) {
            return Ok(regex);
        }
    }
    build_checked(&normalized, flags & IGNORECASE != 0)
}

/// Replaces unescaped `.` outside a character class with `(?u:.)`.
///
/// Used only by the ASCII-ignorecase path: the surrounding `(?i-u)` keeps
/// literal case folding ASCII-only, while `.` must still match one Unicode
/// scalar value as it does in CPython.
fn unicode_dots(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(&next) = chars.get(index + 1) {
                out.push(next);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '[' {
            in_class = true;
            out.push(ch);
            index += 1;
            continue;
        }
        if ch == '.' {
            out.push_str("(?u:.)");
        } else {
            out.push(ch);
        }
        index += 1;
    }
    out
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
                    // The explicit class must survive verbose mode, which
                    // strips literal whitespace, so the space is hex-escaped.
                    out.push_str(if in_class {
                        "\\x20\\t\\n\\r\\x0B\\f"
                    } else {
                        "[\\x20\\t\\n\\r\\x0B\\f]"
                    });
                    index += 2;
                    continue;
                }
                Some('S') if !in_class => {
                    out.push_str("[^\\x20\\t\\n\\r\\x0B\\f]");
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
            // CPython spells end-of-string `\Z`; the Rust engine uses `\z`.
            if next == Some('Z') {
                out.push('\\');
                out.push('z');
                index += 2;
                continue;
            }
            // Inside a character class `\b` is the backspace character
            // (`json.encoder` escapes it), not a word boundary.
            if in_class && next == Some('b') {
                out.push_str("\\x08");
                index += 2;
                continue;
            }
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
    let comment_free;
    let pattern = if flags & VERBOSE != 0 {
        comment_free = strip_verbose_comments(pattern);
        comment_free.as_str()
    } else {
        pattern
    };
    let conditional_free = translate_guaranteed_conditionals(pattern, flags);
    let pattern = conditional_free.as_deref().unwrap_or(pattern);
    let mut normalized =
        escape_literal_braces(&escape_class_brackets(&translate_octal_escapes(pattern)));
    if flags & VERBOSE != 0 {
        normalized = escape_verbose_class_chars(&normalized);
    }
    normalized = rewrite_possessive_quantifiers(&rewrite_inline_ascii_flags(
        &rewrite_atomic_groups(&normalized),
    ));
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
        Err(error) if error.to_string().contains("look-around") || has_lookaround(&normalized) => {
            build(&strip_lookarounds(&normalized)).map_err(|error| regex_error(error, pattern))
        }
        Err(error) => Err(regex_error(error, pattern)),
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

/// The engine backing one compiled `str` pattern.
enum StrEngine {
    /// The common backref-free case, or one regex per expanded finite
    /// backreference value.
    Standard(Vec<Regex>),
    /// A pattern with unbounded backreferences compiled through fancy-regex.
    Fancy(fancy_regex::Regex),
}

/// One compiled `str` pattern: a standard `regex` engine or the fancy
/// fallback, plus its cached capture-name table and user group count.
struct CompiledStr {
    engine: StrEngine,
    names: Arc<[Option<String>]>,
    groups: usize,
}

/// One match's captures from either `str` engine.
enum StrCaptures<'t> {
    Standard(regex::Captures<'t>),
    Fancy(fancy_regex::Captures<'t, str>),
}

impl<'t> StrCaptures<'t> {
    fn len(&self) -> usize {
        match self {
            StrCaptures::Standard(captures) => captures.len(),
            StrCaptures::Fancy(captures) => captures.len(),
        }
    }

    fn span(&self, index: usize) -> Option<(usize, usize)> {
        match self {
            StrCaptures::Standard(captures) => {
                captures.get(index).map(|found| (found.start(), found.end()))
            }
            StrCaptures::Fancy(captures) => {
                captures.get(index).map(|found| (found.start(), found.end()))
            }
        }
    }

    fn slice<'a>(&self, text: &'a str, index: usize) -> Option<&'a str> {
        self.span(index).map(|(start, end)| &text[start..end])
    }

    fn expand(&self, template: &str, out: &mut String) {
        match self {
            StrCaptures::Standard(captures) => captures.expand(template, out),
            StrCaptures::Fancy(captures) => captures.expand(template, out),
        }
    }
}

/// [`CompiledStr`] for the bytes domain.
struct CompiledBytes {
    variants: Vec<regex_bytes::Regex>,
}

fn fancy_runtime_error(error: fancy_regex::Error) -> i64 {
    exc::raise_with_message(exc::RUNTIME_ERROR, &error.to_string())
}

impl CompiledStr {
    fn standard(variants: Vec<Regex>) -> Self {
        let names: Arc<[Option<String>]> = variants
            .first()
            .map(|regex| regex_names(regex).into())
            .unwrap_or_else(|| Arc::from(Vec::new()));
        let groups = variants
            .first()
            .map(|regex| regex.captures_len().saturating_sub(1))
            .unwrap_or(0);
        Self {
            engine: StrEngine::Standard(variants),
            names,
            groups,
        }
    }

    fn fancy(regex: fancy_regex::Regex) -> Self {
        let names: Arc<[Option<String>]> = regex
            .capture_names()
            .map(|name| name.map(str::to_string))
            .collect::<Vec<_>>()
            .into();
        let groups = regex.captures_len().saturating_sub(1);
        Self {
            engine: StrEngine::Fancy(regex),
            names,
            groups,
        }
    }

    /// The capture-name table shared by every match of this pattern.
    fn names(&self) -> Arc<[Option<String>]> {
        Arc::clone(&self.names)
    }

    /// The single standard engine, when no backreference expansion is
    /// involved; enables span-only fast paths.
    fn single_standard(&self) -> Option<&Regex> {
        match &self.engine {
            StrEngine::Standard(variants) if variants.len() == 1 => Some(&variants[0]),
            _ => None,
        }
    }

    /// Leftmost match from any variant, preferring the earliest variant when
    /// several start at the same offset. Fancy runtime failures become Python
    /// `RuntimeError`, never a no-match.
    fn first<'t>(&self, text: &'t str, at: usize) -> Result<Option<StrCaptures<'t>>, i64> {
        match &self.engine {
            StrEngine::Standard(variants) => {
                // The backref-free case is the hot path; `first` is the only
                // search.
                if let [regex] = variants.as_slice() {
                    return Ok(regex.captures_at(text, at).map(StrCaptures::Standard));
                }
                let mut chosen = None;
                let mut chosen_start = usize::MAX;
                for (index, regex) in variants.iter().enumerate() {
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
                let Some(chosen) = chosen else {
                    return Ok(None);
                };
                let regex = &variants[chosen];
                Ok(regex.captures_at(text, at).map(StrCaptures::Standard))
            }
            StrEngine::Fancy(regex) => match regex.captures_from_pos(text, at) {
                Ok(captures) => Ok(captures.map(StrCaptures::Fancy)),
                Err(error) => Err(fancy_runtime_error(error)),
            },
        }
    }

    /// Visits every non-overlapping match in order, like `captures_iter`, but
    /// selecting between expanded variants. Returning `Ok(false)` stops early.
    fn for_each<'t, F>(&self, text: &'t str, mut visit: F) -> Result<(), i64>
    where
        F: FnMut(&StrCaptures<'t>) -> Result<bool, i64>,
    {
        let mut at = 0usize;
        while let Some(captures) = self.first(text, at)? {
            let Some((start, end)) = captures.span(0) else {
                break;
            };
            if !visit(&captures)? {
                break;
            }
            // CPython's `finditer`/`findall` visits an empty match at every
            // position, including one right after a non-empty match and one at
            // the end of the subject. After an empty match, advance one
            // character so the scan terminates; a non-empty match continues
            // from its end.
            if start == end {
                if end >= text.len() {
                    break;
                }
                at = match text[end..].chars().next() {
                    Some(ch) => end + ch.len_utf8(),
                    None => break,
                };
            } else {
                at = end;
            }
        }
        Ok(())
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
        while let Some((regex, captures)) = self.first(text, at) {
            let Some(whole) = captures.get(0) else {
                break;
            };
            let (start, end) = (whole.start(), whole.end());
            if !visit(regex, &captures) {
                break;
            }
            if start == end {
                if end >= text.len() {
                    break;
                }
                at = end + 1;
            } else {
                at = end;
            }
        }
    }
}

/// A capturing group found while scanning a pattern.
struct GroupSpan {
    number: usize,
    /// Index of the opening `(`.
    open: usize,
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
    raise_pattern_error(None, "backreferences are not supported", None)
}

/// Outcome of backreference expansion.
enum Expansion {
    /// No backreferences: compile the pattern as written.
    None,
    /// One backref-free pattern per enumerated group value.
    Variants(Vec<String>),
    /// The pattern has valid backreferences whose groups cannot be enumerated
    /// finitely. `re.compile` accepts it (CPython does), producing this
    /// placeholder with each reference emptied; matching reports the
    /// unsupported-feature error.
    Deferred(String),
}

// ---------------------------------------------------------------------------
// Compiled-engine cache
//
// Every `Pattern` method and module-level call used to recompile and
// re-normalise its source. The cache holds only patterns proven backref-free
// (`Expansion::None`), which are alphabet-independent, keyed by domain,
// source and flags. Entries own their source text and hold a shared compiled
// engine; the mutex is taken only for a hash lookup or an insertion. When
// the bound is reached the cache is cleared rather than evicted piecemeal.
// ---------------------------------------------------------------------------

/// Maximum number of cached compiled patterns across both domains.
const MAX_ENGINE_CACHE: usize = 128;

struct StrCacheEntry {
    source: String,
    flags: i64,
    engine: Arc<CompiledStr>,
}

struct BytesCacheEntry {
    source: Vec<u8>,
    flags: i64,
    engine: Arc<CompiledBytes>,
}

struct EngineCache {
    str_entries: HashMap<u64, Vec<StrCacheEntry>>,
    bytes_entries: HashMap<u64, Vec<BytesCacheEntry>>,
    entries: usize,
}

impl EngineCache {
    fn new() -> Self {
        Self {
            str_entries: HashMap::new(),
            bytes_entries: HashMap::new(),
            entries: 0,
        }
    }

    fn clear(&mut self) {
        self.str_entries.clear();
        self.bytes_entries.clear();
        self.entries = 0;
    }
}

static ENGINE_CACHE: LazyLock<Mutex<EngineCache>> = LazyLock::new(|| Mutex::new(EngineCache::new()));

fn hash_cache_key(bytes: &[u8], flags: i64, domain: u8) -> u64 {
    let mut hasher = DefaultHasher::new();
    domain.hash(&mut hasher);
    flags.hash(&mut hasher);
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn cached_str_engine(source: &str, flags: i64) -> Option<Arc<CompiledStr>> {
    let key = hash_cache_key(source.as_bytes(), flags, 0);
    let cache = ENGINE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let bucket = cache.str_entries.get(&key)?;
    bucket
        .iter()
        .find(|entry| entry.flags == flags && entry.source == source)
        .map(|entry| Arc::clone(&entry.engine))
}

fn store_str_engine(source: &str, flags: i64, engine: &Arc<CompiledStr>) {
    let key = hash_cache_key(source.as_bytes(), flags, 0);
    let mut cache = ENGINE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if cache.entries >= MAX_ENGINE_CACHE {
        cache.clear();
    }
    cache
        .str_entries
        .entry(key)
        .or_default()
        .push(StrCacheEntry {
            source: source.to_string(),
            flags,
            engine: Arc::clone(engine),
        });
    cache.entries += 1;
}

fn cached_bytes_engine(source: &[u8], flags: i64) -> Option<Arc<CompiledBytes>> {
    let key = hash_cache_key(source, flags, 1);
    let cache = ENGINE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let bucket = cache.bytes_entries.get(&key)?;
    bucket
        .iter()
        .find(|entry| entry.flags == flags && entry.source == source)
        .map(|entry| Arc::clone(&entry.engine))
}

fn store_bytes_engine(source: &[u8], flags: i64, engine: &Arc<CompiledBytes>) {
    let key = hash_cache_key(source, flags, 1);
    let mut cache = ENGINE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if cache.entries >= MAX_ENGINE_CACHE {
        cache.clear();
    }
    cache
        .bytes_entries
        .entry(key)
        .or_default()
        .push(BytesCacheEntry {
            source: source.to_vec(),
            flags,
            engine: Arc::clone(engine),
        });
    cache.entries += 1;
}

fn purge_engine_cache() {
    ENGINE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}

/// Compiles a `str` pattern, expanding finite backreferences. `allow_defer`
/// selects the `re.compile` validation path, which accepts a pattern whose
/// references cannot be statically expanded.
fn compile_str_engine<F: Fn() -> Vec<char>>(
    source: &str,
    flags: i64,
    alphabet: F,
    allow_defer: bool,
) -> Result<Arc<CompiledStr>, i64> {
    check_str_flag_conflicts(flags)?;
    if let Some(engine) = cached_str_engine(source, flags) {
        return Ok(engine);
    }
    let engine = match expand_backrefs(source, flags, &alphabet, &render_str_literal)? {
        Expansion::None => {
            let engine = Arc::new(CompiledStr::standard(vec![compile_source(source, flags)?]));
            store_str_engine(source, flags, &engine);
            engine
        }
        Expansion::Variants(variants) => {
            let mut compiled = Vec::with_capacity(variants.len());
            for variant in variants {
                compiled.push(compile_source(&variant, flags)?);
            }
            Arc::new(CompiledStr::standard(compiled))
        }
        Expansion::Deferred(stripped) => {
            if allow_defer {
                Arc::new(CompiledStr::standard(vec![compile_source(&stripped, flags)?]))
            } else {
                // Validate the stripped placeholder with the CPython-compatible
                // engine first: malformed patterns (and invalid references)
                // keep reporting the backreference error direct search/match
                // always used, while a valid pattern compiles through fancy.
                if compile_source(&stripped, flags).is_err() {
                    return Err(backref_error());
                }
                Arc::new(CompiledStr::fancy(compile_fancy_source(source, flags)?))
            }
        }
    };
    Ok(engine)
}

/// [`compile_str_engine`] for bytes pattern text (see
/// [`bytes_pattern_text`]).
fn compile_bytes_engine_text<F: Fn() -> Vec<char>>(
    pattern: &str,
    flags: i64,
    alphabet: F,
    allow_defer: bool,
) -> Result<Arc<CompiledBytes>, i64> {
    if let Some(engine) = cached_bytes_engine(pattern.as_bytes(), flags) {
        return Ok(engine);
    }
    let engine = match expand_backrefs(pattern, flags, &alphabet, &render_bytes_literal)? {
        Expansion::None => {
            let engine = Arc::new(CompiledBytes {
                variants: vec![compile_bytes_text(pattern, flags)?],
            });
            store_bytes_engine(pattern.as_bytes(), flags, &engine);
            engine
        }
        Expansion::Variants(variants) => {
            let mut compiled = Vec::with_capacity(variants.len());
            for variant in variants {
                compiled.push(compile_bytes_text(&variant, flags)?);
            }
            Arc::new(CompiledBytes { variants: compiled })
        }
        Expansion::Deferred(stripped) => {
            if !allow_defer {
                return Err(backref_error());
            }
            Arc::new(CompiledBytes {
                variants: vec![compile_bytes_text(&stripped, flags)?],
            })
        }
    };
    Ok(engine)
}

/// Compiles a bytes pattern, expanding finite backreferences in byte mode.
fn compile_bytes_engine<F: Fn() -> Vec<char>>(
    source: &[u8],
    flags: i64,
    alphabet: F,
    allow_defer: bool,
) -> Result<Arc<CompiledBytes>, i64> {
    if let Some(engine) = cached_bytes_engine(source, flags) {
        return Ok(engine);
    }
    let text = bytes_pattern_text(source);
    if let Some(engine) = cached_bytes_engine(text.as_bytes(), flags) {
        return Ok(engine);
    }
    match expand_backrefs(&text, flags, &alphabet, &render_bytes_literal)? {
        Expansion::None => {
            let engine = Arc::new(CompiledBytes {
                variants: vec![compile_bytes_text(&text, flags)?],
            });
            store_bytes_engine(source, flags, &engine);
            Ok(engine)
        }
        Expansion::Variants(variants) => {
            let mut compiled = Vec::with_capacity(variants.len());
            for variant in variants {
                compiled.push(compile_bytes_text(&variant, flags)?);
            }
            Ok(Arc::new(CompiledBytes { variants: compiled }))
        }
        Expansion::Deferred(stripped) => {
            if !allow_defer {
                return Err(backref_error());
            }
            Ok(Arc::new(CompiledBytes {
                variants: vec![compile_bytes_text(&stripped, flags)?],
            }))
        }
    }
}

/// Python's ASCII case fold (`_sre.ascii_tolower`).
fn ascii_lower_char(ch: char) -> char {
    if ch.is_ascii_uppercase() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

/// Python's simple Unicode lowercase mapping (`_sre.unicode_tolower`).
fn unicode_lower_char(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn ascii_opposite(ch: char) -> Option<char> {
    if ch.is_ascii_lowercase() {
        Some(ch.to_ascii_uppercase())
    } else if ch.is_ascii_uppercase() {
        Some(ch.to_ascii_lowercase())
    } else {
        None
    }
}

fn fancy_only_escape(ch: char) -> bool {
    matches!(
        ch,
        'p' | 'P'
            | 'k'
            | 'g'
            | 'N'
            | 'K'
            | 'G'
            | 'R'
            | 'h'
            | 'H'
            | 'e'
            | 'c'
            | 'C'
            | 'O'
    )
}

/// Rejects constructs where fancy-regex syntax or semantics diverge from
/// CPython, before the pattern is handed to the fallback engine.
fn validate_fancy_syntax(source: &str, flags: i64) -> Result<(), i64> {
    let chars: Vec<char> = source.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let Some(next) = chars.get(index + 1).copied() else {
                break;
            };
            if fancy_only_escape(next) {
                return Err(backref_error());
            }
            index += 2;
            continue;
        }
        if ch == '[' {
            let end = class_end(&chars, index).unwrap_or(chars.len());
            let mut scan = index + 1;
            while scan < end {
                if chars[scan] == '\\' {
                    if let Some(next) = chars.get(scan + 1).copied() {
                        if fancy_only_escape(next) {
                            return Err(backref_error());
                        }
                    }
                    scan += 2;
                } else {
                    scan += 1;
                }
            }
            index = if end < chars.len() { end + 1 } else { chars.len() };
            continue;
        }
        if ch == '(' {
            if chars.get(index + 1) == Some(&'*') {
                return Err(backref_error());
            }
            if chars.get(index + 1) == Some(&'?') {
                match chars.get(index + 2).copied() {
                    Some('~') => return Err(backref_error()),
                    Some('#') => {
                        index = match find_char(&chars, index + 3, ')') {
                            Some(close) => close + 1,
                            None => chars.len(),
                        };
                        continue;
                    }
                    Some('<') => {
                        if !matches!(chars.get(index + 3).copied(), Some('=') | Some('!')) {
                            return Err(backref_error());
                        }
                        index += 2;
                        continue;
                    }
                    Some('P') if chars.get(index + 3) == Some(&'<') => {
                        let close = find_char(&chars, index + 4, '>').ok_or_else(backref_error)?;
                        index = close + 1;
                        continue;
                    }
                    Some('P') if chars.get(index + 3) == Some(&'=') => {
                        let close = find_char(&chars, index + 4, ')').ok_or_else(backref_error)?;
                        index = close + 1;
                        continue;
                    }
                    Some('(') => {
                        index += 3;
                        continue;
                    }
                    _ => {
                        let mut scan = index + 2;
                        let mut letters = String::new();
                        while let Some(&candidate) = chars.get(scan) {
                            if candidate.is_ascii_alphabetic() || candidate == '-' {
                                letters.push(candidate);
                                scan += 1;
                            } else {
                                break;
                            }
                        }
                        if !letters.is_empty()
                            && matches!(chars.get(scan).copied(), Some(':') | Some(')'))
                        {
                            let mut negated = false;
                            for flag in letters.chars() {
                                if flag == '-' {
                                    negated = true;
                                    continue;
                                }
                                if !matches!(flag, 'i' | 'm' | 's' | 'x' | 'a' | 'u' | 'L') {
                                    return Err(backref_error());
                                }
                                if matches!(flag, 'm' | 'x' | 'a' | 'L') {
                                    return Err(backref_error());
                                }
                                if negated && flag == 'u' {
                                    return Err(backref_error());
                                }
                                if flag == 'i' && flags & ASCII != 0 {
                                    return Err(backref_error());
                                }
                            }
                            index = scan + 1;
                            continue;
                        }
                    }
                }
            }
            index += 1;
            continue;
        }
        index += 1;
    }
    Ok(())
}

/// Compiles a deferred `str` pattern with fancy-regex. The pattern is
/// normalised to CPython semantics (Python escapes, ASCII shorthands and word
/// boundaries, `^`/`$`, ASCII case folding) without the lossy compatibility
/// rewrites used by the `regex`-crate path; fancy supports atomic groups,
/// possessive quantifiers, lookarounds and conditionals natively.
fn compile_fancy_source(source: &str, flags: i64) -> Result<fancy_regex::Regex, i64> {
    if flags & LOCALE != 0 {
        return Err(backref_error());
    }
    let comment_free;
    let source = if flags & VERBOSE != 0 {
        comment_free = strip_verbose_comments(source);
        comment_free.as_str()
    } else {
        source
    };
    validate_fancy_syntax(source, flags)?;
    let mut normalized =
        escape_literal_braces(&escape_class_brackets(&translate_octal_escapes(source)));
    if flags & VERBOSE != 0 {
        normalized = escape_verbose_class_chars(&normalized);
    }
    let ascii_casefold = flags & ASCII != 0 && flags & IGNORECASE != 0;
    if ascii_casefold {
        normalized = ascii_fold_case(&normalized);
        normalized = wrap_backrefs_case_insensitive(&normalized);
    }
    if flags & ASCII != 0 {
        normalized = ascii_shorthand(&normalized);
        normalized = rewrite_ascii_word_boundaries(&normalized);
    }
    normalized = rewrite_fancy_anchors(&normalized, flags);
    let fold: fn(char) -> char = if ascii_casefold {
        ascii_lower_char as fn(char) -> char
    } else {
        unicode_lower_char as fn(char) -> char
    };
    let mut builder = fancy_regex::RegexBuilder::new(&normalized);
    builder
        .case_insensitive(flags & IGNORECASE != 0 && flags & ASCII == 0)
        .multi_line(flags & MULTILINE != 0)
        .dot_matches_new_line(flags & DOTALL != 0)
        .ignore_whitespace(flags & VERBOSE != 0)
        .backref_fold(Some(fold));
    builder.build().map_err(|_| backref_error())
}

/// Replaces unescaped `\b`/`\B` outside character classes with ASCII word
/// boundary lookarounds (CPython's `re.ASCII` semantics, which fancy's
/// Unicode-aware boundaries do not match).
fn rewrite_ascii_word_boundaries(pattern: &str) -> String {
    const WORD_BOUNDARY: &str = r"(?:(?<![0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<=[0-9A-Za-z_])(?![0-9A-Za-z_]))";
    const NONWORD_BOUNDARY: &str = r"(?:(?<=[0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<![0-9A-Za-z_])(?![0-9A-Za-z_]))";
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            match chars.get(index + 1).copied() {
                Some('b') => {
                    out.push_str(WORD_BOUNDARY);
                    index += 2;
                }
                Some('B') => {
                    out.push_str(NONWORD_BOUNDARY);
                    index += 2;
                }
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                    index += 2;
                }
                None => {
                    out.push('\\');
                    index += 1;
                }
            }
            continue;
        }
        if ch == '[' {
            if let Some(end) = class_end(&chars, index) {
                out.extend(&chars[index..=end]);
                index = end + 1;
                continue;
            }
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') && chars.get(index + 2) == Some(&'#') {
            if let Some(close) = find_char(&chars, index + 3, ')') {
                out.extend(&chars[index..=close]);
                index = close + 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Rewrites CPython `^`/`$` anchors into fancy lookarounds: `$` matches end
/// or before a trailing newline (without `MULTILINE`), and `^` matches the
/// absolute start or, with `MULTILINE`, after any newline.
fn rewrite_fancy_anchors(pattern: &str, flags: i64) -> String {
    let multiline = flags & MULTILINE != 0;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(&next) = chars.get(index + 1) {
                out.push(next);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            if let Some(end) = class_end(&chars, index) {
                out.extend(&chars[index..=end]);
                index = end + 1;
                continue;
            }
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') && chars.get(index + 2) == Some(&'#') {
            if let Some(close) = find_char(&chars, index + 3, ')') {
                out.extend(&chars[index..=close]);
                index = close + 1;
                continue;
            }
        }
        match ch {
            '^' => out.push_str(if multiline { r"(?:\A|(?<=\n))" } else { r"\A" }),
            '$' => out.push_str(if multiline { r"(?=\n|\z)" } else { r"(?=\n?\z)" }),
            _ => out.push(ch),
        }
        index += 1;
    }
    out
}

/// Parses one escape in a literal-folding pass, returning the character value
/// for literal escapes (`\xNN`, `\x{...}`, `\uNNNN`, `\UNNNNNNNN`, escaped
/// punctuation) and `None` for semantic escapes (`\w`, `\d`, `\b`, ...).
fn fold_escape_sequence(chars: &[char], index: usize, limit: usize) -> (usize, Option<char>) {
    let Some(&next) = chars.get(index + 1) else {
        return (index + 1, None);
    };
    if next == 'x' {
        if chars.get(index + 2) == Some(&'{') {
            let mut cursor = index + 3;
            let mut value = 0u32;
            let mut digits = 0usize;
            while cursor < limit {
                let ch = chars[cursor];
                if ch == '}' {
                    break;
                }
                let Some(digit) = ch.to_digit(16) else {
                    break;
                };
                value = value.saturating_mul(16).saturating_add(digit);
                digits += 1;
                cursor += 1;
            }
            if digits > 0 && cursor < limit && chars[cursor] == '}' {
                return (cursor + 1, char::from_u32(value));
            }
            return (index + 2, None);
        }
        if index + 4 <= limit {
            let high = chars[index + 2].to_digit(16);
            let low = chars[index + 3].to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                return (index + 4, char::from_u32(high * 16 + low));
            }
        }
        return (index + 2, None);
    }
    if next == 'u' || next == 'U' {
        let width = if next == 'u' { 4 } else { 8 };
        if index + 2 + width <= limit {
            let mut value = 0u32;
            let mut valid = true;
            for offset in 0..width {
                let Some(digit) = chars[index + 2 + offset].to_digit(16) else {
                    valid = false;
                    break;
                };
                value = value.saturating_mul(16).saturating_add(digit);
            }
            if valid {
                return (index + 2 + width, char::from_u32(value));
            }
        }
        return (index + 2, None);
    }
    if next.is_ascii_alphanumeric() {
        return (index + 2, None);
    }
    (index + 2, Some(next))
}

fn class_atom_value(chars: &[char], index: usize, limit: usize) -> (usize, Option<char>) {
    if chars.get(index) == Some(&'\\') {
        fold_escape_sequence(chars, index, limit)
    } else {
        (index + 1, chars.get(index).copied())
    }
}

fn ends_with_unescaped_dash(body: &str) -> bool {
    let bytes = body.as_bytes();
    if bytes.last() != Some(&b'-') {
        return false;
    }
    let mut index = bytes.len() - 1;
    let mut backslashes = 0usize;
    while index > 0 && bytes[index - 1] == b'\\' {
        backslashes += 1;
        index -= 1;
    }
    backslashes.is_multiple_of(2)
}

/// Folds ASCII letters inside a character class by adding the opposite-case
/// members for literal letters and for ASCII letters contained in ranges.
fn fold_ascii_class(slice: &[char]) -> String {
    let mut out = String::new();
    out.push('[');
    let mut content_start = 1usize;
    if slice.get(1) == Some(&'^') {
        out.push('^');
        content_start = 2;
    }
    let close = slice.len().saturating_sub(1);
    let mut body = String::new();
    let mut existing: Vec<char> = Vec::new();
    let mut index = content_start;
    while index < close {
        let (first_end, first_value) = class_atom_value(slice, index, close);
        let next = first_end.max(index + 1).min(close);
        if next < close && slice[next] == '-' && next + 1 < close {
            let (second_end, second_value) = class_atom_value(slice, next + 1, close);
            let second_end = second_end.max(next + 2).min(close);
            body.extend(&slice[index..next]);
            body.push('-');
            body.extend(&slice[next + 1..second_end]);
            if let (Some(start), Some(end)) = (first_value, second_value) {
                if start <= end {
                    let capped = (end as u32)
                        .saturating_sub(start as u32)
                        .min(0x400);
                    for offset in 0..=capped {
                        if let Some(ch) = char::from_u32(start as u32 + offset) {
                            existing.push(ch);
                        }
                    }
                }
            }
            index = second_end;
        } else {
            body.extend(&slice[index..next]);
            if let Some(ch) = first_value {
                existing.push(ch);
            }
            index = next;
        }
    }
    let mut extras: Vec<char> = Vec::new();
    for &ch in &existing {
        if let Some(opposite) = ascii_opposite(ch) {
            if !existing.contains(&opposite) && !extras.contains(&opposite) {
                extras.push(opposite);
            }
        }
    }
    let extras_text: String = extras.into_iter().collect();
    if ends_with_unescaped_dash(&body) {
        let _ = body.pop();
        out.push_str(&body);
        out.push_str(&extras_text);
        out.push('-');
    } else {
        out.push_str(&body);
        out.push_str(&extras_text);
    }
    out.push(']');
    out
}

/// Copies a group/backreference header verbatim so its syntax letters (inline
/// flags, group names, condition ids) are not ASCII-folded.
fn copy_group_header(chars: &[char], index: usize, out: &mut String) -> Option<usize> {
    if chars.get(index) != Some(&'(') || chars.get(index + 1) != Some(&'?') {
        return None;
    }
    match chars.get(index + 2).copied() {
        Some('#') => {
            match find_char(chars, index + 3, ')') {
                Some(close) => {
                    out.extend(&chars[index..=close]);
                    Some(close + 1)
                }
                None => {
                    out.extend(&chars[index..]);
                    Some(chars.len())
                }
            }
        }
        Some('P') => match chars.get(index + 3).copied() {
            Some('<') => {
                let close = find_char(chars, index + 4, '>')?;
                out.extend(&chars[index..=close]);
                Some(close + 1)
            }
            Some('=') => {
                let close = find_char(chars, index + 4, ')')?;
                out.extend(&chars[index..=close]);
                Some(close + 1)
            }
            _ => None,
        },
        Some('<') => {
            if matches!(chars.get(index + 3).copied(), Some('=') | Some('!')) {
                out.extend(&chars[index..index + 4]);
                Some(index + 4)
            } else {
                None
            }
        }
        Some('=') | Some('!') | Some(':') | Some('>') => {
            out.extend(&chars[index..index + 3]);
            Some(index + 3)
        }
        Some('(') => {
            if chars.get(index + 3) == Some(&'?') {
                out.extend(&chars[index..index + 3]);
                Some(index + 3)
            } else {
                let close = find_char(chars, index + 3, ')')?;
                out.extend(&chars[index..=close]);
                Some(close + 1)
            }
        }
        _ => {
            let mut scan = index + 2;
            let mut letters = String::new();
            while let Some(&candidate) = chars.get(scan) {
                if candidate.is_ascii_alphabetic() || candidate == '-' {
                    letters.push(candidate);
                    scan += 1;
                } else {
                    break;
                }
            }
            if !letters.is_empty()
                && matches!(chars.get(scan).copied(), Some(':') | Some(')'))
            {
                out.extend(&chars[index..=scan]);
                Some(scan + 1)
            } else {
                None
            }
        }
    }
}

/// Folds ASCII letters/classes to both cases while leaving non-ASCII and
/// syntax letters untouched, implementing `re.ASCII | re.IGNORECASE`.
fn ascii_fold_case(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let (end, value) = fold_escape_sequence(&chars, index, chars.len());
            if let Some(literal) = value.filter(|ch| ascii_opposite(*ch).is_some()) {
                out.push('[');
                out.push(literal);
                if let Some(opposite) = ascii_opposite(literal) {
                    out.push(opposite);
                }
                out.push(']');
            } else {
                out.extend(&chars[index..end]);
            }
            index = end;
            continue;
        }
        if ch == '[' {
            if let Some(end) = class_end(&chars, index) {
                out.push_str(&fold_ascii_class(&chars[index..=end]));
                index = end + 1;
                continue;
            }
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') {
            if let Some(next) = copy_group_header(&chars, index, &mut out) {
                index = next;
                continue;
            }
        }
        if let Some(opposite) = ascii_opposite(ch) {
            out.push('[');
            out.push(ch);
            out.push(opposite);
            out.push(']');
        } else {
            out.push(ch);
        }
        index += 1;
    }
    out
}

/// Wraps every `\1`/`(?P=name)` backreference in `(?i:...)` so fancy marks
/// just the reference case-insensitive (the pattern's own letters were
/// already ASCII-folded manually).
fn wrap_backrefs_case_insensitive(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let structure = scan_structure(&chars);
    if structure.refs.is_empty() {
        return pattern.to_string();
    }
    let mut refs: Vec<&BackRef> = structure.refs.iter().collect();
    refs.sort_by_key(|reference| reference.start);
    let mut out = String::with_capacity(pattern.len());
    let mut cursor = 0usize;
    for reference in refs {
        if reference.start < cursor {
            continue;
        }
        out.extend(&chars[cursor..reference.start]);
        out.push_str("(?i:");
        out.extend(&chars[reference.start..reference.end]);
        out.push(')');
        cursor = reference.end;
    }
    out.extend(&chars[cursor..]);
    out
}

/// Wraps `source` in a non-capturing anchor; user group numbers are unchanged.
fn anchored_pattern(source: &str, full: bool, flags: i64) -> String {
    // Strip verbose comments before wrapping: otherwise a trailing `#`
    // comment would swallow the `)`/`\z` we append, because the wrapper is on
    // the same logical line as the comment.
    if flags & VERBOSE != 0 {
        let stripped = strip_verbose_comments(source);
        return anchored_pattern(&stripped, full, flags & !VERBOSE);
    }
    // Translate conditionals before wrapping: the injected `(?:...)` would
    // otherwise hide the real top-level group from the participation check.
    let conditional_free = translate_guaranteed_conditionals(source, flags);
    let source = conditional_free.as_deref().unwrap_or(source);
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

/// Expands finite backreferences. Returns [`Expansion::None`] when the pattern
/// has no backreferences at all (the fast path), otherwise one backref-free
/// pattern source per enumerated value. A valid reference to a group whose
/// language is not finite defers to match time as [`Expansion::Deferred`],
/// regardless of the caller (the compiler decides whether to compile the
/// stripped placeholder or the fancy fallback).
fn expand_backrefs<F: Fn() -> Vec<char>>(
    pattern: &str,
    flags: i64,
    alphabet: &F,
    render: &dyn Fn(char) -> String,
) -> Result<Expansion, i64> {
    let chars: Vec<char> = pattern.chars().collect();
    let structure = scan_structure(&chars);
    if structure.refs.is_empty() {
        return Ok(Expansion::None);
    }
    let deferred = || Expansion::Deferred(strip_backrefs(pattern, &structure));
    let verbose = flags & VERBOSE != 0;
    // Reject structurally invalid references up front (an unknown group or a
    // reference before its group closes is a `re.error` in CPython, never a
    // deferred feature). A valid reference whose group has no finite language
    // is only unsupported: `re.compile` still accepts it.
    let mut expandable = true;
    for reference in &structure.refs {
        let Some(number) = resolve_group(&structure, reference) else {
            return Err(backref_error());
        };
        let Some(group) = structure.groups.iter().find(|group| group.number == number) else {
            return Err(backref_error());
        };
        if reference.start <= group.body_end {
            return Err(backref_error());
        }
        if !group_unconditionally_reached(&chars, group, verbose)
            || group_values(&chars[group.body_start..group.body_end], verbose).is_none()
        {
            expandable = false;
        }
    }
    if !expandable {
        return Ok(deferred());
    }
    let dotall = flags & DOTALL != 0;
    let mut wildcard_chars: Option<Vec<char>> = None;
    let mut finished: Vec<String> = Vec::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    pending.push_back(pattern.to_string());
    while let Some(current) = pending.pop_front() {
        let chars: Vec<char> = current.chars().collect();
        let current_structure = scan_structure(&chars);
        let Some(reference) = current_structure
            .refs
            .iter()
            .min_by_key(|reference| reference.start)
        else {
            finished.push(current);
            continue;
        };
        let Some(number) = resolve_group(&current_structure, reference) else {
            return Err(backref_error());
        };
        let Some(group) = current_structure
            .groups
            .iter()
            .find(|group| group.number == number)
        else {
            return Err(backref_error());
        };
        // `\1(a)` refers to a group before it closes; CPython rejects it, and
        // expanding it would silently accept a different language.
        if reference.start <= group.body_end {
            return Err(backref_error());
        }
        // A group that may not participate in the match cannot be replaced by
        // a literal: `(a)?\1` must fail when the group is skipped, and a group
        // inside a skippable or alternative container cannot be expanded as
        // unconditionally present either.
        if !group_unconditionally_reached(&chars, group, verbose) {
            return Ok(deferred());
        }
        let Some((atom, optional)) =
            group_values(&chars[group.body_start..group.body_end], verbose)
        else {
            return Ok(deferred());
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
        let mut resolved: Vec<(usize, usize, usize)> =
            Vec::with_capacity(current_structure.refs.len());
        for reference in &current_structure.refs {
            let Some(target) = resolve_group(&current_structure, reference) else {
                return Err(backref_error());
            };
            let Some(group) = current_structure
                .groups
                .iter()
                .find(|group| group.number == target)
            else {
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
                return Ok(deferred());
            }
        }
    }
    Ok(Expansion::Variants(finished))
}

/// Replaces every backreference with an empty non-capturing group, preserving
/// group numbering so `Pattern.groups`/`groupindex` stay correct for a pattern
/// whose references are only expanded at match time.
fn strip_backrefs(pattern: &str, structure: &PatternStructure) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut refs: Vec<&BackRef> = structure.refs.iter().collect();
    refs.sort_by_key(|reference| reference.start);
    let mut out = String::with_capacity(pattern.len());
    let mut cursor = 0usize;
    for reference in refs {
        if reference.start < cursor {
            continue;
        }
        out.extend(chars[cursor..reference.start].iter());
        out.push_str("(?:)");
        cursor = reference.end;
    }
    out.extend(chars[cursor..].iter());
    out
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

/// Whether `group` is reached unconditionally: the group itself always
/// participates, no level around it (the pattern top level or an enclosing
/// group) contains alternation, and every enclosing group is an
/// always-running container rather than a conditional, a negative lookaround
/// or an optionally quantified group. The anchored wrapper inserted by
/// `match`/`fullmatch` is a benign container, as are ordinary nested groups.
fn group_unconditionally_reached(chars: &[char], group: &GroupSpan, verbose: bool) -> bool {
    if !group_always_participates(chars, group.body_end + 1, verbose) {
        return false;
    }
    struct Nest {
        open: usize,
        close: Option<usize>,
        parent: Option<usize>,
        has_alternation: bool,
        skippable: bool,
    }
    let mut nodes: Vec<Nest> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut top_level_alternation = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if ch == '[' {
            index = match class_end(chars, index) {
                Some(end) => end + 1,
                None => return false,
            };
            continue;
        }
        if ch == '(' {
            // `(?#...)` comments may contain parentheses, pipes and escapes;
            // they are not groups.
            if chars.get(index + 1) == Some(&'?') && chars.get(index + 2) == Some(&'#') {
                index = match find_char(chars, index + 3, ')') {
                    Some(close) => close + 1,
                    None => chars.len(),
                };
                continue;
            }
            let next = chars.get(index + 1).copied();
            let third = chars.get(index + 2).copied();
            let fourth = chars.get(index + 3).copied();
            let skippable = next == Some('?')
                && (third == Some('(')
                    || third == Some('!')
                    || (third == Some('<') && fourth == Some('!')));
            let parent = stack.last().copied();
            nodes.push(Nest {
                open: index,
                close: None,
                parent,
                has_alternation: false,
                skippable,
            });
            stack.push(nodes.len() - 1);
            index += 1;
            continue;
        }
        if ch == ')' {
            if let Some(node) = stack.pop() {
                nodes[node].close = Some(index);
            }
            index += 1;
            continue;
        }
        if ch == '|' {
            if let Some(&node) = stack.last() {
                nodes[node].has_alternation = true;
            } else {
                top_level_alternation = true;
            }
            index += 1;
            continue;
        }
        index += 1;
    }
    if top_level_alternation {
        return false;
    }
    let Some(mut current) = nodes.iter().position(|node| node.open == group.open) else {
        return false;
    };
    while let Some(parent) = nodes[current].parent {
        let node = &nodes[parent];
        if node.has_alternation || node.skippable {
            return false;
        }
        let Some(close) = node.close else {
            return false;
        };
        if !group_always_participates(chars, close + 1, verbose) {
            return false;
        }
        current = parent;
    }
    true
}

/// Whether the group opening at `open` always runs: it must be at the pattern's
/// top level (not inside another group) and not sit in one arm of a top-level
/// alternation.
fn group_at_top_level(chars: &[char], open: usize) -> bool {
    let mut depth = 0usize;
    let mut index = 0usize;
    let mut in_class = false;
    while index < open {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => return false,
            _ => {}
        }
        index += 1;
    }
    depth == 0
}

/// Rewrites conditionals whose referenced group always participates.
///
/// `(?(id)yes|no)` tests whether the group matched, which the Rust engine
/// cannot express. When the group is guaranteed to participate (top-level and
/// unquantified), the `no` arm is unreachable, so the construct is exactly
/// `(?:yes)`; dropping the unreachable arm keeps every later group number
/// stable as long as that arm binds no captures. Any other conditional is left
/// untouched so the usual `PatternError` is reported.
fn translate_guaranteed_conditionals(source: &str, flags: i64) -> Option<String> {
    if !source.contains("(?(") {
        return None;
    }
    let chars: Vec<char> = source.chars().collect();
    let structure = scan_structure(&chars);
    let verbose = flags & VERBOSE != 0;
    let mut out = String::with_capacity(source.len());
    let mut changed = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            out.push(ch);
            if let Some(&next) = chars.get(index + 1) {
                out.push(next);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            let end = class_end(&chars, index).unwrap_or(chars.len() - 1);
            out.extend(&chars[index..=end]);
            index = end + 1;
            continue;
        }
        let is_conditional = ch == '('
            && chars.get(index + 1).copied() == Some('?')
            && chars.get(index + 2).copied() == Some('(');
        if !is_conditional {
            out.push(ch);
            index += 1;
            continue;
        }
        let id_close = find_char(&chars, index + 3, ')')?;
        let id: String = chars[index + 3..id_close].iter().collect();
        let group = if !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()) {
            id.parse::<usize>()
                .ok()
                .filter(|number| *number > 0)
                .and_then(|number| structure.groups.iter().find(|group| group.number == number))
        } else {
            structure
                .groups
                .iter()
                .find(|group| group.name.as_deref() == Some(id.as_str()))
        };
        let group = group?;
        if chars.get(group.open).copied() != Some('(')
            || !group_at_top_level(&chars, group.open)
            || !group_always_participates(&chars, group.body_end + 1, verbose)
        {
            return None;
        }
        let close = conditional_close(&chars, index)?;
        let content_start = id_close + 1;
        let branch = top_level_pipe(&chars, content_start, close);
        if let Some(pipe) = branch {
            // Keeping the unreachable arm would change group numbering, so
            // only fold a conditional whose `no` arm binds no captures.
            if !scan_structure(&chars[pipe + 1..close]).groups.is_empty() {
                return None;
            }
        }
        let yes_end = branch.unwrap_or(close);
        out.push_str("(?:");
        out.extend(&chars[content_start..yes_end]);
        out.push(')');
        index = close + 1;
        changed = true;
    }
    changed.then_some(out)
}

/// Index of the `)` that closes the conditional group opening at `open`.
fn conditional_close(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut index = open + 1;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// First `|` at the conditional-content top level in `[start, end)`.
fn top_level_pipe(chars: &[char], start: usize, end: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = start;
    let mut in_class = false;
    while index < end {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => return Some(index),
            _ => {}
        }
        index += 1;
    }
    None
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
    /// Open capturing groups: `(number, body_start, open, name)`.
    type GroupFrame = (usize, usize, usize, Option<String>);

    let mut groups: Vec<GroupSpan> = Vec::new();
    let mut refs: Vec<BackRef> = Vec::new();
    let mut stack: Vec<Option<GroupFrame>> = Vec::new();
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
                stack.push(Some((count, index, body_start, name)));
                index = body_start;
                continue;
            }
            stack.push(None);
            index += 1;
            continue;
        }
        if ch == ')' {
            if let Some(Some((number, open, body_start, name))) = stack.pop() {
                groups.push(GroupSpan {
                    number,
                    open,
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

/// Whether `source` contains a look-around assertion (`(?=...)`, `(?!...)`,
/// `(?<=...)` or `(?<!...)`).
///
/// Rust's `regex` parser reports look-ahead as an unsupported "look-around",
/// but it parses a look-behind `(?<=`/`(?<!` as a named capture group and
/// rejects the `=`/`!` as an invalid group character. Detecting the construct
/// up front lets the same [`strip_lookarounds`] fallback handle both spellings.
fn has_lookaround(source: &str) -> bool {
    let chars: Vec<char> = source.chars().collect();
    let mut index = 0usize;
    let mut in_class = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        if ch == '[' {
            in_class = true;
            index += 1;
            continue;
        }
        if ch == '(' && chars.get(index + 1) == Some(&'?') {
            match chars.get(index + 2) {
                Some('=') | Some('!') => return true,
                Some('<') => {
                    if matches!(chars.get(index + 3), Some('=') | Some('!')) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    false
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
                let mut in_class = false;
                let mut class_started = false;
                let body_start = if marker == Some('<') { index + 4 } else { index + 3 };
                index += 3;
                while index < chars.len() && depth > 0 {
                    let ch = chars[index];
                    if escaped {
                        escaped = false;
                        // An escaped member (e.g. `\\` or `\w`) makes a `]`
                        // after it the class terminator, not a literal.
                        if in_class {
                            class_started = true;
                        }
                    } else if ch == '\\' {
                        escaped = true;
                    } else if in_class {
                        // A `)` inside `[...]` is a literal, not the end of the
                        // assertion: `(?=[;)]|\Z)` must consume its whole body.
                        if ch == ']' && class_started {
                            in_class = false;
                        } else if !class_started && ch != '^' {
                            class_started = true;
                        }
                    } else if ch == '[' {
                        in_class = true;
                        class_started = false;
                    } else if ch == '(' {
                        depth += 1;
                    } else if ch == ')' {
                        depth -= 1;
                    }
                    index += 1;
                }
                // The assertion's own captures disappear with it, but the
                // group *numbers* must not shift: emit an empty capturing group
                // for each one (named groups keep their name). `pyjwt` reads
                // `marker.group(2)`/`group(3)` from the lookahead's groups, so
                // dropping them entirely would turn a valid read into
                // `IndexError: no such group`.
                let close = index.saturating_sub(1);
                for capture in assertion_captures(&chars, body_start, close) {
                    match capture {
                        Some(name) => {
                            out.push_str("(?P<");
                            out.push_str(&name);
                            out.push(')');
                        }
                        None => out.push_str("()"),
                    }
                }
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// Capturing groups opened in `chars[start..end]`, in order. A named group is
/// returned with its name; unnamed groups use `None`.
fn assertion_captures(chars: &[char], start: usize, end: usize) -> Vec<Option<String>> {
    let mut captures = Vec::new();
    let mut index = start;
    let mut escaped = false;
    let mut in_class = false;
    while index < end {
        let ch = chars[index];
        if escaped {
            escaped = false;
            index += 1;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            index += 1;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            index += 1;
            continue;
        }
        if ch == '[' {
            in_class = true;
            index += 1;
            continue;
        }
        if ch == '(' {
            if chars.get(index + 1) == Some(&'?') {
                // `(?P<name>...)` is the only capturing `(?` form.
                if chars.get(index + 2) == Some(&'P') && chars.get(index + 3) == Some(&'<') {
                    let name_start = index + 4;
                    let close = (name_start..end).find(|&i| chars[i] == '>');
                    if let Some(close) = close {
                        captures.push(Some(chars[name_start..close].iter().collect()));
                    }
                }
            } else {
                captures.push(None);
            }
        }
        index += 1;
    }
    captures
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

/// Drops `#`-to-end-of-line comments from a verbose-mode pattern.
///
/// A `#` starts a comment only outside a character class and when it is not
/// escaped; the newline terminating a comment is kept so that surrounding
/// whitespace handling is unchanged. Removing comments up front keeps the
/// later passes (which reason about brackets and escapes) from mistaking
/// punctuation inside a comment for pattern syntax.
fn strip_verbose_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut in_class = false;
    let mut escaped = false;
    let mut in_comment = false;
    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push(ch);
            }
            continue;
        }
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
            }
            out.push(ch);
            continue;
        }
        if ch == '#' {
            in_comment = true;
            continue;
        }
        if ch == '[' {
            in_class = true;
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

fn make_match(
    pattern: &str,
    text: &str,
    names: &Arc<[Option<String>]>,
    captures: &StrCaptures<'_>,
) -> i64 {
    make_match_at(pattern, Arc::from(text), names, captures, 0)
}

/// One match that shares the subject, pattern and capture-name table with the
/// caller's iteration loop.
fn make_match_shared(
    pattern: &Arc<str>,
    text: &Arc<str>,
    names: &Arc<[Option<String>]>,
    captures: &StrCaptures<'_>,
) -> i64 {
    make_match_at_shared(pattern, text, names, captures, 0)
}

fn make_match_at(
    pattern: &str,
    text: Arc<str>,
    names: &Arc<[Option<String>]>,
    captures: &StrCaptures<'_>,
    base: usize,
) -> i64 {
    let pattern: Arc<str> = Arc::from(pattern);
    make_match_at_shared(&pattern, &text, names, captures, base)
}

fn make_match_at_shared(
    pattern: &Arc<str>,
    text: &Arc<str>,
    names: &Arc<[Option<String>]>,
    captures: &StrCaptures<'_>,
    base: usize,
) -> i64 {
    // Keep raw UTF-8 byte offsets in `state.text`. Converting each group to a
    // character offset here made every match O(subject length), which turned
    // callable `re.sub` over a large subject quadratic.
    let groups = (0..captures.len())
        .map(|index| {
            captures
                .span(index)
                .map(|(start, end)| (start + base, end + base))
        })
        .collect();
    value::match_new(
        Arc::clone(pattern),
        Arc::clone(text),
        groups,
        Arc::clone(names),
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
        Arc::from(latin1_string(source)),
        Arc::from(encoded),
        groups,
        regex_names_bytes(regex).into(),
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
            let source: &str = source;
            let text: &str = text;
            let anchored_storage;
            let pattern: &str = if anchored {
                anchored_storage = anchored_pattern(source, full, flags);
                &anchored_storage
            } else {
                source
            };
            let engine = match compile_str_engine(pattern, flags, || wildcard_alphabet_str(text), false) {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            match engine.first(text, 0) {
                Ok(Some(captures)) => make_match(source, text, &engine.names, &captures),
                Ok(None) => NONE,
                Err(err) => err,
            }
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let source: &[u8] = source.as_ref();
            let text: &[u8] = text.as_ref();
            let encoded = bytes_pattern_text(source);
            let anchored_storage;
            let pattern: &str = if anchored {
                anchored_storage = anchored_pattern(&encoded, full, flags);
                &anchored_storage
            } else {
                &encoded
            };
            let engine = match compile_bytes_engine_text(pattern, flags, || {
                wildcard_alphabet_bytes(text)
            }, false) {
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
        (Source::Bytes(source), Subject::Bytes(text)) => {
            findall_bytes(source.as_ref(), text.as_ref(), flags)
        }
        _ => domain_error(source, subject).unwrap_or(NONE),
    }
}

/// Visits every non-overlapping match of a single regex by span, applying
/// CPython's empty-match advance rule (advance one character after an empty
/// match; a non-empty match resumes at its end).
fn for_each_span_str<F: FnMut(usize, usize) -> bool>(
    regex: &Regex,
    text: &str,
    mut visit: F,
) {
    let mut at = 0usize;
    while let Some(found) = regex.find_at(text, at) {
        let (start, end) = (found.start(), found.end());
        if !visit(start, end) {
            break;
        }
        if start == end {
            if end >= text.len() {
                break;
            }
            at = match text[end..].chars().next() {
                Some(ch) => end + ch.len_utf8(),
                None => break,
            };
        } else {
            at = end;
        }
    }
}

/// [`for_each_span_str`] for bytes matches.
fn for_each_span_bytes<F: FnMut(usize, usize) -> bool>(
    regex: &regex_bytes::Regex,
    text: &[u8],
    mut visit: F,
) {
    let mut at = 0usize;
    while let Some(found) = regex.find_at(text, at) {
        let (start, end) = (found.start(), found.end());
        if !visit(start, end) {
            break;
        }
        if start == end {
            if end >= text.len() {
                break;
            }
            at = end + 1;
        } else {
            at = end;
        }
    }
}

fn findall_str(source: &str, text: &str, flags: i64) -> i64 {
    let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text), false) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let groups = engine.groups;
    if let (0, Some(regex)) = (groups, engine.single_standard()) {
        let mut items = Vec::new();
        let roots = crate::heap::root_values(&[]);
        for_each_span_str(regex, text, |start, end| {
            let item = value::str_alloc_slice(&text[start..end]);
            crate::heap::root_values(std::slice::from_ref(&item));
            items.push(item);
            true
        });
        let result = value::list_new(items);
        crate::heap::release_roots(roots);
        return result;
    }
    let mut items = Vec::new();
    let roots = crate::heap::root_values(&[]);
    let outcome = engine.for_each(text, |captures| {
        let item = if groups == 0 {
            captures
                .slice(text, 0)
                .map(value::str_alloc_slice)
                .unwrap_or(NONE)
        } else if groups == 1 {
            captures
                .slice(text, 1)
                .map(value::str_alloc_slice)
                .unwrap_or_else(|| value::str_alloc(String::new()))
        } else {
            let parts: Vec<i64> = (1..=groups)
                .map(|index| {
                    let part = captures
                        .slice(text, index)
                        .map(value::str_alloc_slice)
                        .unwrap_or_else(|| value::str_alloc(String::new()));
                    crate::heap::root_values(std::slice::from_ref(&part));
                    part
                })
                .collect();
            value::tuple_new(parts)
        };
        crate::heap::root_values(std::slice::from_ref(&item));
        items.push(item);
        Ok(true)
    });
    if let Err(err) = outcome {
        crate::heap::release_roots(roots);
        return err;
    }
    let result = value::list_new(items);
    crate::heap::release_roots(roots);
    result
}

fn findall_bytes(source: &[u8], text: &[u8], flags: i64) -> i64 {
    let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text), false) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let groups = engine
        .variants
        .first()
        .map(|regex| regex.captures_len().saturating_sub(1))
        .unwrap_or(0);
    if groups == 0 && engine.variants.len() == 1 {
        let mut items = Vec::new();
        let roots = crate::heap::root_values(&[]);
        for_each_span_bytes(&engine.variants[0], text, |start, end| {
            let item = value::bytes_new(text[start..end].to_vec());
            crate::heap::root_values(std::slice::from_ref(&item));
            items.push(item);
            true
        });
        let result = value::list_new(items);
        crate::heap::release_roots(roots);
        return result;
    }
    let mut items = Vec::new();
    let roots = crate::heap::root_values(&[]);
    engine.for_each(text, |_regex, captures| {
        let item = if groups == 0 {
            bytes_match_value(captures, 0, None)
        } else if groups == 1 {
            bytes_match_value(captures, 1, None)
        } else {
            let parts: Vec<i64> = (1..=groups)
                .map(|index| {
                    let part = bytes_match_value(captures, index, None);
                    crate::heap::root_values(std::slice::from_ref(&part));
                    part
                })
                .collect();
            value::tuple_new(parts)
        };
        crate::heap::root_values(std::slice::from_ref(&item));
        items.push(item);
        true
    });
    let result = value::list_new(items);
    crate::heap::release_roots(roots);
    result
}

/// `re.finditer`: an iterator over every non-overlapping `Match` object.
///
/// CPython returns a lazy iterator, so the matches are materialised eagerly
/// and wrapped in a list iterator: `next()`, `for` and `list()` all observe
/// the same sequence, and each match keeps [`match_mode`]'s group layout.
fn finditer(source: &Source, subject: &Subject, flags: i64) -> i64 {
    match (source, subject) {
        (Source::Str(source), Subject::Str(text)) => {
            let source: &str = source;
            let text: &str = text;
            let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text), false) {
                Ok(engine) => engine,
                Err(err) => return err,
            };
            let result = value::list_new(Vec::new());
            let shared: Arc<str> = Arc::from(text);
            let shared_pattern: Arc<str> = Arc::from(source);
            let names = engine.names();
            let outcome = engine.for_each(text, |captures| {
                let item = make_match_shared(&shared_pattern, &shared, &names, captures);
                if let Some(mut items) = value::list_items_mut(result) {
                    items.push(item);
                    crate::heap::write_barrier_edge(result, item);
                }
                Ok(true)
            });
            match outcome {
                Ok(()) => value::iter_new(result),
                Err(err) => err,
            }
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let source: &[u8] = source.as_ref();
            let text: &[u8] = text.as_ref();
            let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text), false)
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
            value::iter_new(result)
        }
        _ => domain_error(source, subject).unwrap_or(NONE),
    }
}

/// Validates backslash group references in a replacement template against
/// the compiled pattern's groups, raising `PatternError` eagerly like
/// CPython's template parser. Other escapes keep the existing substitution
/// semantics.
fn validate_replacement_template(
    template: &str,
    groups: usize,
    names: &[Option<String>],
    pattern: Option<&str>,
) -> Result<(), i64> {
    let chars: Vec<char> = template.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] != '\\' {
            index += 1;
            continue;
        }
        let slash = index;
        index += 1;
        let Some(&next) = chars.get(index) else {
            break;
        };
        match next {
            '\\' => {
                // Escaped backslash: the following character is literal.
                index += 1;
            }
            'g' if chars.get(index + 1) == Some(&'<') => {
                let name_start = index + 2;
                let Some(close) = chars[name_start..]
                    .iter()
                    .position(|&ch| ch == '>')
                    .map(|offset| name_start + offset)
                else {
                    // Unterminated name: current expansion consumes the rest.
                    break;
                };
                let name: String = chars[name_start..close].iter().collect();
                if !name.is_empty() {
                    let position = slash + 3;
                    if name.chars().all(|ch| ch.is_ascii_digit()) {
                        let number = name.parse::<u128>().unwrap_or(u128::MAX);
                        if number > groups as u128 {
                            let message = format!("invalid group reference {name}");
                            return Err(raise_pattern_error(pattern, &message, Some(position)));
                        }
                    } else if !names
                        .iter()
                        .skip(1)
                        .any(|candidate| candidate.as_deref() == Some(name.as_str()))
                    {
                        let message = format!("unknown group name '{name}'");
                        return Err(raise_pattern_error(pattern, &message, Some(position)));
                    }
                }
                index = close + 1;
            }
            'g' => {
                // `\g` not followed by `<` is kept literally by `replacement`.
                index += 1;
            }
            digit if digit.is_ascii_digit() => {
                let start = index;
                while index < chars.len() && chars[index].is_ascii_digit() {
                    index += 1;
                }
                // `\0...` is an octal/NUL escape rather than a group reference.
                if digit != '0' {
                    let digits: String = chars[start..index].iter().collect();
                    let number = digits.parse::<u128>().unwrap_or(u128::MAX);
                    if number > groups as u128 {
                        let message = format!("invalid group reference {digits}");
                        return Err(raise_pattern_error(pattern, &message, Some(slash + 1)));
                    }
                }
            }
            _ => {
                // Leave any other escape exactly as the existing translation
                // handles it; only advance past the backslash so the escaped
                // character is still scanned.
            }
        }
    }
    Ok(())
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
            let source: &str = source;
            let text: &str = text;
            let engine = compile_str_engine(source, flags, || wildcard_alphabet_str(text), false)?;
            if let Some(raw_template) = value::as_str(replacement_arg) {
                validate_replacement_template(
                    raw_template,
                    engine.groups,
                    &engine.names,
                    Some(raw_template),
                )?;
                // Only run the Python-to-Rust template translation when the
                // template actually contains escape or expansion syntax.
                let translated;
                let template = if raw_template.contains('\\') || raw_template.contains('$') {
                    translated = replacement(raw_template);
                    translated.as_str()
                } else {
                    raw_template
                };
                let (out, count) =
                    replace_str_template(engine.as_ref(), text, template, limit)?;
                return Ok((Replaced::Str(out), count));
            }
            if value::as_function(replacement_arg).is_none() {
                return Err(type_error(&format!(
                    "replacement must be str or callable, not {}",
                    value::type_name(replacement_arg)
                )));
            }
            let (out, count) =
                replace_str_callable(engine.as_ref(), text, source, replacement_arg, limit)?;
            Ok((Replaced::Str(out), count))
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            let source: &[u8] = source.as_ref();
            let text: &[u8] = text.as_ref();
            let engine = compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text), false)?;
            if let Some(raw_template) = value::as_bytes(replacement_arg) {
                let (groups, names) = match engine.variants.first() {
                    Some(regex) => (
                        regex.captures_len().saturating_sub(1),
                        regex_names_bytes(regex),
                    ),
                    None => (0, Vec::new()),
                };
                let decoded = latin1_string(raw_template);
                validate_replacement_template(&decoded, groups, &names, None)?;
                let translated;
                let template = if raw_template.contains(&b'\\') || raw_template.contains(&b'$') {
                    translated = replacement_bytes(raw_template);
                    translated.as_slice()
                } else {
                    raw_template
                };
                let (out, count) = replace_bytes_template(engine.as_ref(), text, template, limit);
                return Ok((Replaced::Bytes(out), count));
            }
            if value::as_function(replacement_arg).is_none() {
                return Err(type_error(&format!(
                    "replacement must be bytes or callable, not {}",
                    value::type_name(replacement_arg)
                )));
            }
            let (out, count) =
                replace_bytes_callable(engine.as_ref(), text, source, replacement_arg, limit)?;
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
) -> Result<(String, usize), i64> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut count = 0usize;
    if let (false, Some(regex)) = (template.contains('$'), engine.single_standard()) {
        // Literal template (no capture references or `$` escapes): a span
        // scan needs no capture slots at all.
        for_each_span_str(regex, text, |start, end| {
            if limit != 0 && count >= limit {
                return false;
            }
            out.push_str(&text[last..start]);
            out.push_str(template);
            last = end;
            count += 1;
            true
        });
        out.push_str(&text[last..]);
        return Ok((out, count));
    }
    let outcome = engine.for_each(text, |captures| {
        if limit != 0 && count >= limit {
            return Ok(false);
        }
        let Some((start, end)) = captures.span(0) else {
            return Ok(true);
        };
        out.push_str(&text[last..start]);
        captures.expand(template, &mut out);
        last = end;
        count += 1;
        Ok(true)
    });
    outcome?;
    out.push_str(&text[last..]);
    Ok((out, count))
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
    let mut pieces = 0usize;
    let mut error = None;
    let shared: Arc<str> = Arc::from(text);
    let shared_pattern: Arc<str> = Arc::from(pattern);
    let names = engine.names();
    let outcome = engine.for_each(text, |captures| {
        if limit != 0 && count >= limit {
            return Ok(false);
        }
        let Some((start, end)) = captures.span(0) else {
            return Ok(true);
        };
        if last < start {
            out.push_str(&text[last..start]);
            pieces += 1;
        }
        let match_object = make_match_shared(&shared_pattern, &shared, &names, captures);
        let replacement_value = crate::core::builtins::call(function, 1, [match_object].as_ptr());
        if exc::pending() {
            error = Some(NONE);
            return Ok(false);
        }
        let Some(replacement) = value::as_str(replacement_value) else {
            error = Some(type_error(&format!(
                "sequence item {pieces}: expected str instance, {} found",
                value::type_name(replacement_value)
            )));
            return Ok(false);
        };
        out.push_str(replacement);
        pieces += 1;
        last = end;
        count += 1;
        Ok(true)
    });
    outcome?;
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
    let mut out = Vec::with_capacity(text.len());
    let mut last = 0usize;
    let mut count = 0usize;
    if !template.contains(&b'$') && engine.variants.len() == 1 {
        for_each_span_bytes(&engine.variants[0], text, |start, end| {
            if limit != 0 && count >= limit {
                return false;
            }
            out.extend_from_slice(&text[last..start]);
            out.extend_from_slice(template);
            last = end;
            count += 1;
            true
        });
        out.extend_from_slice(&text[last..]);
        return (out, count);
    }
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
        (Source::Str(source), Subject::Str(text)) => {
            split_str(source, text, flags, maxsplit)
        }
        (Source::Bytes(source), Subject::Bytes(text)) => {
            split_bytes(source.as_ref(), text.as_ref(), flags, maxsplit)
        }
        _ => domain_error(source, &subject).unwrap_or(NONE),
    }
}

fn split_str(source: &str, text: &str, flags: i64, maxsplit: usize) -> i64 {
    let engine = match compile_str_engine(source, flags, || wildcard_alphabet_str(text), false) {
        Ok(engine) => engine,
        Err(err) => return err,
    };
    let result = value::list_new(Vec::new());
    let mut last = 0usize;
    let mut count = 0usize;
    let outcome = engine.for_each(text, |captures| {
        if maxsplit != 0 && count >= maxsplit {
            return Ok(false);
        }
        let Some((start, end)) = captures.span(0) else {
            return Ok(true);
        };
        push_part(result, &text[last..start]);
        for index in 1..captures.len() {
            match captures.slice(text, index) {
                Some(part) => push_part(result, part),
                None => push_none(result),
            }
        }
        last = end;
        count += 1;
        Ok(true)
    });
    if let Err(err) = outcome {
        return err;
    }
    push_part(result, &text[last..]);
    result
}

fn split_bytes(source: &[u8], text: &[u8], flags: i64, maxsplit: usize) -> i64 {
    let engine = match compile_bytes_engine(source, flags, || wildcard_alphabet_bytes(text), false) {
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
            match captures.get(index) {
                Some(found) => push_part_bytes(result, found.as_bytes()),
                None => push_none(result),
            }
        }
        last = whole.end();
        count += 1;
        true
    });
    push_part_bytes(result, &text[last..]);
    result
}

/// Appends one value to a split result list, publishing the GC edge.
fn push_value(result: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(result) {
        items.push(item);
        crate::heap::write_barrier_edge(result, item);
    }
}

/// Appends `None` to a split result list for an unmatched capturing group,
/// matching CPython's `re.split` output.
fn push_none(result: i64) {
    push_value(result, NONE);
}

/// Appends one split piece to the result list, publishing the GC edge.
fn push_part(result: i64, part: &str) {
    let item = value::str_alloc(part.to_string());
    push_value(result, item);
}

/// [`push_part`] for a bytes split.
fn push_part_bytes(result: i64, part: &[u8]) {
    let item = value::bytes_new(part.to_vec());
    push_value(result, item);
}

/// Module-level functions.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // `re.Scanner` construction and scanning (the class value is
        // `re.Scanner`; its methods dispatch here).
        "Scanner.__init__" => scanner_init(args),
        "Scanner.scan" => scanner_scan(args),
        // `re.purge()` clears every cached compiled engine, like CPython's
        // pattern cache purge.
        "purge" => {
            purge_engine_cache();
            NONE
        }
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
                    if let Err(err) = compile_str_engine(source, flags, || vec!['a'], true) {
                        return err;
                    }
                    value::pattern_new(source.to_string(), flags)
                }
                Source::Bytes(source) => {
                    if let Err(err) =
                        compile_bytes_engine(source.as_ref(), flags, || vec!['a'], true)
                    {
                        return err;
                    }
                    value::pattern_new(
                        latin1_string(source.as_ref()),
                        flags | BYTES_PATTERN,
                    )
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
        // `re.PatternError`: the module-qualified spelling CPython's
        // traceback renders for a class defined outside `__main__`/`builtins`.
        ("__module__".to_string(), value::str_alloc("re".to_string())),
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
///
/// CPython's `PatternError.__str__` appends ` at position N` to `msg`, and the
/// exception's `args` carry the rendered text; `msg` itself stays the bare
/// diagnostic. `pattern` is stored on the instance when the error carries a
/// position, matching `re.compile`.
pub(crate) fn raise_pattern_error(
    pattern: Option<&str>,
    message: &str,
    pos: Option<usize>,
) -> i64 {
    let class = pattern_error_class();
    let rendered = match pos {
        Some(position) => format!("{message} at position {position}"),
        None => message.to_string(),
    };
    let msg = value::str_alloc(message.to_string());
    let rendered_value = value::str_alloc(rendered);
    let pattern_value = match (pattern, pos) {
        (Some(text), Some(_)) => value::str_alloc(text.to_string()),
        _ => NONE,
    };
    let roots = crate::heap::root_values(&[msg, rendered_value, pattern_value, class]);
    let argv = [rendered_value];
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
    value::instance_setattr(instance, "pattern".to_string(), pattern_value);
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
        Source::Str(source) => match compile_str_engine(source, flags, || vec!['a'], true) {
            Ok(_) => value::pattern_new(source.to_string(), flags),
            Err(error) => error,
        },
        Source::Bytes(source) => match compile_bytes_engine(source.as_ref(), flags, || vec!['a'], true)
        {
            Ok(_) => value::pattern_new(latin1_string(source.as_ref()), flags | BYTES_PATTERN),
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
    if let Err(error) = compile_str_engine(&combined, flags, || vec!['a'], true) {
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
            let engine =
                match compile_str_engine(&anchored_pattern(phrase, false, flags), flags, || {
                    wildcard_alphabet_str(slice)
                }, false) {
                    Ok(engine) => engine,
                    Err(error) => return error,
                };
            // The combined lexicon is one alternation, so the *first* phrase
            // that matches at this position wins — including a zero-width
            // match, which ends the scan (CPython's `if i == j: break`).
            match engine.first(slice, 0) {
                Ok(Some(captures)) => {
                    if let Some((_, end)) = captures.span(0) {
                        matched = Some((
                            order,
                            end,
                            captures.slice(slice, 0).unwrap_or("").to_string(),
                        ));
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => return error,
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
            value::str_alloc(state.text.to_string())
        }),
        "re" => Some(value::pattern_new(state.pattern.to_string(), 0)),
        // `Match.expand(template)` is a method; `getattr` reaches it here
        // because it is not part of the group/span name list.
        "expand" => Some(value::bound_method_new(obj, "expand".to_string())),
        "pos" => Some(crate::ops::int_result(0)),
        "endpos" => Some(crate::ops::int_result(if bytes {
            state.text.len() as i64
        } else {
            state.text.chars().count() as i64
        })),
        "lastindex" => Some(match last_participating_group(state) {
            Some(group) => crate::ops::int_result(group as i64),
            None => NONE,
        }),
        "lastgroup" => {
            let last = last_participating_group(state)
                .and_then(|group| state.names.get(group).cloned().flatten());
            Some(last.map_or(NONE, value::str_alloc))
        }
        "regs" => {
            let mut spans = Vec::with_capacity(match_group_count(state));
            for position in state.groups.iter().take(match_group_count(state)) {
                match position {
                    Some((start, end)) => {
                        let start = match_offset(state, *start) as i64;
                        let end = match_offset(state, *end) as i64;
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
        Source::Bytes(Cow::Owned(latin1_bytes(&state.source)))
    } else {
        Source::Str(state.source.as_str())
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
            // CPython clamps `pos`/`endpos` into `[0, length]` (negative
            // values become 0 and values past the end become `length`),
            // then pulls `endpos` back to `pos` when they cross.
            let length = length as i64;
            let pos = match args.get(1).copied() {
                None | Some(NONE) => 0,
                Some(value) => match value::as_integer(value) {
                    Some(position) => position.clamp(0, length) as usize,
                    None => return type_error("position must be an integer"),
                },
            };
            let endpos = match args.get(2).copied() {
                None | Some(NONE) => length as usize,
                Some(value) => match value::as_integer(value) {
                    Some(position) => position.clamp(0, length) as usize,
                    None => return type_error("endpos must be an integer"),
                },
            };
            let endpos = endpos.max(pos);
            match (&source, &subject) {
                (Source::Str(source), Subject::Str(text)) => {
                    let source: &str = source;
                    let text: &str = text;
                    let Some((slice, base)) = slice_bounds(text, pos, endpos) else {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range");
                    };
                    let anchored_storage;
                    let pattern: &str = if name == "search" {
                        source
                    } else {
                        anchored_storage = anchored_pattern(source, name == "fullmatch", flags);
                        &anchored_storage
                    };
                    let engine = match compile_str_engine(
                        pattern,
                        flags,
                        || wildcard_alphabet_str(slice),
                        false,
                    ) {
                        Ok(engine) => engine,
                        Err(err) => return err,
                    };
                    match engine.first(slice, 0) {
                        Ok(Some(captures)) => make_match_at(
                            source,
                            Arc::from(text),
                            &engine.names,
                            &captures,
                            base,
                        ),
                        Ok(None) => NONE,
                        Err(err) => err,
                    }
                }
                (Source::Bytes(source), Subject::Bytes(text)) => {
                    let source: &[u8] = source.as_ref();
                    let text: &[u8] = text.as_ref();
                    let Some((slice, base)) = slice_bounds_bytes(text, pos, endpos) else {
                        return exc::raise_with_message(INDEX_ERROR, "position out of range");
                    };
                    let encoded = bytes_pattern_text(source);
                    let anchored_storage;
                    let pattern: &str = if name == "search" {
                        &encoded
                    } else {
                        anchored_storage = anchored_pattern(&encoded, name == "fullmatch", flags);
                        &anchored_storage
                    };
                    let engine = match compile_bytes_engine_text(
                        pattern,
                        flags,
                        || wildcard_alphabet_bytes(slice),
                        false,
                    ) {
                        Ok(engine) => engine,
                        Err(err) => return err,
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
            let pattern_value = match &source {
                Source::Str(text) => value::str_alloc_slice(text),
                Source::Bytes(bytes) => value::str_alloc(latin1_string(bytes)),
            };
            value::namespace_new(vec![
                ("pattern".to_string(), pattern_value),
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
/// domain. Stored group positions are UTF-8 byte offsets into `state.text`.
fn match_group_value(state: &MatchState, start: usize, end: usize, bytes: bool) -> i64 {
    let start = start.min(state.text.len());
    let end = end.min(state.text.len()).max(start);
    let slice = &state.text[start..end];
    if bytes {
        value::bytes_new(latin1_bytes(slice))
    } else {
        value::str_alloc(slice.to_string())
    }
}

/// Converts a stored group position to the Python-visible character offset.
/// Bytes matches store a Latin-1 string with one character per byte, so this
/// is the encoded byte offset for them as well.
fn match_offset(state: &MatchState, offset: usize) -> usize {
    char_offset(&state.text, offset)
}

/// Group number of a capture name, if the pattern declared that name.
fn group_index(state: &MatchState, name: &str) -> Option<usize> {
    state
        .names
        .iter()
        .position(|entry| entry.as_deref() == Some(name))
}

/// Group CPython reports as `Match.lastindex`/`lastgroup`: the last
/// participating group to close (the greatest `body_end` in the pattern
/// structure), falling back to the highest participating group number when
/// the structure cannot be scanned.
fn last_participating_group(state: &MatchState) -> Option<usize> {
    let count = match_group_count(state);
    let participating = |group: usize| {
        group > 0 && group < count && state.groups[group].is_some()
    };
    let chars: Vec<char> = state.pattern.chars().collect();
    let structure = scan_structure(&chars);
    if let Some(span) = structure
        .groups
        .iter()
        .filter(|span| participating(span.number))
        .max_by_key(|span| span.body_end)
    {
        return Some(span.number);
    }
    (1..count).rev().find(|&group| participating(group))
}

/// `Match.expand(template)` / the substitution half of `sub`/`subn`: expands
/// Python replacement escapes against this match.
///
/// `\1`..`\99` and `\g<number>` insert a group (empty when that group did not
/// participate), `\g<name>` inserts a named group, and any other `\x` inserts
/// `x` literally. `text` is the Latin-1 payload, so a bytes match expands into
/// Latin-1 text that [`latin1_bytes`] turns back into bytes.
fn expand_template(state: &MatchState, template: &str, _bytes: bool) -> String {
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
                push_expanded_group(state, &name, &mut out);
                index = close + 1;
            }
            digit if digit.is_ascii_digit() => {
                let mut digits = String::new();
                let mut cursor = index;
                while cursor < chars.len() && chars[cursor].is_ascii_digit() && digits.len() < 2 {
                    digits.push(chars[cursor]);
                    cursor += 1;
                }
                push_expanded_group(state, &digits, &mut out);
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
fn push_expanded_group(state: &MatchState, name: &str, out: &mut String) {
    let group = match name.parse::<usize>() {
        Ok(number) => Some(number),
        Err(_) => group_index(state, name),
    };
    let Some(group) = group else {
        return;
    };
    if let Some(Some((start, end))) = state.groups.get(group).copied() {
        let start = start.min(state.text.len());
        let end = end.min(state.text.len()).max(start);
        out.push_str(&state.text[start..end]);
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
    if name == "group" && args.len() > 1 {
        // `group(g1, g2, ...)` returns a tuple of the requested groups.
        let mut values = Vec::with_capacity(args.len());
        for &raw in args {
            let group = match resolve_match_group(state, raw) {
                Ok(group) => group,
                Err(err) => return err,
            };
            values.push(match state.groups[group] {
                Some((start, end)) => match_group_value(state, start, end, bytes),
                None => NONE,
            });
        }
        return value::tuple_new(values);
    }
    if args.len() > 1 {
        return type_error(&format!(
            "Match.{name}() takes at most 1 argument ({} given)",
            args.len()
        ));
    }
    let group = match resolve_match_group(state, args.first().copied().unwrap_or(NONE)) {
        Ok(group) => group,
        Err(err) => return err,
    };
    let position = state.groups[group];
    match name {
        "group" => match position {
            Some((start, end)) => match_group_value(state, start, end, bytes),
            None => NONE,
        },
        "start" => match position {
            Some((start, _)) => crate::ops::int_result(match_offset(state, start) as i64),
            None => crate::ops::int_result(-1),
        },
        "end" => match position {
            Some((_, end)) => crate::ops::int_result(match_offset(state, end) as i64),
            None => crate::ops::int_result(-1),
        },
        "span" => match position {
            Some((start, end)) => value::tuple_new(vec![
                crate::ops::int_result(match_offset(state, start) as i64),
                crate::ops::int_result(match_offset(state, end) as i64),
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
        // CPython implicitly adds `UNICODE` to a `str` pattern unless `ASCII`
        // is set, while a bytes pattern never carries it. The internal
        // bytes-domain marker is masked out of both.
        "flags" => Some(crate::ops::int_result(if is_bytes_pattern(state) {
            state.flags & !BYTES_PATTERN
        } else {
            let flags = state.flags & !BYTES_PATTERN;
            flags | if flags & ASCII != 0 { 0 } else { UNICODE }
        })),
        // `Pattern.groups`: the number of capturing groups.
        // `Pattern.groupindex`: `{name: number}` for the named groups.
        "groups" | "groupindex" => {
            let flags = state.flags & !BYTES_PATTERN;
            if is_bytes_pattern(state) {
                let decoded = latin1_bytes(&state.source);
                let engine = match compile_bytes_engine(&decoded, flags, || vec!['a'], true) {
                    Ok(engine) => engine,
                    Err(err) => return Some(err),
                };
                match engine.variants.first() {
                    Some(regex) if attr == "groups" => {
                        Some(crate::ops::int_result((regex.captures_len() - 1) as i64))
                    }
                    Some(regex) => Some(group_index_dict(&regex_names_bytes(regex))),
                    None if attr == "groups" => Some(crate::ops::int_result(0)),
                    None => Some(group_index_dict(&[])),
                }
            } else {
                let engine =
                    match compile_str_engine(&state.source, flags, || vec!['a'], true) {
                        Ok(engine) => engine,
                        Err(err) => return Some(err),
                    };
                if attr == "groups" {
                    Some(crate::ops::int_result(engine.groups as i64))
                } else {
                    Some(group_index_dict(&engine.names))
                }
            }
        }
        // `Pattern.subn(...)` and `Pattern.scanner(string)` are methods;
        // `getattr` must hand back bound method values so calls reach
        // `pattern_method` (the dispatcher binds `sub`/`split` directly but
        // leaves `subn`/`scanner` to this attribute path).
        "subn" => Some(value::bound_method_new(obj, "subn".to_string())),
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

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

/// Dispatches positional `re`/`re._compiler` calls, keeping the deprecated
/// `sre_*` facade spellings on the legacy arms' paths.
fn call_module(module: &str, function: &str, args: &[i64]) -> i64 {
    match module {
        "re._compiler" => submodule_call("re._compiler", function, args),
        "re" => match function {
            // `re._compiler.compile`/`isstring` are read as module attributes
            // but dispatched through `re`'s table (the facade has no spec).
            "_compiler_compile" => submodule_call("re._compiler", "compile", args),
            "_compiler_isstring" => submodule_call("re._compiler", "isstring", args),
            _ => call(function, args),
        },
        _ => crate::modules::missing_attribute(module, function),
    }
}

/// Materialises `re` flag/class constants and the `re._compiler`,
/// `re._constants` and `re._parser` members the `sre_*` facades re-export.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    match module {
        "re" => Some(constant(name)),
        "re._compiler" | "re._constants" | "re._parser" => {
            Some(submodule_constant(module, name))
        }
        _ => None,
    }
}

/// Materialises attributes of the deprecated `sre_*` facades: their two
/// functions are native values dispatched back through `re`'s table and every
/// other name is a shared submodule constant. The `re` facade itself returns
/// `None` so the central spec path applies.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    if matches!(module, "re._compiler" | "re._constants" | "re._parser") {
        return Some(match (module, name) {
            ("re._compiler", "compile") => {
                value::native_function_new("re", "_compiler_compile", 1)
            }
            ("re._compiler", "isstring") => {
                value::native_function_new("re", "_compiler_isstring", 1)
            }
            _ => submodule_constant(module, name),
        });
    }
    None
}

#[cfg(test)]
mod tests;

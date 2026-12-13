//! `html`: `escape`/`unescape` for HTML text.

use super::ModuleDef;
use super::*;

fn html_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "escape" => {
            let Some(text) = args.first().and_then(|value| value::as_str(*value)) else {
                return exc::raise_with_message(TYPE_ERROR, "escape() argument must be str");
            };
            let quote = args.get(1).is_none_or(|value| value::truthy(*value));
            let mut out = String::with_capacity(text.len());
            for character in text.chars() {
                match character {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' if quote => out.push_str("&quot;"),
                    '\'' if quote => out.push_str("&#x27;"),
                    other => out.push(other),
                }
            }
            value::str_alloc(out)
        }
        "unescape" => {
            let Some(text) = args.first().and_then(|value| value::as_str(*value)) else {
                return exc::raise_with_message(TYPE_ERROR, "unescape() argument must be str");
            };
            match html5_table() {
                Some(html5) => value::str_alloc(unescape_with(text, html5)),
                None => value::str_alloc(text.to_string()),
            }
        }
        _ => missing_attribute("html", function),
    }
}

/// Imports `html.entities` and returns its `html5` mapping, which is the
/// reference table CPython's `html.unescape` consults.
fn html5_table() -> Option<i64> {
    let module_name = value::str_alloc("html.entities".to_string());
    let roots = crate::heap::root_values(std::slice::from_ref(&module_name));
    crate::modules::importlib::import_module(module_name, NONE);
    crate::heap::release_roots(roots);
    if exc::pending() {
        exc::clear();
        return None;
    }
    let table = crate::modules::module_get_by_name("html.entities", "html5");
    if crate::exc::pending() || table == NONE {
        crate::exc::clear();
        return None;
    }
    Some(table)
}

/// `html.unescape`'s character-reference replacement (see CPython's
/// `_replace_charref` and the `_charref` scanner).
fn unescape_with(text: &str, html5: i64) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] != '&' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        match replace_charref(&chars, index + 1, html5) {
            Some((next, replacement)) => {
                out.push_str(&replacement);
                index = next;
            }
            None => {
                out.push('&');
                index += 1;
            }
        }
    }
    out
}

const NAMED_STOP: [char; 8] = ['\t', '\n', '\x0c', ' ', '<', '&', '#', ';'];

fn replace_charref(chars: &[char], start: usize, html5: i64) -> Option<(usize, String)> {
    let first = *chars.get(start)?;
    if first == '#' {
        // Numeric: `#[0-9]+;?` or `#[xX][0-9a-fA-F]+;?`.
        let mut at = start + 1;
        let hex = chars.get(at).is_some_and(|c| *c == 'x' || *c == 'X');
        if hex {
            at += 1;
        }
        let digits_start = at;
        while at < chars.len()
            && if hex {
                chars[at].is_ascii_hexdigit()
            } else {
                chars[at].is_ascii_digit()
            }
        {
            at += 1;
        }
        if at == digits_start {
            return None;
        }
        let digits: String = chars[digits_start..at].iter().collect();
        if at < chars.len() && chars[at] == ';' {
            at += 1;
        }
        let num = u32::from_str_radix(&digits, if hex { 16 } else { 10 }).ok()?;
        let replacement = match invalid_charref(num) {
            Some(replacement) => replacement.to_string(),
            None => {
                if (0xD800..=0xDFFF).contains(&num) || num > 0x10FFFF {
                    '\u{FFFD}'.to_string()
                } else if invalid_codepoint(num) {
                    String::new()
                } else {
                    char::from_u32(num).unwrap_or('\u{FFFD}').to_string()
                }
            }
        };
        return Some((at, replacement));
    }
    // Named: `[^\t\n\f <&#;]{1,32};?`.
    let mut at = start;
    let mut count = 0usize;
    while at < chars.len() && count < 32 && !NAMED_STOP.contains(&chars[at]) {
        at += 1;
        count += 1;
    }
    if at == start {
        return None;
    }
    if at < chars.len() && chars[at] == ';' {
        at += 1;
    }
    let name: String = chars[start..at].iter().collect();
    if let Some(found) = entity_lookup(html5, &name) {
        return Some((at, found));
    }
    // The longest matching prefix wins, skipping the full name (already
    // tried): Python's `range(len(s)-1, 1, -1)`.
    let length = name.chars().count();
    for x in (2..length).rev() {
        let prefix: String = name.chars().take(x).collect();
        if let Some(mut found) = entity_lookup(html5, &prefix) {
            let rest: String = name.chars().skip(x).collect();
            found.push_str(&rest);
            return Some((at, found));
        }
    }
    Some((at, format!("&{name}")))
}

fn entity_lookup(html5: i64, name: &str) -> Option<String> {
    let pairs = value::as_dict(html5)?;
    for &(key, item) in pairs.iter() {
        if value::as_str(key) == Some(name) {
            return value::as_str(item).map(str::to_string);
        }
    }
    None
}

/// The Windows-1252 remapping CPython applies to invalid numeric references.
fn invalid_charref(num: u32) -> Option<&'static str> {
    Some(match num {
        0x00 => "\u{fffd}",
        0x0d => "\r",
        0x80 => "\u{20ac}",
        0x82 => "\u{201a}",
        0x83 => "\u{0192}",
        0x84 => "\u{201e}",
        0x85 => "\u{2026}",
        0x86 => "\u{2020}",
        0x87 => "\u{2021}",
        0x88 => "\u{02c6}",
        0x89 => "\u{2030}",
        0x8a => "\u{0160}",
        0x8b => "\u{2039}",
        0x8c => "\u{0152}",
        0x8e => "\u{017d}",
        0x91 => "\u{2018}",
        0x92 => "\u{2019}",
        0x93 => "\u{201c}",
        0x94 => "\u{201d}",
        0x95 => "\u{2022}",
        0x96 => "\u{2013}",
        0x97 => "\u{2014}",
        0x98 => "\u{02dc}",
        0x99 => "\u{2122}",
        0x9a => "\u{0161}",
        0x9b => "\u{203a}",
        0x9c => "\u{0153}",
        0x9e => "\u{017e}",
        0x9f => "\u{0178}",
        _ => return None,
    })
}

/// Code points CPython replaces with the empty string (control characters and
/// noncharacters).
fn invalid_codepoint(num: u32) -> bool {
    matches!(num, 0x1..=0x8 | 0xb | 0xe..=0x1f | 0x7f..=0x9f)
        || (0xFDD0..=0xFDEF).contains(&num)
        || (num & 0xFFFF) == 0xFFFE
        || (num & 0xFFFF) == 0xFFFF
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(html_call),
    ..ModuleDef::EMPTY
};

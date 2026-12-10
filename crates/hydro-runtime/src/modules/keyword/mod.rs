//! `keyword`: the Python keyword tables and membership tests.
//!
//! `kwlist`/`softkwlist` return fresh lists on every access, exactly like the
//! module attributes in CPython. `iskeyword`/`issoftkeyword` test against the
//! static tables (never the mutable lists) and behave like CPython's
//! `frozenset.__contains__`: any non-string value is simply absent, so it
//! returns `False` rather than raising.

use super::ModuleDef;

use crate::container;
use crate::exc::{self, ATTRIBUTE_ERROR};
use crate::value::{self, FALSE, NONE, TRUE};

/// `keyword.kwlist` for CPython 3.14, in grammar order.
const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// `keyword.softkwlist` for CPython 3.14.
const SOFT_KEYWORDS: &[&str] = &["_", "case", "match", "type"];

/// `keyword.kwlist`: a fresh list of tagged strings on every access.
pub(crate) fn kwlist() -> i64 {
    names(KEYWORDS)
}

/// `keyword.softkwlist`: a fresh list of tagged strings on every access.
pub(crate) fn softkwlist() -> i64 {
    names(SOFT_KEYWORDS)
}

fn names(table: &[&str]) -> i64 {
    // Allocate the list first and keep it in a tagged local: appending through
    // the write barrier keeps every element reachable if the loop allocates
    // enough to trigger a collection.
    let list = value::list_new(Vec::with_capacity(table.len()));
    for &name in table {
        let item = value::str_alloc(name.to_string());
        container::list_append(list, item);
    }
    list
}

fn iskeyword(argument: i64) -> i64 {
    match value::as_str(argument) {
        Some(name) if KEYWORDS.contains(&name) => TRUE,
        _ => FALSE,
    }
}

fn issoftkeyword(argument: i64) -> i64 {
    match value::as_str(argument) {
        Some(name) if SOFT_KEYWORDS.contains(&name) => TRUE,
        _ => FALSE,
    }
}

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    match function {
        "iskeyword" => iskeyword(argument),
        "issoftkeyword" => issoftkeyword(argument),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'keyword' has no attribute '{function}'"),
        ),
    }
}

/// Materialises the two list attributes through the shared `constant_value`
/// dispatcher; every other name is not this module's constant.
fn constant(name: &str) -> Option<i64> {
    match name {
        "kwlist" => Some(kwlist()),
        "softkwlist" => Some(softkwlist()),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

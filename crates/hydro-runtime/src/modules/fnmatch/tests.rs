#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(value: &str) -> i64 {
    value::str_from_bytes(value.as_bytes())
}

fn matches(name: &str, pattern: &str) -> bool {
    call("fnmatch", &[text(name), text(pattern)]) == value::TRUE
}

fn translated(pattern: &str) -> String {
    value::as_str(call("translate", &[text(pattern)]))
        .expect("translate returns str")
        .to_string()
}

#[test]
fn wildcards_match_like_cpython() {
    assert!(matches("foo.py", "*.py"));
    assert!(matches(".bashrc", "*"));
    assert!(matches("abc", "a?c"));
    assert!(!matches("ac", "a?c"));
    assert!(matches("abc", "a*c"));
    assert!(matches("abc", "a**c"));
    assert!(matches("abc", "*"));
    assert!(matches("", "*"));
    assert!(!matches("abc", "a?"));
    assert!(!matches("abc", "b*"));
    // A backslash is an ordinary character, not an escape.
    assert!(!matches("a*b", "a\\*b"));
    assert!(matches("a\\b", "a\\*b"));
    assert!(matches("a\\xb", "a\\*b"));
    assert!(!matches("a\\b", "a\\\\b"));
    assert!(matches("a\\\\b", "a\\\\b"));
    assert!(!matches("*", "\\*"));
    assert!(matches("\\x", "\\*"));
    assert!(matches("abc", "a[bc]c"));
}

#[test]
fn brackets_and_ranges() {
    assert!(matches("a", "[abc]"));
    assert!(matches("b", "[a-c]"));
    assert!(!matches("d", "[a-c]"));
    assert!(matches("d", "[!a-c]"));
    assert!(!matches("a", "[!a-c]"));
    assert!(matches("]", "[]]"));
    assert!(matches("^", "[\\^]"));
    assert!(matches("x", "[x-]"));
    assert!(matches("-", "[x-]"));
    assert!(matches("[", "[[]"));
    // Unterminated brackets are literal.
    assert!(matches("[", "["));
    assert!(matches("[!]", "[!]"));
    assert!(!matches("a", "[!]"));
    // A reversed range matches nothing, and a negated one matches all.
    assert!(!matches("a", "[z-a]"));
    assert!(matches("a", "[!z-a]"));
}

#[test]
fn translate_has_cpython_shape() {
    assert_eq!(translated("*.py"), r"(?s:.*\.py)\z");
    assert_eq!(translated("a?c"), r"(?s:a.c)\z");
    assert_eq!(translated("[a-c]"), r"(?s:[a-c])\z");
    assert_eq!(translated("[!a]"), r"(?s:[^a])\z");
    assert_eq!(translated("[[]"), r"(?s:[\[])\z");
    assert_eq!(translated("[]]"), r"(?s:[]])\z");
    assert_eq!(translated("a.b"), r"(?s:a\.b)\z");
    assert_eq!(translated("a\\*b"), r"(?s:a\\.*b)\z");
    assert_eq!(translated("**a*a****a"), r"(?s:(?>.*?a)(?>.*?a).*a)\z");
    assert_eq!(translated(""), r"(?s:)\z");
}

#[test]
fn filter_and_filterfalse_keep_original_values() {
    let names = value::list_new(vec![text("a.py"), text("b.txt"), text("c.py")]);
    let pattern = text("*.py");
    let kept = call("filter", &[names, pattern]);
    let items = value::as_list(kept).expect("list").to_vec();
    assert_eq!(items.len(), 2);
    assert_eq!(value::as_str(items[0]), Some("a.py"));
    assert_eq!(value::as_str(items[1]), Some("c.py"));
    let dropped = call("filterfalse", &[names, pattern]);
    let items = value::as_list(dropped).expect("list").to_vec();
    assert_eq!(items.len(), 1);
    assert_eq!(value::as_str(items[0]), Some("b.txt"));
}

#[test]
fn filter_does_not_treat_backslash_as_a_separator() {
    let names = value::list_new(vec![text("usr/bin"), text("usr"), text("usr\\lib")]);
    let kept = call("filter", &[names, text("usr\\*")]);
    let items = value::as_list(kept).expect("list").to_vec();
    assert_eq!(items.len(), 1);
    assert_eq!(value::as_str(items[0]), Some("usr\\lib"));
    let dropped = call("filterfalse", &[names, text("usr/*")]);
    let items = value::as_list(dropped).expect("list").to_vec();
    assert_eq!(items.len(), 2);
    assert_eq!(value::as_str(items[0]), Some("usr"));
    assert_eq!(value::as_str(items[1]), Some("usr\\lib"));
}

#[test]
fn mixed_str_and_bytes_raise_type_error() {
    exc::init();
    let names = value::list_new(vec![text("test")]);
    let bytes_pattern = value::bytes_new(b"*".to_vec());
    assert_eq!(call("filter", &[names, bytes_pattern]), NONE);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn non_string_arguments_report_type_error() {
    exc::init();
    let one = value::encode_int(1).expect("tagged int");
    assert_eq!(call("fnmatch", &[one, one]), NONE);
    assert!(exc::pending());
    exc::clear();
}

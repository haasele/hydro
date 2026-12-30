#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn strings(list: i64) -> Vec<&'static str> {
    value::as_list(list)
        .expect("list value")
        .iter()
        .map(|item| value::as_str(*item).expect("string element"))
        .collect()
}

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

#[test]
fn lists_match_cpython() {
    exc::init();
    let keywords = strings(kwlist());
    assert_eq!(keywords.len(), 35);
    assert_eq!(keywords.first().copied(), Some("False"));
    assert_eq!(keywords.last().copied(), Some("yield"));
    assert_eq!(strings(softkwlist()), ["_", "case", "match", "type"]);
    assert!(!exc::pending());
}

#[test]
fn lists_are_fresh_on_every_access() {
    exc::init();
    let first = kwlist();
    let second = kwlist();
    assert_ne!(first, second);
    assert_eq!(strings(first), strings(second));
    // Mutating one module-level list must not change the other copy.
    container::list_append(first, text("not_a_keyword"));
    assert_eq!(strings(second).len(), 35);
    assert_eq!(strings(kwlist()).len(), 35);
    assert!(!exc::pending());
}

#[test]
fn membership_uses_the_static_tables() {
    exc::init();
    let list = kwlist();
    container::list_append(list, text("not_a_keyword"));
    assert_eq!(call("iskeyword", &[text("not_a_keyword")]), FALSE);
    assert_eq!(call("iskeyword", &[text("False")]), TRUE);
    assert_eq!(call("iskeyword", &[text("yield")]), TRUE);
    assert_eq!(call("iskeyword", &[text("match")]), FALSE);
    assert_eq!(call("issoftkeyword", &[text("match")]), TRUE);
    assert_eq!(call("issoftkeyword", &[text("False")]), FALSE);
    assert!(!exc::pending());
}

#[test]
fn non_string_values_are_not_keywords() {
    exc::init();
    let number = value::encode_int(42).expect("tagged int");
    let empty_list = value::list_new(Vec::new());
    assert_eq!(call("iskeyword", &[number]), FALSE);
    assert_eq!(call("iskeyword", &[empty_list]), FALSE);
    assert_eq!(call("issoftkeyword", &[NONE]), FALSE);
    assert!(!exc::pending());
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{encode_int, list_new, str_alloc};

fn text(s: &str) -> i64 {
    str_alloc(s.to_string())
}

fn list(items: &[i64]) -> i64 {
    list_new(items.to_vec())
}

fn suggest(candidates: &[&str], item: &str) -> i64 {
    let values: Vec<i64> = candidates.iter().map(|s| text(s)).collect();
    call("_generate_suggestions", &[list(&values), text(item)])
}

fn matched(result: i64) -> Option<String> {
    value::as_str(result).map(|s| s.to_string())
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

#[test]
fn returns_closest_candidate_within_budget() {
    exc::init();
    assert_eq!(
        matched(suggest(&["abc", "abd"], "ab")).as_deref(),
        Some("abc")
    );
    assert_eq!(
        matched(suggest(&["hello", "world"], "hellp")).as_deref(),
        Some("hello")
    );
    // Equal candidates are skipped rather than returned: `"abc"` is equal
    // to the item, so the only remaining candidate `"ab"` (distance 2)
    // wins even though it is farther away.
    assert_eq!(
        matched(suggest(&["abc", "ab"], "abc")).as_deref(),
        Some("ab")
    );
    // A candidate that fits the one-third budget wins immediately; later
    // candidates cannot replace it because the budget shrinks by one.
    assert_eq!(
        matched(suggest(&["ab", "acb"], "ab")).as_deref(),
        Some("acb")
    );
    // A strictly nearer candidate can still replace an earlier one: the
    // case flip in `"abC"` costs 1, the trailing insert in `"abcd"` 2.
    assert_eq!(
        matched(suggest(&["abcd", "abC"], "abc")).as_deref(),
        Some("abC")
    );
    assert!(!exc::pending());
}

#[test]
fn case_flips_are_cheap() {
    exc::init();
    // Three ASCII case flips cost 3, exactly the one-third budget for
    // three-byte strings, and the first accepted candidate wins.
    assert_eq!(
        matched(suggest(&["ABC", "abc"], "abc")).as_deref(),
        Some("ABC")
    );
    // The lookup is byte-based: `é` is two UTF-8 bytes, so `"héllo"`
    // still comes within budget of `"hello"`, while the equal candidate
    // `"hello"` is skipped.
    assert_eq!(
        matched(suggest(&["héllo", "hello"], "hello")).as_deref(),
        Some("héllo")
    );
    assert_eq!(
        matched(suggest(&["héllo", "hello"], "héllo")).as_deref(),
        Some("hello")
    );
    assert!(!exc::pending());
}

#[test]
fn distant_candidates_are_ignored() {
    exc::init();
    assert_eq!(suggest(&["a", "b"], "zzz"), NONE);
    assert_eq!(suggest(&["abcd"], "ab"), NONE);
    assert_eq!(suggest(&[], "x"), NONE);
    // `"abc"` alone equals the item and is skipped.
    assert_eq!(suggest(&["abc"], "abc"), NONE);
    // Empty strings are at least two edits away from any non-empty name.
    assert_eq!(suggest(&["", "a"], ""), NONE);
    assert!(!exc::pending());
}

#[test]
fn long_strings_and_large_lists_bail_out() {
    exc::init();
    // 40-byte strings are still compared (distance 2 fits the budget),
    // but 41 bytes exceed MAX_STRING_SIZE after affix trimming.
    let forty = "ab".repeat(20);
    let forty_flipped = "ba".repeat(20);
    assert_eq!(
        matched(suggest(&[forty_flipped.as_str()], &forty)).as_deref(),
        Some(forty_flipped.as_str())
    );
    let forty_one = "ab".repeat(20) + "a";
    let forty_one_flipped = "ba".repeat(20) + "b";
    assert_eq!(suggest(&[forty_one_flipped.as_str()], &forty_one), NONE);

    // A list with MAX_CANDIDATE_ITEMS entries is never scanned.
    let mut candidates = vec![text("ab")];
    candidates.extend((1..750).map(|_| text("zzz")));
    let item = text("a");
    assert_eq!(
        call("_generate_suggestions", &[list(&candidates), item]),
        NONE
    );
    // One fewer entry is scanned, and `"ab"` is within budget of `"a"`.
    candidates.pop();
    assert_eq!(
        matched(call("_generate_suggestions", &[list(&candidates), item])).as_deref(),
        Some("ab")
    );
    assert!(!exc::pending());
}

#[test]
fn argument_errors_match_cpython() {
    exc::init();
    assert_eq!(call("_generate_suggestions", &[text("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "_generate_suggestions expected 2 arguments, got 1"
    );
    exc::clear();

    // `item` is converted before the candidate list is validated.
    let integer = encode_int(7).expect("representable");
    assert_eq!(call("_generate_suggestions", &[text("abc"), integer]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "_generate_suggestions() argument 2 must be str, not int"
    );
    exc::clear();

    assert_eq!(
        call("_generate_suggestions", &[text("abc"), text("abc")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "candidates must be a list");
    exc::clear();

    assert_eq!(
        call(
            "_generate_suggestions",
            &[list(&[text("ok"), integer]), text("ok")]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "all elements in 'candidates' must be strings");
    exc::clear();

    assert_eq!(call("unknown", &[]), NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    assert_eq!(
        message(),
        "module '_suggestions' has no attribute 'unknown'"
    );
    exc::clear();
    assert!(!exc::pending());
}

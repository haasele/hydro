#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(value: &str) -> i64 {
    value::str_from_bytes(value.as_bytes())
}

fn guess(url: &str, strict: bool) -> (Option<String>, Option<String>) {
    let result = call("guess_type", &[text(url), value::bool_value(strict)]);
    let items = value::as_tuple(result).expect("tuple");
    let kind = value::as_str(items[0]).map(str::to_string);
    let encoding = value::as_str(items[1]).map(str::to_string);
    (kind, encoding)
}

fn extensions(kind: &str, strict: bool) -> Vec<String> {
    let result = call(
        "guess_all_extensions",
        &[text(kind), value::bool_value(strict)],
    );
    value::as_list(result)
        .expect("list")
        .iter()
        .map(|item| value::as_str(*item).expect("str").to_string())
        .collect()
}

#[test]
fn guesses_common_types_and_compression() {
    assert_eq!(guess("index.html", true).0.as_deref(), Some("text/html"));
    assert_eq!(
        guess("data.JSON", true).0.as_deref(),
        Some("application/json")
    );
    assert_eq!(
        guess("archive.tar.gz", true),
        (
            Some("application/x-tar".to_string()),
            Some("gzip".to_string())
        )
    );
    assert_eq!(
        guess("archive.tgz", true),
        (
            Some("application/x-tar".to_string()),
            Some("gzip".to_string())
        )
    );
    assert_eq!(guess("notes.unknown", true), (None, None));
    assert_eq!(
        guess("notes.unknown.gz", true),
        (None, Some("gzip".to_string()))
    );
    assert_eq!(guess("file.PNG", true).0.as_deref(), Some("image/png"));
}

#[test]
fn strips_url_query_and_fragment() {
    assert_eq!(
        guess("https://example.com/path/photo.jpeg?x=1#frag", true)
            .0
            .as_deref(),
        Some("image/jpeg")
    );
    // A scheme-less name is a filename: CPython keeps `?`/`#` in the
    // extension, so the lookup misses.
    assert_eq!(guess("photo.png?download=1", true), (None, None));
    assert_eq!(guess("https://example.com", true), (None, None));
}

#[test]
fn strict_and_common_tables_differ() {
    assert_eq!(guess("photo.jpg", true).0.as_deref(), Some("image/jpeg"));
    assert_eq!(guess("photo.jpg", false).0.as_deref(), Some("image/jpeg"));
    assert_eq!(guess("animation.mid", true).0.as_deref(), None);
    assert_eq!(
        guess("animation.mid", false).0.as_deref(),
        Some("audio/midi")
    );
    assert_eq!(extensions("image/jpg", true), Vec::<String>::new());
    assert_eq!(extensions("image/jpg", false), vec![".jpg".to_string()]);
    assert_eq!(
        extensions("image/jpeg", true),
        vec![".jpg".to_string(), ".jpe".to_string(), ".jpeg".to_string()]
    );
}

#[test]
fn guess_extension_returns_first_candidate() {
    let result = call("guess_extension", &[text("text/html")]);
    assert_eq!(value::as_str(result), Some(".html"));
    let missing = call("guess_extension", &[text("application/x-missing")]);
    assert_eq!(missing, NONE);
}

#[test]
fn add_type_round_trip() {
    call(
        "add_type",
        &[text("application/x-hydro-test"), text(".hydrotest")],
    );
    assert_eq!(
        guess("sample.hydrotest", true).0.as_deref(),
        Some("application/x-hydro-test")
    );
    assert_eq!(
        extensions("application/x-hydro-test", true),
        vec![".hydrotest".to_string()]
    );
    call(
        "add_type",
        &[
            text("application/x-hydro-test"),
            text(".hydrotest"),
            value::bool_value(false),
        ],
    );
    // A later strict update replaces the mapping.
    call(
        "add_type",
        &[text("application/x-hydro-test-2"), text(".hydrotest")],
    );
    assert_eq!(
        guess("sample.hydrotest", true).0.as_deref(),
        Some("application/x-hydro-test-2")
    );
}

#[test]
fn constants_share_cached_identity() {
    let first = constant("types_map");
    let second = constant("types_map");
    // CPython keeps one mapping object per module global until `init()`
    // rebinds it, so repeated reads share identity.
    assert_eq!(first, second);
    let entries = value::as_dict(first).expect("dict");
    assert!(entries.iter().any(|(key, item)| {
        value::as_str(*key) == Some(".json") && value::as_str(*item) == Some("application/json")
    }));
    let encodings = value::as_dict(constant("encodings_map")).expect("dict");
    assert!(encodings.iter().any(|(key, item)| {
        value::as_str(*key) == Some(".gz") && value::as_str(*item) == Some("gzip")
    }));
    let suffixes = value::as_dict(constant("suffix_map")).expect("dict");
    assert!(suffixes.iter().any(|(key, item)| {
        value::as_str(*key) == Some(".tgz") && value::as_str(*item) == Some(".tar.gz")
    }));
    let common = value::as_dict(constant("common_types")).expect("dict");
    assert!(common
        .iter()
        .any(|(key, _)| value::as_str(*key) == Some(".apk")));
}

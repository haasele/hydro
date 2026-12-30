#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(raw: &str) -> i64 {
    value::str_alloc(raw.to_string())
}

fn strings(list: i64) -> Vec<String> {
    value::as_list(list)
        .expect("list")
        .iter()
        .map(|item| value::as_str(*item).expect("str").to_string())
        .collect()
}

#[test]
fn dedent_matches_cpython() {
    assert_eq!(dedent("  a\n   b\n\n  c\n"), "a\n b\n\nc\n");
    assert_eq!(dedent("\n\tfoo\n\tbar\n\t\tbaz\n"), "\nfoo\nbar\n\tbaz\n");
    assert_eq!(dedent("  \n\t\n  a\n"), "\n\na\n");
    assert_eq!(dedent("  a\n\tb\n"), "  a\n\tb\n");
    assert_eq!(dedent("a\n b\n  c\n"), "a\n b\n  c\n");
    assert_eq!(dedent(""), "");
    assert_eq!(dedent("   \n\t\n"), "\n\n");
    // A common margin is removed even when later lines are deeper.
    assert_eq!(dedent("  if x:\n    y\n"), "if x:\n  y\n");
}

#[test]
fn indent_default_and_predicate() {
    exc::init();
    assert_eq!(indent_text("a\n\nb\n", "> ", NONE), "> a\n\n> b\n");
    // `dedent` returns its argument unchanged for these lines, so it is
    // truthy for every call and stands in for `lambda line: True`.
    assert_eq!(
        indent_text(
            "a\n\nb\n",
            "> ",
            value::native_function_new("textwrap", "dedent", 1)
        ),
        "> a\n> \n> b\n"
    );
    assert_eq!(indent_text("a\r\nb", "  ", NONE), "  a\r\n  b");
    assert_eq!(indent_text("", "> ", NONE), "");
}

fn indent_text(text: &str, prefix: &str, predicate: i64) -> String {
    let args = [text_value(text), text_value(prefix), predicate];
    let result = indent(&args);
    assert!(!exc::pending());
    value::as_str(result).expect("str").to_string()
}

fn text_value(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

#[test]
fn wrap_and_fill_match_cpython() {
    assert_eq!(wrap("Hello world", 10), ["Hello", "world"]);
    assert_eq!(wrap("  Hello  world  ", 10), ["  Hello", "world"]);
    assert_eq!(wrap("Hello-World foo", 10), ["Hello-", "World foo"]);
    assert_eq!(wrap("look -- here", 6), ["look", "--", "here"]);
    assert_eq!(wrap("look--here", 6), ["look--", "here"]);
    assert_eq!(wrap("aaa-bbb-ccc", 5), ["aaa-", "bbb-", "ccc"]);
    assert_eq!(wrap("a-b c", 3), ["a-b", "c"]);
    assert_eq!(wrap("x-y-z", 5), ["x-y-z"]);
    assert_eq!(wrap("one  two   three", 7), ["one", "two", "three"]);
    assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    assert_eq!(wrap("a  b", 1), ["a", "b"]);
    assert!(wrap("", 10).is_empty());
    assert_eq!(
        fill("Hello world\nsecond line here", 12),
        "Hello world\nsecond line\nhere"
    );
    assert_eq!(fill("\tfoo\n\tbar", 3), "foo\nbar");
}

fn wrap(text: &str, width: i64) -> Vec<String> {
    wrap_lines(
        &[text_value(text), value::encode_int(width).unwrap()],
        "wrap",
    )
    .expect("wrap result")
}

fn fill(text: &str, width: i64) -> String {
    wrap(text, width).join("\n")
}

#[test]
fn shorten_matches_cpython() {
    assert_eq!(shorten_text("Hello world", 20, None), "Hello world");
    assert_eq!(shorten_text("Hello world", 11, None), "Hello world");
    assert_eq!(shorten_text("Hello world", 10, None), "[...]");
    assert_eq!(
        shorten_text("Hello  world!  how are you", 15, None),
        "Hello [...]"
    );
    assert_eq!(
        shorten_text("Hello world this is long", 14, None),
        "Hello [...]"
    );
    assert_eq!(shorten_text("Hello world", 11, Some("...")), "Hello world");
    assert_eq!(shorten_text("abc def", 6, Some("...")), "abc...");
}

fn shorten_text(text: &str, width: i64, placeholder: Option<&str>) -> String {
    let mut args = vec![text_value(text), value::encode_int(width).unwrap()];
    if let Some(placeholder) = placeholder {
        args.push(text_value(placeholder));
    }
    match shorten(&args) {
        Ok(text) if !exc::pending() => text,
        _ => panic!("shorten failed: {:?}", exc::pending_value()),
    }
}

#[test]
fn module_calls_and_errors() {
    exc::init();
    let result = call("dedent", &[text("  a\n  b\n")]);
    assert_eq!(value::as_str(result), Some("a\nb\n"));
    let lines = call(
        "wrap",
        &[text("one two three"), value::encode_int(3).unwrap()],
    );
    assert_eq!(strings(lines), ["one", "two", "thr", "ee"]);
    assert!(!exc::pending());

    assert_eq!(call("wrap", &[text("x"), text("wide")]), NONE);
    assert!(exc::pending());
    exc::clear();

    assert_eq!(
        call("wrap", &[text("x"), value::encode_int(0).unwrap()]),
        NONE
    );
    assert!(exc::pending());
    exc::clear();

    let number = value::encode_int(1).unwrap();
    assert_eq!(call("dedent", &[number]), NONE);
    assert!(exc::pending());
    exc::clear();

    assert_eq!(call("nope", &[]), NONE);
    assert!(exc::pending());
    exc::clear();
}

fn int(number: i64) -> i64 {
    value::encode_int(number).unwrap()
}

fn keyword(name: &str, argument: i64) -> (String, i64) {
    (name.to_string(), argument)
}

#[test]
fn wrap_and_fill_accept_textwrapper_keywords() {
    exc::init();
    let result = call_kw(
        "fill",
        &[text("hello world")],
        &[
            keyword("width", int(20)),
            keyword("initial_indent", text("* ")),
        ],
    );
    assert_eq!(value::as_str(result), Some("* hello world"));
    assert!(!exc::pending());

    let lines = call_kw(
        "wrap",
        &[text("aa bb cc")],
        &[
            keyword("width", int(4)),
            keyword("subsequent_indent", text("..")),
        ],
    );
    assert_eq!(strings(lines), ["aa", "..bb", "..cc"]);

    // Tab expansion is off, but whitespace replacement still turns the
    // tab into a single space.
    let result = call_kw(
        "fill",
        &[text("a\tb")],
        &[
            keyword("width", int(5)),
            keyword("expand_tabs", value::FALSE),
        ],
    );
    assert_eq!(value::as_str(result), Some("a b"));

    let result = call_kw(
        "fill",
        &[text("a\tb")],
        &[
            keyword("width", int(5)),
            keyword("expand_tabs", value::FALSE),
            keyword("replace_whitespace", value::FALSE),
        ],
    );
    assert_eq!(value::as_str(result), Some("a\tb"));

    let lines = call_kw(
        "wrap",
        &[text("aa  bb   cc")],
        &[
            keyword("width", int(4)),
            keyword("drop_whitespace", value::FALSE),
        ],
    );
    assert_eq!(strings(lines), ["aa  ", "bb", "   ", "cc"]);

    let lines = call_kw(
        "wrap",
        &[text("abcdefghij")],
        &[
            keyword("width", int(5)),
            keyword("break_long_words", value::FALSE),
        ],
    );
    assert_eq!(strings(lines), ["abcdefghij"]);

    assert_eq!(wrap("aaa-bbb-ccc", 5), ["aaa-", "bbb-", "ccc"]);
    let lines = call_kw(
        "wrap",
        &[text("aaa-bbb-ccc")],
        &[
            keyword("width", int(5)),
            keyword("break_on_hyphens", value::FALSE),
        ],
    );
    assert_eq!(strings(lines), ["aaa-b", "bb-cc", "c"]);

    let result = call_kw(
        "fill",
        &[text("aa bb cc dd")],
        &[
            keyword("width", int(6)),
            keyword("max_lines", int(1)),
            keyword("placeholder", text("...")),
        ],
    );
    assert_eq!(value::as_str(result), Some("aa..."));

    let lines = call_kw(
        "wrap",
        &[text("One. Two. Three. Four.")],
        &[
            keyword("width", int(12)),
            keyword("fix_sentence_endings", value::TRUE),
        ],
    );
    assert_eq!(strings(lines), ["One.  Two.", "Three.", "Four."]);
    assert!(!exc::pending());
}

#[test]
fn textwrapper_instances_wrap_and_fill() {
    exc::init();
    let wrapper = call(
        "TextWrapper",
        &[int(10), text("> "), text(".."), value::FALSE],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_integer(value::instance_attr(wrapper, "width").expect("width")),
        Some(10)
    );
    assert_eq!(
        value::as_str(value::instance_attr(wrapper, "initial_indent").expect("indent")),
        Some("> ")
    );
    assert_eq!(
        value::instance_attr(wrapper, "expand_tabs").map(value::truthy),
        Some(false)
    );

    let lines = call("_textwrapper_wrap", &[wrapper, text("hello world")]);
    assert_eq!(strings(lines), ["> hello", "..world"]);
    let filled = call("_textwrapper_fill", &[wrapper, text("hello world")]);
    assert_eq!(value::as_str(filled), Some("> hello\n..world"));

    // The class is cached, so repeated construction shares its type.
    assert_eq!(textwrapper_class(), textwrapper_class());
    assert_eq!(
        value::instance_class_value(wrapper),
        Some(textwrapper_class())
    );
    assert!(!exc::pending());
}

#[test]
fn textwrapper_keywords_bind_through_call_kw() {
    exc::init();
    let wrapper = call_kw(
        "TextWrapper",
        &[],
        &[
            keyword("width", int(6)),
            keyword("subsequent_indent", text("- ")),
        ],
    );
    assert!(!exc::pending());
    let filled = call("_textwrapper_fill", &[wrapper, text("a bb cc dd")]);
    assert_eq!(value::as_str(filled), Some("a bb\n- cc\n- dd"));

    assert_eq!(
        call_kw("wrap", &[text("x")], &[keyword("bogus", int(1))]),
        NONE
    );
    assert!(exc::pending());
    exc::clear();
}

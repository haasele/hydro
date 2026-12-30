#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(item: &str) -> i64 {
    value::str_alloc(item.to_string())
}

fn strings(items: &[&str]) -> i64 {
    value::list_new(items.iter().map(|item| text(item)).collect())
}

fn invoke(function: &str, args: &[&str], shortopts: &str, longopts: Option<&[&str]>) -> i64 {
    let mut argv = vec![strings(args), text(shortopts)];
    if let Some(longopts) = longopts {
        argv.push(strings(longopts));
    }
    call(function, &argv)
}

fn getopt(args: &[&str], shortopts: &str) -> i64 {
    invoke("getopt", args, shortopts, None)
}

fn gnu(args: &[&str], shortopts: &str, longopts: &[&str]) -> i64 {
    invoke("gnu_getopt", args, shortopts, Some(longopts))
}

fn pairs(result: i64) -> (Vec<(String, String)>, Vec<String>) {
    let outer = value::as_tuple(result).expect("result tuple");
    assert_eq!(outer.len(), 2);
    let options = value::as_list(outer[0]).expect("options list");
    let rest = value::as_list(outer[1]).expect("remaining list");
    let options = options
        .iter()
        .map(|&entry| {
            let pair = value::as_tuple(entry).expect("option pair");
            assert_eq!(pair.len(), 2);
            (
                value::as_str(pair[0]).expect("option name").to_string(),
                value::as_str(pair[1]).expect("option value").to_string(),
            )
        })
        .collect();
    let rest = rest
        .iter()
        .map(|&item| value::as_str(item).expect("argument").to_string())
        .collect();
    (options, rest)
}

fn check(result: i64, options: &[(&str, &str)], rest: &[&str]) {
    assert!(!exc::pending(), "unexpected exception");
    let (actual, remaining) = pairs(result);
    let expected: Vec<(String, String)> = options
        .iter()
        .map(|&(name, value)| (name.to_string(), value.to_string()))
        .collect();
    assert_eq!(actual, expected);
    let expected: Vec<String> = rest.iter().map(|item| (*item).to_string()).collect();
    assert_eq!(remaining, expected);
}

/// Asserts that `result` raised `GetoptError` and returns `(msg, opt)`.
fn error_message(result: i64) -> (String, String) {
    assert_eq!(result, NONE);
    assert!(exc::pending(), "expected an exception");
    assert_eq!(exc::pending_tag(), exc::EXCEPTION as i64);
    let instance = exc::pending_value();
    assert_eq!(
        value::instance_class_value(instance),
        Some(getopt_error_class())
    );
    let msg = value::instance_attr(instance, "msg")
        .and_then(value::as_str)
        .expect("msg")
        .to_string();
    let opt = value::instance_attr(instance, "opt")
        .and_then(value::as_str)
        .expect("opt")
        .to_string();
    // CPython's `GetoptError.__str__` returns `.msg`, not the args tuple.
    assert_eq!(value::to_string(instance), msg);
    exc::clear();
    (msg, opt)
}

#[test]
fn short_options_require_arguments() {
    exc::init();
    check(getopt(&["-a", "x", "b"], "a:"), &[("-a", "x")], &["b"]);
    check(
        getopt(&["-ab", "v"], "ab:"),
        &[("-a", ""), ("-b", "v")],
        &[],
    );
    // A missing argument is reported as GetoptError.
    let (message, opt) = error_message(getopt(&["-a"], "a:"));
    assert_eq!(message, "option -a requires argument");
    assert_eq!(opt, "a");
    let (message, opt) = error_message(getopt(&["-z"], "a:"));
    assert_eq!(message, "option -z not recognized");
    assert_eq!(opt, "z");
}

#[test]
fn optional_short_arguments_attach_only() {
    exc::init();
    check(getopt(&["-afoo"], "a::"), &[("-a", "foo")], &[]);
    check(getopt(&["-a"], "a::"), &[("-a", "")], &[]);
    // The next token is not consumed for an optional argument.
    check(getopt(&["-a", "foo"], "a::"), &[("-a", "")], &["foo"]);
    check(getopt(&["-a", ""], "a:"), &[("-a", "")], &[]);
}

#[test]
fn long_options_and_prefixes() {
    exc::init();
    check(
        invoke("getopt", &["--foo=1"], "", Some(&["foo="])),
        &[("--foo", "1")],
        &[],
    );
    check(
        invoke("getopt", &["--foo", "x"], "", Some(&["foo="])),
        &[("--foo", "x")],
        &[],
    );
    check(
        invoke("getopt", &["--foo="], "", Some(&["foo="])),
        &[("--foo", "")],
        &[],
    );
    // Unique prefix resolves to the full option name.
    check(
        invoke("getopt", &["--foo", "x"], "", Some(&["foobar="])),
        &[("--foobar", "x")],
        &[],
    );
    check(
        invoke("getopt", &["--bar"], "", Some(&["bar=?", "baz"])),
        &[("--bar", "")],
        &[],
    );
    check(
        invoke("getopt", &["--flag"], "", Some(&["flag"])),
        &[("--flag", "")],
        &[],
    );
}

#[test]
fn long_option_errors() {
    exc::init();
    let (message, opt) = error_message(invoke("getopt", &["--zzz"], "", Some(&["foo"])));
    assert_eq!(message, "option --zzz not recognized");
    assert_eq!(opt, "zzz");

    let (message, opt) = error_message(invoke("getopt", &["--foo"], "", Some(&["foo="])));
    assert_eq!(message, "option --foo requires argument");
    assert_eq!(opt, "foo");

    let (message, opt) = error_message(invoke("getopt", &["--flag=1"], "", Some(&["flag"])));
    assert_eq!(message, "option --flag must not have an argument");
    assert_eq!(opt, "flag");

    let (message, opt) = error_message(invoke("getopt", &["--f"], "", Some(&["foo", "fob"])));
    assert_eq!(
        message,
        "option --f not a unique prefix; possible options: foo, fob"
    );
    assert_eq!(opt, "f");
}

#[test]
fn terminator_and_non_option_stops() {
    exc::init();
    check(getopt(&["-a", "--", "-b"], "a"), &[("-a", "")], &["-b"]);
    check(getopt(&["x", "-a"], "a"), &[], &["x", "-a"]);
    check(getopt(&["-", "-a"], "a"), &[], &["-", "-a"]);
    // Short clusters still split flags.
    check(getopt(&["-ab"], "ab"), &[("-a", ""), ("-b", "")], &[]);
}

#[test]
fn gnu_permutation_and_in_order_groups() {
    exc::init();
    check(
        gnu(&["-a", "x", "y", "--b"], "a:", &["b"]),
        &[("-a", "x"), ("--b", "")],
        &["y"],
    );
    check(gnu(&["x", "-a", "y"], "a:", &[]), &[("-a", "y")], &["x"]);
    // `+` disables permutation: everything from the first operand on is
    // left untouched.
    check(
        gnu(&["-a", "x", "y", "--b"], "+a:", &["b"]),
        &[("-a", "x")],
        &["y", "--b"],
    );

    // `-` keeps options and operands in their original order.
    let result = gnu(&["-a", "x", "y", "--b"], "-a:", &["b"]);
    assert!(!exc::pending());
    let outer = value::as_tuple(result).expect("tuple");
    let entries = value::as_list(outer[0]).expect("options");
    assert_eq!(entries.len(), 3);
    let first = value::as_tuple(entries[0]).expect("pair");
    assert_eq!(value::as_str(first[0]), Some("-a"));
    assert_eq!(value::as_str(first[1]), Some("x"));
    let group = value::as_tuple(entries[1]).expect("group");
    assert_eq!(group[0], NONE);
    let items = value::as_list(group[1]).expect("group list");
    assert_eq!(value::as_str(items[0]), Some("y"));
    let last = value::as_tuple(entries[2]).expect("pair");
    assert_eq!(value::as_str(last[0]), Some("--b"));
    assert_eq!(value::as_str(last[1]), Some(""));
    assert_eq!(value::as_list(outer[1]).map(|items| items.len()), Some(0));
}

#[test]
fn getopt_error_class_has_cpython_defaults_and_alias() {
    exc::init();
    let class = constant("GetoptError");
    assert!(!exc::pending());
    assert_eq!(constant("error"), class);
    assert_eq!(value::class_display_name(class), Some("GetoptError"));
    let namespace = value::class_namespace(class);
    let msg = namespace
        .iter()
        .find(|(name, _)| name.as_str() == "msg")
        .and_then(|(_, item)| value::as_str(*item))
        .expect("class-level msg");
    let opt = namespace
        .iter()
        .find(|(name, _)| name.as_str() == "opt")
        .and_then(|(_, item)| value::as_str(*item))
        .expect("class-level opt");
    assert_eq!(msg, "");
    assert_eq!(opt, "");
}

#[test]
fn type_errors_do_not_panic() {
    exc::init();
    assert_eq!(call("getopt", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(call("getopt", &[text("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    // `args` must be a sequence of strings.
    assert_eq!(
        call("getopt", &[value::encode_int(1).expect("int"), text("a")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(
        call(
            "getopt",
            &[strings(&["-a"]), value::encode_int(1).expect("int")]
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    assert_eq!(call("unknown", &[]), NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

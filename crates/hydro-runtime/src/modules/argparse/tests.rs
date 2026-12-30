#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[test]
fn dest_prefers_the_long_flag() {
    assert_eq!(
        dest_for(&["-n".to_string(), "--num".to_string()], "-"),
        "num"
    );
    assert_eq!(dest_for(&["-x".to_string()], "-"), "x");
    assert_eq!(dest_for(&["--dry-run".to_string()], "-"), "dry_run");
}

#[test]
fn negative_numbers_are_positional_unless_an_option_uses_them() {
    let mut state = ArgParserState::new(Some("demo".to_string()), None);
    state.options.push(ArgSpec {
        flags: vec!["--n".to_string()],
        negative_flags: Vec::new(),
        dest: "n".to_string(),
        positional: false,
        action: ActionKind::Store,
        type_fn: NONE,
        default: NONE,
        const_value: NONE,
        required: false,
        help: String::new(),
        nargs: Nargs::Single,
        choices: None,
        metavar: None,
        metavar_parts: None,
        group: 0,
        deprecated: false,
        version: String::new(),
        action_obj: NONE,
        custom_action: NONE,
    });
    let parser = value::arg_parser_new(state);
    let view = view(parser).expect("view");
    assert!(negative_number_allowed(&view));
    assert!(!note_option_like("-5", &view));
    assert!(note_option_like("--n", &view));
}

#[test]
fn argument_parser_accepts_omitted_usage() {
    exc::init();
    // `usage` is optional and defaults to None; the usage line is derived
    // from `prog` and the `-h` action.
    let parser = new_parser(&[text_value("demo")]);
    assert!(!exc::pending());
    let state = parser_ref(parser).expect("parser");
    assert!(state.usage.is_none());
    assert_eq!(state.prog.as_deref(), Some("demo"));
    assert!(state.add_help);
    assert!(state.allow_abbrev);
    assert!(state.exit_on_error);
    assert!(state.color);
    assert_eq!(state.prefix_chars, "-");
    assert_eq!(state.conflict_handler, "error");
    assert_eq!(format_usage(parser), "usage: demo [-h]\n");

    // No arguments at all is equally valid.
    let parser = new_parser(&[]);
    assert!(!exc::pending());
    let state = parser_ref(parser).expect("parser");
    assert!(state.usage.is_none());
    assert!(state.prog.is_some());
}

#[test]
fn argument_parser_accepts_every_documented_keyword() {
    exc::init();
    let mut slots = vec![NONE; 15];
    slots[0] = text_value("demo");
    slots[1] = text_value("%(prog)s [opts]");
    slots[2] = text_value("description");
    slots[3] = text_value("epilog");
    slots[5] = NONE; // formatter_class
    slots[6] = text_value("-+");
    slots[7] = text_value("@");
    slots[8] = NONE; // argument_default
    slots[9] = text_value("resolve");
    slots[10] = value::FALSE; // add_help
    slots[11] = value::FALSE; // allow_abbrev
    slots[12] = value::FALSE; // exit_on_error
    slots[13] = value::FALSE; // suggest_on_error
    slots[14] = value::FALSE; // color
    let parser = new_parser(&slots);
    assert!(!exc::pending());
    let state = parser_ref(parser).expect("parser");
    assert_eq!(state.usage.as_deref(), Some("%(prog)s [opts]"));
    assert_eq!(state.description.as_deref(), Some("description"));
    assert_eq!(state.epilog.as_deref(), Some("epilog"));
    assert_eq!(state.prefix_chars, "-+");
    assert_eq!(state.fromfile_prefix_chars.as_deref(), Some("@"));
    assert_eq!(state.conflict_handler, "resolve");
    assert!(!state.add_help);
    assert!(!state.allow_abbrev);
    assert!(!state.exit_on_error);
    assert!(!state.color);
    assert_eq!(format_usage(parser), "usage: demo [opts]\n");
    // With add_help disabled the help section is absent.
    assert!(!format_help(parser).contains("-h, --help"));
    // The parsed attributes mirror the constructor values.
    assert_eq!(
        value::as_str(parser_attr(parser, "usage").expect("usage")),
        Some("%(prog)s [opts]")
    );
}

#[test]
fn argument_error_renders_the_message_without_a_tuple() {
    exc::init();
    // `ArgumentError(None, 'boom')`: no argument name, so `str()` is exactly
    // the message (CPython's `ArgumentError.__str__`).
    let instance = make_argument_error(
        argument_error_class(),
        NONE,
        text_value("boom"),
    );
    assert!(!exc::pending());
    assert_eq!(value::to_string(instance), "boom");
    assert_eq!(
        value::exception_data(instance).expect("payload").msg,
        "boom"
    );
}

#[test]
fn invalid_nargs_reports_the_documented_message() {
    exc::init();
    let _ = nargs_from_value(text_value("a"));
    assert!(exc::pending());
    assert_eq!(value::to_string(exc::pending_value()), "invalid nargs value");
    exc::clear();
}

#[test]
fn every_all_name_resolves() {
    exc::init();
    let list = argparse_all_names();
    let items = value::as_list(list).expect("list");
    for name in ["PARSER", "OPTIONAL", "ZERO_OR_MORE", "ONE_OR_MORE", "FileType"] {
        assert!(items.iter().any(|item| value::as_str(*item) == Some(name)));
        assert!(!exc::pending());
        let _ = constant(name);
        assert!(!exc::pending(), "{name}");
    }
}

#[test]
fn strip_terminator_removes_only_a_marker_inside_the_slice() {
    let marker = text_value("--");
    let tokens = vec![
        text_value("a"),
        marker,
        text_value("b"),
        marker,
        text_value("c"),
    ];
    // The marker inside the slice is removed; later literal `--` tokens stay.
    let applied = strip_terminator(Some(1), 0, &tokens);
    let rendered: Vec<&str> = applied
        .iter()
        .map(|item| value::as_str(*item).unwrap_or(""))
        .collect();
    assert_eq!(rendered, vec!["a", "b", "--", "c"]);
    // A marker outside the slice leaves the values untouched.
    let applied = strip_terminator(Some(3), 1, &tokens[1..3]);
    assert_eq!(applied.len(), 2);
}

#[test]
fn help_format_errors_are_classified_like_percent_expansion() {
    assert!(help_format_error("%(prog)s").is_none());
    assert!(help_format_error("%(default)r").is_none());
    assert_eq!(
        help_format_error("%Y-%m-%d").map(|(tag, _)| tag),
        Some(VALUE_ERROR)
    );
    assert_eq!(
        help_format_error("%(spam)s").map(|(tag, _)| tag),
        Some(exc::KEY_ERROR)
    );
    assert_eq!(
        help_format_error("%(prog)d").map(|(tag, _)| tag),
        Some(TYPE_ERROR)
    );
}

#[test]
fn check_help_chains_the_format_failure_beneath_the_value_error() {
    exc::init();
    assert!(check_help("%(spam)s").is_err());
    assert!(exc::pending());
    let raised = exc::pending_value();
    assert_eq!(value::to_string(raised), "badly formed help string");
    let context = value::exception_data(raised)
        .expect("exception payload")
        .context
        .expect("chained context");
    assert_eq!(value::to_string(context), "'spam'");
    exc::clear();
}

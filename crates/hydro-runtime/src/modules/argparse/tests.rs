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

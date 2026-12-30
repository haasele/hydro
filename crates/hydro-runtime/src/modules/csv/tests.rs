#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn csv_dialect_registry_round_trips() {
    // The built-in dialects always exist.
    let listed = call("csv", "list_dialects", &[]);
    let names: Vec<String> = value::as_list(listed)
        .expect("list_dialects returns a list")
        .iter()
        .filter_map(|item| value::as_str(*item).map(str::to_string))
        .collect();
    for builtin in ["excel", "excel-tab", "unix"] {
        assert!(
            names.iter().any(|name| name.as_str() == builtin),
            "missing built-in dialect {builtin}"
        );
    }

    // Registering with format parameters stores a real dialect.
    let name = string("hydro-dialect-test");
    assert_eq!(
        call_kw(
            "csv",
            "register_dialect",
            &[name],
            &[("delimiter", string(";")), ("skipinitialspace", TRUE)]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_dialect failed: {}", message());
    let dialect = call("csv", "get_dialect", &[name]);
    assert!(!exc::pending(), "get_dialect failed: {}", message());
    assert_eq!(value::as_str(attribute(dialect, "delimiter")), Some(";"));
    assert_eq!(value::as_integer(attribute(dialect, "quoting")), Some(0));
    assert_eq!(attribute(dialect, "skipinitialspace"), TRUE);

    let listed = call("csv", "list_dialects", &[]);
    let names: Vec<String> = value::as_list(listed)
        .expect("list_dialects returns a list")
        .iter()
        .filter_map(|item| value::as_str(*item).map(str::to_string))
        .collect();
    assert!(names
        .iter()
        .any(|registered| registered.as_str() == "hydro-dialect-test"));

    // A registered string base contributes its values; format parameters
    // override them.
    let unix_base = string("unix");
    let custom = string("hydro-unix-test");
    assert_eq!(
        call_kw(
            "csv",
            "register_dialect",
            &[custom, unix_base],
            &[("quoting", int(0))]
        ),
        NONE
    );
    let dialect = call("csv", "get_dialect", &[custom]);
    assert_eq!(
        value::as_str(attribute(dialect, "lineterminator")),
        Some("\n")
    );
    assert_eq!(value::as_integer(attribute(dialect, "quoting")), Some(0));

    // A dialect class contributes every attribute it defines.
    let base = get("csv", "Dialect");
    let class_name = string("hydro-class-dialect");
    let pipe = string("|");
    let all_quoting = int(1);
    let attr_roots = heap::root_values(&[pipe, all_quoting]);
    let derived = value::class_new_full(
        "HydroDialect".to_string(),
        base,
        Vec::new(),
        vec![
            ("delimiter".to_string(), pipe),
            ("quoting".to_string(), all_quoting),
        ],
    );
    let derived_roots = heap::root_values(std::slice::from_ref(&derived));
    assert_eq!(
        call("csv", "register_dialect", &[class_name, derived]),
        NONE
    );
    assert!(!exc::pending(), "class registration failed: {}", message());
    let dialect = call("csv", "get_dialect", &[class_name]);
    assert_eq!(value::as_str(attribute(dialect, "delimiter")), Some("|"));
    assert_eq!(value::as_integer(attribute(dialect, "quoting")), Some(1));
    // Attributes the class leaves undefined fall back to `excel`.
    assert_eq!(
        value::as_str(attribute(dialect, "lineterminator")),
        Some("\r\n")
    );
    heap::release_roots(derived_roots);
    heap::release_roots(attr_roots);

    // Unregister removes the entry; an unknown name raises csv.Error.
    for registered in [name, custom, class_name] {
        assert_eq!(call("csv", "unregister_dialect", &[registered]), NONE);
    }
    assert!(!exc::pending());
    assert_eq!(call("csv", "get_dialect", &[name]), NONE);
    assert!(exc::pending());
    assert_eq!(message(), "unknown dialect");
    exc::clear();
    assert_eq!(call("csv", "unregister_dialect", &[name]), NONE);
    assert!(exc::pending());
    assert_eq!(message(), "unknown dialect");
    exc::clear();
}

#[test]
fn csv_field_size_limit_round_trips() {
    let current = as_int(call("csv", "field_size_limit", &[]));
    assert_eq!(current, 131_072);
    let previous = call("csv", "field_size_limit", &[int(4096)]);
    assert!(!exc::pending());
    assert_eq!(as_int(previous), 131_072);
    assert_eq!(as_int(call("csv", "field_size_limit", &[])), 4096);
    assert_eq!(
        as_int(call("csv", "field_size_limit", &[int(current)])),
        4096
    );
}

#[test]
fn csv_sniffer_detects_a_delimiter() {
    let sniffer = call_value(get("csv", "Sniffer"), &[]);
    assert!(!exc::pending(), "Sniffer() failed: {}", message());
    let sample = string("a;b;c\n1;2;3\n");
    let dialect = method(sniffer, "sniff", &[sample]);
    assert!(!exc::pending(), "sniff failed: {}", message());
    assert_eq!(value::as_str(attribute(dialect, "delimiter")), Some(";"));
    // No candidate occurs: a real csv.Error.
    let sample = string("abc\n");
    assert_eq!(method(sniffer, "sniff", &[sample]), NONE);
    assert!(exc::pending());
    assert_eq!(message(), "Could not determine delimiter");
    exc::clear();
}

#[test]
fn csv_dialect_parser_supports_delimiter_escape_and_space() {
    let mut dialect = CsvDialect::excel();
    dialect.delimiter = ';';
    dialect.skipinitialspace = true;
    dialect.escapechar = Some('\\');
    dialect.quoting = 3; // QUOTE_NONE
    assert_eq!(
        csv_parse_rows("a; b;c\\;d\n", &dialect),
        Ok(vec![vec![
            "a".to_string(),
            "b".to_string(),
            "c;d".to_string(),
        ]])
    );

    // Quoted fields keep embedded delimiters and newlines.
    let mut quoted = CsvDialect::excel();
    quoted.delimiter = ';';
    assert_eq!(
        csv_parse_rows("\"a;b\";\"c\nd\"\n", &quoted),
        Ok(vec![vec!["a;b".to_string(), "c\nd".to_string()]])
    );

    // An unbalanced quote is a parse error (reported as `csv.Error` by
    // the reader entry point).
    assert!(csv_parse_rows("\"a", &quoted).is_err());
}

#[test]
fn csv_reader_honours_dialect_keywords() {
    let dir = temp_root("csv-dialect-reader");
    let separated = dir.join("separated.csv");
    std::fs::write(&separated, "a;b\n1;2\n").expect("write csv fixture");
    let path = string(separated.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[path, string("r")]);
    assert!(!exc::pending(), "open failed: {}", message());
    let reader = call_kw("csv", "reader", &[file], &[("delimiter", string(";"))]);
    assert!(!exc::pending(), "reader failed: {}", message());
    let row = crate::csv::reader_item(reader).expect("first record");
    let fields = value::as_list(row).expect("reader row is a list");
    assert_eq!(value::as_str(fields[0]), Some("a"));
    assert_eq!(value::as_str(fields[1]), Some("b"));

    // A dialect class is accepted: the class attributes seed the parser.
    let piped = dir.join("piped.csv");
    std::fs::write(&piped, "x|y\n").expect("write piped fixture");
    let piped_path = string(piped.to_str().expect("UTF-8 temp path"));
    let pipe = string("|");
    let attr_roots = heap::root_values(std::slice::from_ref(&pipe));
    let derived = value::class_new_full(
        "PipeDialect".to_string(),
        get("csv", "Dialect"),
        Vec::new(),
        vec![("delimiter".to_string(), pipe)],
    );
    let derived_roots = heap::root_values(std::slice::from_ref(&derived));
    let file = call("io", "open", &[piped_path, string("r")]);
    let reader = call_kw("csv", "reader", &[file], &[("dialect", derived)]);
    assert!(!exc::pending(), "class dialect failed: {}", message());
    let row = crate::csv::reader_item(reader).expect("first record");
    let fields = value::as_list(row).expect("reader row is a list");
    assert_eq!(value::as_str(fields[0]), Some("x"));
    assert_eq!(value::as_str(fields[1]), Some("y"));
    heap::release_roots(derived_roots);
    heap::release_roots(attr_roots);
}

#[test]
fn csv_writer_honours_the_lineterminator_keyword() {
    let dir = temp_root("csv-writer-lineterminator");
    let path = dir.join("out.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    assert!(!exc::pending(), "open failed: {}", message());
    let writer = call_kw(
        "csv",
        "writer",
        &[file],
        &[("lineterminator", string("\n"))],
    );
    assert!(!exc::pending(), "writer failed: {}", message());
    // The writer exposes the dialect it resolved.
    let dialect = attribute(writer, "dialect");
    assert_eq!(
        value::as_str(attribute(dialect, "lineterminator")),
        Some("\n")
    );
    assert_eq!(value::as_str(attribute(dialect, "delimiter")), Some(","));

    let row = value::list_new(vec![string("a"), int(1)]);
    assert_eq!(method(writer, "writerow", &[row]), NONE);
    assert!(!exc::pending(), "writerow failed: {}", message());
    // A one-field empty record stays quoted, so it is not read back as a
    // blank line.
    assert_eq!(
        method(writer, "writerow", &[value::list_new(vec![NONE])]),
        NONE
    );
    assert!(!exc::pending(), "writerow failed: {}", message());
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read csv fixture"),
        "a,1\n\"\"\n"
    );
}

#[test]
fn csv_writer_applies_dialects_and_quoting_modes() {
    let dir = temp_root("csv-writer-dialect");
    let path = dir.join("dialect.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    // `quoting=QUOTE_ALL` quotes every field; `dialect='unix'` also switches
    // the record terminator to "\n".
    let writer = call_kw(
        "csv",
        "writer",
        &[file],
        &[("dialect", string("unix")), ("quoting", int(1))],
    );
    assert!(!exc::pending(), "writer failed: {}", message());
    let row = value::list_new(vec![string("a"), int(1)]);
    assert_eq!(method(writer, "writerow", &[row]), NONE);
    assert!(!exc::pending(), "writerow failed: {}", message());
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read csv fixture"),
        "\"a\",\"1\"\n"
    );

    // `QUOTE_NONE` cannot represent a single empty field.
    let path = dir.join("quote-none.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    let writer = call_kw(
        "csv",
        "writer",
        &[file],
        &[("quoting", int(3)), ("escapechar", string("\\"))],
    );
    assert!(!exc::pending(), "writer failed: {}", message());
    assert_eq!(
        method(writer, "writerow", &[value::list_new(vec![string("p,q")])]),
        NONE
    );
    assert!(!exc::pending(), "writerow failed: {}", message());
    assert_eq!(
        method(writer, "writerow", &[value::list_new(vec![string("")])]),
        NONE
    );
    assert!(exc::pending(), "an empty QUOTE_NONE record must raise csv.Error");
    exc::clear();
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read csv fixture"),
        "p\\,q\r\n"
    );
}

#[test]
fn csv_dict_writer_forwards_the_lineterminator_keyword() {
    let dir = temp_root("csv-dictwriter-lineterminator");
    let path = dir.join("dict.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    let fieldnames = value::list_new(vec![string("f1"), string("f2")]);
    let writer = call_kw(
        "csv",
        "DictWriter",
        &[file, fieldnames],
        &[("lineterminator", string("|"))],
    );
    assert!(!exc::pending(), "DictWriter failed: {}", message());
    assert_eq!(method(writer, "writeheader", &[]), NONE);
    assert!(!exc::pending(), "writeheader failed: {}", message());
    let row = value::dict_new(vec![(string("f1"), int(10))]);
    assert_eq!(method(writer, "writerow", &[row]), NONE);
    assert!(!exc::pending(), "writerow failed: {}", message());
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read csv fixture"),
        "f1,f2|10,|"
    );

    // `extrasaction='ignore'` drops keys outside `fieldnames`.
    let path = dir.join("ignore.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    let fieldnames = value::list_new(vec![string("f1")]);
    let writer = call_kw(
        "csv",
        "DictWriter",
        &[file, fieldnames],
        &[("extrasaction", string("IGNORE"))],
    );
    assert!(!exc::pending(), "DictWriter failed: {}", message());
    let row = value::dict_new(vec![(string("f1"), int(1)), (string("f9"), int(9))]);
    assert_eq!(method(writer, "writerow", &[row]), NONE);
    assert!(!exc::pending(), "writerow failed: {}", message());
    method(file, "close", &[]);
    assert_eq!(std::fs::read_to_string(&path).expect("read csv"), "1\r\n");

    // An extrasaction the writer does not know is a ValueError.
    let path = dir.join("bad-extrasaction.csv");
    let target = string(path.to_str().expect("UTF-8 temp path"));
    let file = call("io", "open", &[target, string("w")]);
    let fieldnames = value::list_new(vec![string("f1")]);
    call_kw(
        "csv",
        "DictWriter",
        &[file, fieldnames],
        &[("extrasaction", string("raised"))],
    );
    assert!(exc::pending(), "an unknown extrasaction must raise");
    exc::clear();
    method(file, "close", &[]);
}

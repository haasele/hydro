#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

// Marker native functions that the callback trampoline recognises as test
// recorders. An `Args` vector is not rooted after the handler returns, so
// the recorder stores a printable description instead of the raw values.
fn recorder(name: &'static str) -> i64 {
    value::native_function_new(MODULE, name, usize::MAX)
}

fn events() -> Vec<(String, Vec<String>)> {
    TEST_EVENTS.with(|slot| slot.borrow().clone())
}

fn clear_events() {
    TEST_EVENTS.with(|slot| slot.borrow_mut().clear());
}

fn attach_handler(parser: i64, name: &str, function: i64) {
    value::instance_setattr(parser, name.to_string(), function);
}

fn new_parser(separator: Option<&str>) -> i64 {
    match separator {
        Some(separator) => call(
            "ParserCreate",
            &[NONE, value::str_alloc(separator.to_string())],
        ),
        None => call("ParserCreate", &[]),
    }
}

fn parse(parser: i64, text: &str) -> i64 {
    call(
        "_pyexpat_parse",
        &[
            parser,
            value::str_alloc(text.to_string()),
            value::bool_value(true),
        ],
    )
}

#[test]
fn parses_simple_document_with_handlers() {
    exc::init();
    clear_events();
    let parser = new_parser(None);
    assert!(!exc::pending());
    attach_handler(
        parser,
        "StartElementHandler",
        recorder("_pyexpat_test_start"),
    );
    attach_handler(parser, "EndElementHandler", recorder("_pyexpat_test_end"));
    attach_handler(
        parser,
        "CharacterDataHandler",
        recorder("_pyexpat_test_char"),
    );
    let result = parse(parser, r#"<root a="1">hi<b/></root>"#);
    assert_eq!(value::as_integer(result), Some(1));
    assert!(!exc::pending());
    let recorded = events();
    assert!(recorded.iter().any(|(name, args)| {
        name == "_pyexpat_test_start" && args.first().map(String::as_str) == Some("s:root")
    }));
    let start = recorded
        .iter()
        .find(|(name, _)| name == "_pyexpat_test_start")
        .expect("start element event");
    assert_eq!(start.1[1], "d{s:a=s:1}");
    assert!(recorded
        .iter()
        .any(|(name, args)| name == "_pyexpat_test_char"
            && args.first().map(String::as_str) == Some("s:hi")));
    assert!(recorded
        .iter()
        .any(|(name, args)| name == "_pyexpat_test_end"
            && args.first().map(String::as_str) == Some("s:root")));
}

#[test]
fn expands_namespaced_names() {
    exc::init();
    clear_events();
    let parser = new_parser(Some(" "));
    assert!(!exc::pending());
    attach_handler(
        parser,
        "StartElementHandler",
        recorder("_pyexpat_test_start"),
    );
    let result = parse(parser, r#"<r xmlns:p="urn:x"><p:c/></r>"#);
    assert_eq!(value::as_integer(result), Some(1));
    assert!(!exc::pending());
    let names: Vec<String> = events()
        .into_iter()
        .filter(|(name, _)| name == "_pyexpat_test_start")
        .map(|(_, args)| args[0].clone())
        .collect();
    assert_eq!(names, vec!["s:r", "s:urn:x c"]);
}

#[test]
fn malformed_document_raises_expat_error() {
    exc::init();
    let parser = new_parser(None);
    assert!(!exc::pending());
    let result = parse(parser, "<a><b></a>");
    assert!(exc::pending());
    let error = exc::pending_value();
    let code = value::instance_attr(error, "code")
        .and_then(value::as_integer)
        .expect("error code attribute");
    let line = value::instance_attr(error, "lineno")
        .and_then(value::as_integer)
        .expect("error line attribute");
    assert!(line >= 1);
    let message = call("ErrorString", &[int_value(code)]);
    assert_eq!(value::as_str(message), Some("mismatched tag"));
    assert_eq!(result, NONE);
    exc::clear();
}

#[test]
fn parse_file_reads_from_a_binary_stream() {
    exc::init();
    clear_events();
    let parser = new_parser(None);
    attach_handler(
        parser,
        "CharacterDataHandler",
        recorder("_pyexpat_test_char"),
    );
    let payload = value::bytes_new(b"<doc>x</doc>".to_vec());
    let stream = crate::modules::call_native("io", "BytesIO", 1, [payload].as_ptr());
    assert!(!exc::pending());
    let result = call("_pyexpat_parse_file", &[parser, stream]);
    assert_eq!(value::as_integer(result), Some(1));
    assert!(!exc::pending());
    assert!(events().iter().any(|(name, args)| {
        name == "_pyexpat_test_char" && args.first().map(String::as_str) == Some("s:x")
    }));
}

#[test]
fn errors_object_maps_messages_to_codes() {
    exc::init();
    let errors = constant("errors");
    let codes = methods::getattr(errors, b"codes".as_ptr(), 5);
    assert!(!exc::pending());
    let tag_mismatch = constant("XML_ERROR_TAG_MISMATCH");
    let expected = value::as_str(tag_mismatch).expect("message string");
    let found = value::as_dict(codes)
        .expect("codes dict")
        .iter()
        .find(|(key, _)| value::as_str(*key) == Some(expected))
        .map(|(_, code)| *code);
    assert_eq!(found.and_then(value::as_integer), Some(7));
}

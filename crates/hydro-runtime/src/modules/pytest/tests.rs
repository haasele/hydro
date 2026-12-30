#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::exc::NOT_IMPLEMENTED_ERROR;

#[test]
fn main_reports_that_no_session_exists() {
    exc::init();
    assert_eq!(call("main", &[]), NONE);
    assert_eq!(exc::pending_tag(), NOT_IMPLEMENTED_ERROR as i64);
    let (tag, message) = pending_text();
    assert_eq!(tag, NOT_IMPLEMENTED_ERROR);
    assert!(message.contains("pytest.main()"), "{message}");
    assert!(message.contains("no arguments"), "{message}");
    assert!(message.contains("external Hydro test runner"), "{message}");
    exc::clear();
}

#[test]
fn main_reports_how_many_arguments_were_supplied() {
    exc::init();
    assert_eq!(call("main", &[NONE, NONE]), NONE);
    let (_, message) = pending_text();
    assert!(message.contains("2 argument(s)"), "{message}");
    exc::clear();
}

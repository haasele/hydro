use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn faulthandler_tracks_the_enabled_state() {
    exc::init();
    assert_eq!(call("faulthandler", "is_enabled", &[]), FALSE);
    assert_eq!(call("faulthandler", "enable", &[]), NONE);
    assert!(!exc::pending());
    assert_eq!(call("faulthandler", "is_enabled", &[]), TRUE);
    // `enable(file=..., all_threads=...)` binds CPython's keyword names.
    assert_eq!(call("faulthandler", "disable", &[]), NONE);
    assert_eq!(
        call_kw(
            "faulthandler",
            "enable",
            &[],
            &[("file", NONE), ("all_threads", TRUE)]
        ),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(call("faulthandler", "is_enabled", &[]), TRUE);
    assert_eq!(call("faulthandler", "disable", &[]), NONE);
    assert_eq!(call("faulthandler", "is_enabled", &[]), FALSE);
}

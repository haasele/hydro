#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{encode_int, str_alloc, NONE};

fn int(n: i64) -> i64 {
    encode_int(n).expect("small integer")
}

fn text(item: &str) -> i64 {
    str_alloc(item.to_string())
}

fn field(entry: i64, name: &str) -> i64 {
    value::instance_attr(entry, name).unwrap_or(NONE)
}

fn message() -> String {
    value::to_string(exc::pending_value())
}

#[test]
fn current_group_resolves_by_gid_and_name() {
    exc::init();
    // SAFETY: `getgid` has no preconditions.
    let gid = unsafe { libc::getgid() };
    let entry = call("getgrgid", &[int(i64::from(gid))]);
    if entry == NONE {
        // The group database is unavailable in this environment.
        exc::init();
        return;
    }
    assert!(!exc::pending(), "getgrgid failed: {}", message());
    assert_ne!(entry, NONE);
    assert_eq!(field(entry, "gr_gid"), int(i64::from(gid)));
    assert!(value::as_list(field(entry, "gr_mem")).is_some());

    let name = value::to_string(field(entry, "gr_name"));
    assert!(!name.is_empty());
    let by_name = call("getgrnam", &[text(&name)]);
    if by_name == NONE {
        exc::init();
        return;
    }
    assert!(!exc::pending(), "getgrnam failed: {}", message());
    assert_eq!(field(by_name, "gr_gid"), int(i64::from(gid)));
    assert!(!exc::pending());
}

#[test]
fn getgrall_returns_entries_with_every_field() {
    exc::init();
    let all = call("getgrall", &[]);
    assert!(!exc::pending(), "getgrall failed: {}", message());
    let entries = value::as_list(all).expect("list of entries");
    if entries.is_empty() {
        // No group database in this environment.
        return;
    }
    for entry in entries {
        assert_ne!(field(*entry, "gr_name"), NONE);
        assert_ne!(field(*entry, "gr_gid"), NONE);
        assert!(value::as_list(field(*entry, "gr_mem")).is_some());
        // Struct sequence protocol: length, indexing and payload equality.
        assert_eq!(crate::core::builtins::len(*entry), int(4));
        assert_eq!(
            crate::core::container::subscript(*entry, int(0)),
            field(*entry, "gr_name")
        );
        assert_eq!(
            crate::core::container::subscript(*entry, int(2)),
            field(*entry, "gr_gid")
        );
        assert!(crate::core::container::equals(
            *entry,
            value::tuple_new(vec![
                field(*entry, "gr_name"),
                field(*entry, "gr_passwd"),
                field(*entry, "gr_gid"),
                field(*entry, "gr_mem"),
            ])
        ));
    }
    assert!(!exc::pending());
}

#[test]
fn missing_group_raises_key_error() {
    exc::init();
    assert_eq!(call("getgrnam", &[text("hydro-no-such-group-7f3a")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
    assert!(
        message().contains("getgrnam(): name not found"),
        "{}",
        message()
    );
    exc::init();

    let entry = call("getgrgid", &[int(4_000_000)]);
    if entry == NONE {
        assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
        assert!(
            message().contains("getgrgid(): gid not found"),
            "{}",
            message()
        );
        exc::init();
    }
}

#[test]
fn argument_validation_raises_type_errors() {
    exc::init();
    assert_eq!(call("getgrnam", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getgrnam", &[int(0)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getgrnam", &[text("root"), text("root")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getgrgid", &[text("0")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getgrgid", &[int(1 << 40)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(OVERFLOW_ERROR));
    exc::init();

    assert_eq!(call("getgrall", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("nope", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();

    assert_eq!(constant("gr_name"), None);
    assert!(!exc::pending());
}

#[test]
fn struct_group_validates_and_builds_the_record() {
    exc::init();
    let members = value::list_new(vec![text("a"), text("b")]);
    let sequence = value::tuple_new(vec![text("hydro"), text("x"), int(4242), members]);
    let entry = call("struct_group", &[sequence]);
    assert!(!exc::pending(), "struct_group failed: {}", message());
    assert_eq!(value::to_string(field(entry, "gr_name")), "hydro");
    assert_eq!(field(entry, "gr_gid"), int(4242));
    let stored = value::as_list(field(entry, "gr_mem")).expect("member list");
    assert_eq!(stored.len(), 2);
    assert_eq!(value::to_string(stored[0]), "a");

    assert_eq!(
        call("struct_group", &[value::tuple_new(vec![int(1)])]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("struct_group", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("struct_group", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();
}

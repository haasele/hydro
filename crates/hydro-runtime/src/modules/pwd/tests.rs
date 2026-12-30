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
fn getpwuid_and_getpwnam_agree_on_the_current_user() {
    exc::init();
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    let entry = call("getpwuid", &[int(i64::from(uid))]);
    if entry == NONE {
        // The password database is unavailable in this environment.
        exc::init();
        return;
    }
    assert!(!exc::pending(), "getpwuid failed: {}", message());
    assert_ne!(entry, NONE);

    let name = field(entry, "pw_name");
    let name = value::as_str(name).expect("pw_name is a str").to_string();
    assert!(!name.is_empty());
    assert_eq!(field(entry, "pw_uid"), int(i64::from(uid)));

    let by_name = call("getpwnam", &[text(&name)]);
    if by_name == NONE {
        exc::init();
        return;
    }
    assert!(!exc::pending(), "getpwnam failed: {}", message());
    assert_eq!(field(by_name, "pw_uid"), int(i64::from(uid)));
    assert_eq!(
        value::as_str(field(by_name, "pw_dir")).map(str::to_owned),
        value::as_str(field(entry, "pw_dir")).map(str::to_owned)
    );
    assert!(!exc::pending());
}

#[test]
fn getpwall_returns_entries_with_every_field() {
    exc::init();
    let all = call("getpwall", &[]);
    assert!(!exc::pending(), "getpwall failed: {}", message());
    let entries = value::as_list(all).expect("list of entries");
    if entries.is_empty() {
        // No password database in this environment.
        return;
    }
    for entry in entries {
        for name in PASSWD_FIELDS {
            assert_ne!(field(*entry, name), NONE, "missing {name}");
        }
    }
    assert!(!exc::pending());
}

#[test]
fn missing_account_raises_key_error() {
    exc::init();
    let name = "hydro-no-such-user-7f3a";
    assert_eq!(call("getpwnam", &[text(name)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
    assert!(
        message().contains("getpwnam(): name not found"),
        "{}",
        message()
    );
    exc::init();

    // A uid far above the system range is not in the database; should the
    // account exist after all, the lookup succeeds and there is nothing
    // to assert.
    let entry = call("getpwuid", &[int(4_000_000)]);
    if entry == NONE {
        assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
        assert!(
            message().contains("getpwuid(): uid not found"),
            "{}",
            message()
        );
        exc::init();
    }
}

#[test]
fn argument_validation_raises_type_errors() {
    exc::init();
    assert_eq!(call("getpwnam", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getpwnam", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getpwnam", &[text("root"), text("root")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getpwuid", &[text("0")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // A uid that does not fit `uid_t` is a KeyError, not a panic.
    assert_eq!(call("getpwuid", &[int(1 << 40)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(KEY_ERROR));
    exc::init();

    assert_eq!(call("getpwall", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("getpwuid", &[text("nope")]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("no_such_function", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    exc::init();

    assert_eq!(constant("pw_name"), None);
    assert!(!exc::pending());
}

#[test]
fn struct_passwd_validates_and_builds_the_record() {
    exc::init();
    let sequence = value::tuple_new(vec![
        text("hydro"),
        text("x"),
        int(4242),
        int(4243),
        text("gecos"),
        text("/home/hydro"),
        text("/bin/sh"),
    ]);
    let entry = call("struct_passwd", &[sequence]);
    assert!(!exc::pending(), "struct_passwd failed: {}", message());
    assert_eq!(value::to_string(field(entry, "pw_name")), "hydro");
    assert_eq!(field(entry, "pw_uid"), int(4242));
    assert_eq!(field(entry, "pw_gid"), int(4243));
    assert_eq!(value::to_string(field(entry, "pw_shell")), "/bin/sh");
    // Struct sequence protocol: length, indexing and payload equality.
    assert_eq!(crate::core::builtins::len(entry), int(7));
    assert_eq!(
        crate::core::container::subscript(entry, int(0)),
        field(entry, "pw_name")
    );
    assert_eq!(
        crate::core::container::subscript(entry, int(2)),
        field(entry, "pw_uid")
    );
    assert!(crate::core::container::equals(
        entry,
        value::tuple_new(vec![
            text("hydro"),
            text("x"),
            int(4242),
            int(4243),
            text("gecos"),
            text("/home/hydro"),
            text("/bin/sh"),
        ])
    ));

    assert_eq!(
        call("struct_passwd", &[value::tuple_new(vec![int(1)])]),
        NONE
    );
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("struct_passwd", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    assert_eq!(call("struct_passwd", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    exc::init();

    // A list is accepted like a tuple.
    let sequence = value::list_new(vec![
        text("n"),
        text("p"),
        int(1),
        int(2),
        text("g"),
        text("d"),
        text("s"),
    ]);
    let entry = call("struct_passwd", &[sequence]);
    assert!(!exc::pending());
    assert_eq!(value::to_string(field(entry, "pw_name")), "n");
}

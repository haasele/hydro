#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn code(n: i32) -> i64 {
    value::encode_int(i64::from(n)).expect("tagged int")
}

fn pairs(v: i64) -> Vec<(i64, i64)> {
    value::as_dict(v).expect("dict value").to_vec()
}

fn name_of(v: i64) -> Option<&'static str> {
    value::as_str(v)
}

#[test]
fn constants_are_linux_numbers() {
    exc::init();
    assert_eq!(lookup("EDOM"), code(33));
    assert_eq!(lookup("ERANGE"), code(34));
    assert_eq!(lookup("EPERM"), code(1));
    assert_eq!(lookup("ENOENT"), code(2));
    assert_eq!(lookup("EWOULDBLOCK"), code(11));
    assert_eq!(lookup("EXFULL"), code(54));
    assert!(!exc::pending());
}

#[test]
fn socket_constants_match_libc() {
    exc::init();
    #[cfg(unix)]
    {
        assert_eq!(lookup("ECONNRESET"), code(libc::ECONNRESET));
        assert_eq!(lookup("EINPROGRESS"), code(libc::EINPROGRESS));
    }
    assert_eq!(constant_value("ECONNRESET"), Some(code(ECONNRESET_CODE)));
    assert_eq!(constant_value("EINPROGRESS"), Some(code(EINPROGRESS_CODE)));
    assert_eq!(constant_value("NOPE"), None);
    assert!(!exc::pending());
}

#[test]
fn common_names_used_by_the_stdlib_are_defined() {
    exc::init();
    let expected = [
        ("ENOENT", 2),
        ("EINVAL", 22),
        ("EACCES", 13),
        ("EEXIST", 17),
        ("ENOTDIR", 20),
        ("EISDIR", 21),
        ("ENOSPC", 28),
        ("EPIPE", 32),
        ("ESPIPE", 29),
        ("ECONNREFUSED", 111),
        ("ENOTCONN", 107),
        ("ETIMEDOUT", 110),
        ("EAGAIN", 11),
        ("EWOULDBLOCK", 11),
        ("EINTR", 4),
        ("ENOMEM", 12),
        ("EBADF", 9),
        ("EIO", 5),
        ("ENOSYS", 38),
        ("EOPNOTSUPP", 95),
        ("ENOTSUP", 95),
        ("EDOM", 33),
        ("ERANGE", 34),
    ];
    for (name, raw) in expected {
        assert_eq!(lookup(name), code(raw), "{name}");
        assert!(!exc::pending(), "{name} raised");
    }
}

#[test]
fn errorcode_covers_every_constant_with_cpython_alias_names() {
    let codes = pairs(lookup("errorcode"));
    let name_for = |wanted: i64| {
        codes
            .iter()
            .find(|(key, _)| *key == wanted)
            .and_then(|(_, name)| name_of(*name))
    };
    // Shared values keep the name CPython's `_errno` reports.
    assert_eq!(name_for(code(35)), Some("EDEADLOCK"));
    assert_eq!(name_for(code(11)), Some("EAGAIN"));
    assert_eq!(name_for(code(95)), Some("ENOTSUP"));
    assert_eq!(name_for(code(33)), Some("EDOM"));
    assert_eq!(name_for(code(34)), Some("ERANGE"));

    for &(name, raw) in TABLE {
        let constant = code(raw);
        assert!(
            codes.iter().any(|(key, _)| *key == constant),
            "{name} missing from errorcode"
        );
        assert_eq!(lookup(name), constant);
        assert!(!exc::pending(), "{name} raised");
    }
}

#[test]
fn module_dict_is_self_consistent() {
    let module = pairs(lookup("__dict__"));
    assert!(!module
        .iter()
        .any(|(key, _)| name_of(*key) == Some("__dict__")));
    let codes = pairs(lookup("errorcode"));
    let mut uppercase = 0usize;
    for (key, stored) in &module {
        let Some(name) = name_of(*key) else {
            panic!("non-string key in errno.__dict__");
        };
        // `str.isupper()`: at least one cased character, none lowercase.
        // Table names may contain digits (`E2BIG`, `EL3HLT`).
        if !name.chars().any(|ch| ch.is_ascii_uppercase())
            || name.chars().any(|ch| ch.is_ascii_lowercase())
        {
            continue;
        }
        uppercase += 1;
        assert_eq!(*stored, lookup(name), "{name}");
        assert!(
            codes.iter().any(|(value_key, _)| *value_key == *stored),
            "{name} value missing from errorcode"
        );
    }
    // Every table constant (including duplicate values) is present.
    assert_eq!(uppercase, TABLE.len());
    // And `errorcode` itself is exposed.
    assert!(module
        .iter()
        .any(|(key, _)| name_of(*key) == Some("errorcode")));
}

#[test]
fn unknown_attributes_raise_attribute_error() {
    exc::init();
    assert_eq!(lookup("NOPE"), NONE);
    assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "module 'errno' has no attribute 'NOPE'"
    );
}

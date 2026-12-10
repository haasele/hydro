use super::*;

/// `sys.thread_info` must describe the C thread library this binary is
/// linked against, and stay a single cached object across reads.
#[test]
fn thread_info_reports_the_native_thread_library() {
    exc::init();
    let info = thread_info();
    let fields = value::as_namespace(info).expect("namespace value");
    assert_eq!(
        fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["name", "lock", "version"]
    );
    let field = |wanted: &str| {
        fields
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| *value)
            .expect("field")
    };

    #[cfg(windows)]
    {
        assert_eq!(value::as_str(field("name")), Some("nt"));
        assert_eq!(field("lock"), NONE);
    }
    #[cfg(all(unix, not(target_os = "emscripten")))]
    {
        assert_eq!(value::as_str(field("name")), Some("pthread"));
        assert_eq!(value::as_str(field("lock")), Some("mutex+cond"));
    }
    #[cfg(target_os = "emscripten")]
    {
        assert_eq!(value::as_str(field("name")), Some("pthread-stubs"));
        assert_eq!(field("lock"), NONE);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let version = value::as_str(field("version")).expect("glibc pthread version");
        assert!(version.starts_with("NPTL"), "{version}");
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    assert_eq!(field("version"), NONE);

    // CPython builds the struct sequence once per interpreter, so
    // repeated reads share identity.
    assert_eq!(thread_info(), info);
    assert!(!exc::pending());
}

/// `sys.intern` returns one canonical object per distinct text and rejects
/// non-strings with CPython's `TypeError`.
#[test]
fn intern_returns_one_object_per_text() {
    exc::init();
    // A fresh string is its own canonical object, like CPython's in-place
    // interning; a later equal value resolves to it.
    let original = value::str_from_bytes(b"hydro intern");
    let first = intern(&[original]);
    assert_eq!(first, original);
    let second = intern(&[value::str_from_bytes(b"hydro intern")]);
    assert_eq!(first, second, "equal text must intern to one object");
    assert_eq!(value::as_str(first), Some("hydro intern"));

    let other = intern(&[value::str_from_bytes(b"hydro inter")]);
    assert_ne!(first, other);

    let empty = intern(&[value::str_from_bytes(b"")]);
    assert_eq!(empty, intern(&[value::str_from_bytes(b"")]));
    assert!(!exc::pending());

    // Arity and type errors carry CPython's messages.
    assert_eq!(intern(&[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "sys.intern() takes exactly one argument (0 given)"
    );
    exc::clear();
    let number = value::encode_int(1).expect("small int");
    assert_eq!(intern(&[number]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "intern() argument must be str, not int"
    );
    exc::clear();
    assert_eq!(intern(&[first, second]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "sys.intern() takes exactly one argument (2 given)"
    );
    exc::clear();
}

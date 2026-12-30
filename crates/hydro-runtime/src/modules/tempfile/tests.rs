#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(item: &str) -> i64 {
    value::str_alloc(item.to_string())
}

fn name_of(instance: i64) -> String {
    let name = value::instance_attr(instance, "name").expect("name attribute");
    value::as_str(name).expect("name is str").to_string()
}

fn assert_clean(test_result: i64) {
    if exc::pending() {
        let message = value::to_string(exc::pending_value());
        exc::clear();
        panic!("unexpected exception: {message}");
    }
    assert_ne!(test_result, NONE);
}

#[test]
fn gettempdir_returns_an_existing_directory() {
    let result = call("gettempdir", &[]);
    let directory = value::as_str(result).expect("str").to_string();
    assert!(!directory.is_empty());
    assert!(Path::new(&directory).is_dir());
}

#[test]
fn mkdtemp_applies_prefix_and_suffix() {
    let prefix = format!("hydro-prefix-{}-", std::process::id());
    let args = [
        text("-suffix"),
        text(&prefix),
        value::str_alloc(TEMP_DIR.as_str().to_string()),
    ];
    let result = call("mkdtemp", &args);
    assert_clean(result);
    let path = value::as_str(result).expect("str").to_string();
    let file_name = Path::new(&path).file_name().unwrap().to_string_lossy();
    assert!(file_name.starts_with(prefix.as_str()));
    assert!(file_name.ends_with("-suffix"));
    assert!(Path::new(&path).is_dir());
    fs::remove_dir_all(&path).expect("remove test directory");
}

#[test]
fn mkdtemp_uses_defaults_and_unique_names() {
    let first = call("mkdtemp", &[]);
    let second = call("mkdtemp", &[]);
    assert_clean(first);
    assert_clean(second);
    let first = value::as_str(first).unwrap().to_string();
    let second = value::as_str(second).unwrap().to_string();
    assert_ne!(first, second);
    assert!(Path::new(&first).is_dir());
    assert!(Path::new(&second).is_dir());
    fs::remove_dir_all(&first).expect("remove first");
    fs::remove_dir_all(&second).expect("remove second");
}

#[test]
fn mkdtemp_rejects_non_string_arguments() {
    let result = call("mkdtemp", &[value::encode_int(1).expect("small int")]);
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn temporary_directory_context_manager_removes_the_tree() {
    let instance = call("TemporaryDirectory", &[]);
    assert_clean(instance);
    assert!(value::as_instance(instance).is_some());
    let path = name_of(instance);
    assert!(Path::new(&path).is_dir());
    let nested = Path::new(&path).join("nested");
    fs::create_dir(&nested).expect("nested directory");
    fs::write(nested.join("file.txt"), b"payload").expect("nested file");

    let entered = call("_tempdir_enter", &[instance]);
    assert_eq!(value::as_str(entered), Some(path.as_str()));
    let exit_args = [instance, NONE, NONE, NONE];
    assert_eq!(call("_tempdir_exit", &exit_args), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&path).exists());

    // A second cleanup tolerates the missing path.
    assert_eq!(call("_tempdir_cleanup", &[instance]), NONE);
    assert!(!exc::pending());
}

#[test]
fn temporary_directory_accepts_prefix_and_suffix() {
    let prefix = format!("hydro-td-{}-", std::process::id());
    let args = [
        text("-end"),
        text(&prefix),
        value::str_alloc(TEMP_DIR.as_str().to_string()),
    ];
    let instance = call("TemporaryDirectory", &args);
    assert_clean(instance);
    let path = name_of(instance);
    let file_name = Path::new(&path).file_name().unwrap().to_string_lossy();
    assert!(file_name.starts_with(prefix.as_str()));
    assert!(file_name.ends_with("-end"));
    assert_eq!(call("_tempdir_cleanup", &[instance]), NONE);
    assert!(!Path::new(&path).exists());
}

#[test]
fn cleanup_removes_a_directory_that_became_a_file() {
    let instance = call("TemporaryDirectory", &[]);
    assert_clean(instance);
    let path = name_of(instance);
    fs::remove_dir(&path).expect("remove directory");
    fs::write(&path, b"replacement").expect("write file");
    assert_eq!(call("_tempdir_cleanup", &[instance]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&path).exists());
}

/// `TemporaryDirectory.cleanup()` recovers from modes that forbid reading
/// and unlinking (CPython's `_resetperms` retry), and it never changes the
/// mode of the directory that contains the temporary directory.
#[cfg(unix)]
#[test]
fn cleanup_recovers_from_read_only_modes_without_touching_the_parent() {
    use std::os::unix::fs::PermissionsExt;

    exc::init();
    let parent = create_temp_dir("hydro-parent-", "", None).expect("parent directory");
    let parent_mode = fs::metadata(&parent)
        .expect("parent metadata")
        .permissions()
        .mode()
        & 0o777;
    let args = [
        NONE,
        text("hydro-readonly-"),
        value::str_alloc(parent.to_string_lossy().into_owned()),
    ];
    let instance = call("TemporaryDirectory", &args);
    assert_clean(instance);
    let path = PathBuf::from(name_of(instance));
    let nested = path.join("nested");
    fs::create_dir(&nested).expect("nested directory");
    let child = nested.join("file.txt");
    fs::write(&child, b"payload").expect("nested file");

    // Every entry loses a different bit: the file cannot be opened, the
    // nested directory cannot be listed, the root cannot be written.
    fs::set_permissions(&child, fs::Permissions::from_mode(0o000)).expect("chmod file");
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o500)).expect("chmod nested");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).expect("chmod root");

    assert_eq!(call("_tempdir_cleanup", &[instance]), NONE);
    if exc::pending() {
        let message = value::to_string(exc::pending_value());
        exc::clear();
        panic!("cleanup raised: {message}");
    }
    assert!(!path.exists(), "read-only tree is removed");
    assert_eq!(
        fs::metadata(&parent)
            .expect("parent metadata")
            .permissions()
            .mode()
            & 0o777,
        parent_mode,
        "cleanup must not chmod the containing directory"
    );

    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).expect("restore parent");
    fs::remove_dir_all(&parent).expect("remove parent");
}

/// A directory symlink inside the temporary directory is unlinked, never
/// followed, so the link target and its contents survive cleanup.
#[cfg(unix)]
#[test]
fn cleanup_unlinks_directory_symlinks_without_following_them() {
    exc::init();
    let target = create_temp_dir("hydro-link-target-", "", None).expect("target directory");
    let target_file = target.join("payload.txt");
    fs::write(&target_file, b"keep me").expect("target file");

    let instance = call("TemporaryDirectory", &[]);
    assert_clean(instance);
    let path = PathBuf::from(name_of(instance));
    std::os::unix::fs::symlink(&target, path.join("link")).expect("directory symlink");

    assert_eq!(call("_tempdir_cleanup", &[instance]), NONE);
    assert!(!exc::pending());
    assert!(!path.exists());
    assert!(target_file.is_file(), "link target is untouched");

    fs::remove_dir_all(&target).expect("remove target");
}

/// Entering the context of an already-closed wrapper matches
/// `file.__enter__()`: `ValueError`, not a second successful `with`.
#[test]
fn named_temporary_file_context_manager_rejects_a_closed_file() {
    exc::init();
    let instance = named_file("w+b", false, true);
    let name = value::as_str(attribute(instance, "name"))
        .expect("str name")
        .to_string();
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
    assert_eq!(method(instance, "__enter__", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    fs::remove_file(&name).expect("cleanup test file");
}

fn attribute(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name).expect("attribute")
}

fn method(instance: i64, name: &str, args: &[i64]) -> i64 {
    crate::core::methods::call(
        instance,
        name.as_ptr(),
        name.len(),
        args.len(),
        args.as_ptr(),
    )
}

fn named_file(mode: &str, delete: bool, delete_on_close: bool) -> i64 {
    let args = [
        text(mode),
        NONE,
        NONE,
        NONE,
        text("-suffix"),
        text("hydro-named-"),
        value::str_alloc(TEMP_DIR.as_str().to_string()),
        if delete { TRUE } else { FALSE },
        NONE,
        if delete_on_close { TRUE } else { FALSE },
    ];
    let instance = call("NamedTemporaryFile", &args);
    assert_clean(instance);
    instance
}

#[test]
fn named_temporary_file_wraps_a_real_file_and_deletes_on_close() {
    exc::init();
    let instance = named_file("w+b", true, true);
    assert_eq!(
        value::instance_class_name(instance),
        Some("NamedTemporaryFile")
    );
    let file_value = attribute(instance, "file");
    assert!(value::as_file(file_value).is_some(), "real file object");
    let name = value::as_str(attribute(instance, "name"))
        .expect("str name")
        .to_string();
    assert!(Path::new(&name).is_file());
    assert_eq!(value::as_str(attribute(instance, "mode")), Some("w+b"));
    assert_eq!(attribute(instance, "delete"), TRUE);
    assert_eq!(attribute(instance, "delete_on_close"), TRUE);
    assert_eq!(attribute(instance, "encoding"), NONE);
    assert_eq!(attribute(instance, "errors"), NONE);
    assert_eq!(attribute(instance, "newlines"), NONE);

    // The `.file` attribute is the stream itself.
    value::as_file(file_value)
        .expect("file")
        .write_bytes(b"payload")
        .expect("write");
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&name).exists(), "delete_on_close unlinks");
    assert!(value::as_file(file_value).expect("file").closed());
    assert_eq!(
        crate::core::methods::getattr(instance, b"closed".as_ptr(), b"closed".len()),
        TRUE,
        ".closed tracks the wrapper close path"
    );
    // Closing again is a no-op.
    assert_eq!(method(instance, "close", &[]), NONE);
}

#[test]
fn named_temporary_file_delete_on_close_false_unlinks_on_exit() {
    exc::init();
    let instance = named_file("wb", true, false);
    let name = value::as_str(attribute(instance, "name"))
        .expect("str name")
        .to_string();
    value::as_file(attribute(instance, "file"))
        .expect("file")
        .write_bytes(b"x")
        .expect("write");
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
    assert!(Path::new(&name).is_file(), "close keeps the file");
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&name).exists(), "exit unlinks");
}

#[test]
fn named_temporary_file_delete_false_keeps_the_file() {
    exc::init();
    let instance = named_file("w+b", false, true);
    let name = value::as_str(attribute(instance, "name"))
        .expect("str name")
        .to_string();
    assert_eq!(attribute(instance, "delete"), FALSE);
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    assert!(Path::new(&name).is_file(), "delete=False keeps the file");
    fs::remove_file(&name).expect("cleanup test file");
}

#[test]
fn named_temporary_file_text_mode_exposes_text_attributes() {
    exc::init();
    let args = [text("w"), NONE, text("utf-8"), NONE];
    let instance = call("NamedTemporaryFile", &args);
    assert_clean(instance);
    let name = value::as_str(attribute(instance, "name"))
        .expect("str name")
        .to_string();
    assert_eq!(
        value::as_str(attribute(instance, "encoding")),
        Some("utf-8")
    );
    assert_eq!(value::as_str(attribute(instance, "errors")), Some("strict"));
    let written = method(instance, "write", &[text("text")]);
    assert_eq!(value::as_integer(written), Some(4));
    assert!(!exc::pending());
    assert_eq!(
        method(instance, "__enter__", &[]),
        instance,
        "__enter__ returns the wrapper"
    );
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&name).exists());
}

#[test]
fn named_temporary_file_rejects_text_options_in_binary_mode() {
    exc::init();
    // Slots: mode, buffering, encoding, newline, suffix, prefix, dir,
    // delete, errors. `io.open` rejects every text-only option.
    let rejects = |args: &[i64], expected: &str| {
        assert_eq!(call("NamedTemporaryFile", args), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        let message = value::to_string(exc::pending_value());
        exc::clear();
        assert_eq!(message, expected);
    };
    rejects(
        &[text("w+b"), NONE, text("utf-8")],
        "binary mode doesn't take an encoding argument",
    );
    rejects(
        &[text("w+b"), NONE, NONE, text("\n")],
        "binary mode doesn't take a newline argument",
    );
    rejects(
        &[
            text("w+b"),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            TRUE,
            text("strict"),
        ],
        "binary mode doesn't take an errors argument",
    );
}

#[test]
fn unknown_function_reports_attribute_error() {
    assert_eq!(call("named_temporary_file", &[]), NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

#[test]
fn mktemp_returns_a_unique_name_without_creating_it() {
    let first = call("mktemp", &[]);
    let second = call("mktemp", &[]);
    assert_clean(first);
    assert_clean(second);
    let first = value::as_str(first).expect("str").to_string();
    let second = value::as_str(second).expect("str").to_string();
    assert_ne!(first, second);
    assert!(
        !Path::new(&first).exists(),
        "mktemp must not create the file"
    );
    assert!(!Path::new(&second).exists());

    let named = call("mktemp", &[text(".sock"), text("hydro-mktemp-")]);
    assert_clean(named);
    let named = value::as_str(named).expect("str").to_string();
    let file_name = Path::new(&named)
        .file_name()
        .expect("file name")
        .to_string_lossy()
        .into_owned();
    assert!(file_name.starts_with("hydro-mktemp-"));
    assert!(file_name.ends_with(".sock"));
    assert!(!Path::new(&named).exists());
}

#[test]
fn module_file_reports_a_python_source_path() {
    let path = value::as_str(constant("__file__"))
        .expect("str")
        .to_string();
    assert!(path.ends_with("tempfile.py"), "{path}");
}

/// Builds a `_TemporaryFileWrapper` through the real class call path, so
/// construction, `__init__` binding and the property are exercised.
fn wrapper_instance(file: i64, name: &str, delete: bool, delete_on_close: bool) -> i64 {
    let class = temporary_file_wrapper_class();
    let args = [
        file,
        text(name),
        if delete { TRUE } else { FALSE },
        if delete_on_close { TRUE } else { FALSE },
    ];
    let instance = crate::core::builtins::call(class, args.len(), args.as_ptr());
    assert_clean(instance);
    instance
}

fn open_wrapped_file(path: &str, mode: &str) -> i64 {
    let args = [text(path), text(mode), NONE, NONE, NONE, NONE, NONE, NONE];
    let file = crate::modules::io_open(&args);
    assert_clean(file);
    file
}

fn temp_path(prefix: &str) -> String {
    create_temp_file(prefix, ".tmp", None)
        .expect("temporary file")
        .to_string_lossy()
        .into_owned()
}

fn closed_flag(instance: i64) -> i64 {
    crate::core::methods::getattr(instance, b"closed".as_ptr(), 6)
}

#[test]
fn temporary_file_wrapper_deletes_on_close() {
    exc::init();
    let path = temp_path("hydro-wrapper-");
    let file = open_wrapped_file(&path, "w+b");
    let instance = wrapper_instance(file, &path, true, true);
    assert_eq!(
        value::instance_class_name(instance),
        Some("_TemporaryFileWrapper")
    );
    assert_eq!(
        value::as_str(attribute(instance, "name")),
        Some(path.as_str())
    );
    assert_eq!(attribute(instance, "delete"), TRUE);
    assert_eq!(attribute(instance, "delete_on_close"), TRUE);
    // `closed` is a live property over the wrapped file.
    assert_eq!(closed_flag(instance), FALSE);

    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&path).exists(), "close deletes the file");
    assert!(value::as_file(file).expect("file").closed());
    assert_eq!(closed_flag(instance), TRUE);
    // Closing again is a no-op.
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
}

#[test]
fn temporary_file_wrapper_delete_on_close_false_unlinks_on_exit() {
    exc::init();
    let path = temp_path("hydro-wrapper-exit-");
    let file = open_wrapped_file(&path, "w+b");
    let instance = wrapper_instance(file, &path, true, false);
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
    assert!(Path::new(&path).is_file(), "close keeps the file");
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    assert!(!Path::new(&path).exists(), "exit deletes the file");
}

#[test]
fn temporary_file_wrapper_delete_false_keeps_the_file() {
    exc::init();
    let path = temp_path("hydro-wrapper-keep-");
    let file = open_wrapped_file(&path, "w+b");
    let instance = wrapper_instance(file, &path, false, true);
    assert_eq!(attribute(instance, "delete"), FALSE);
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    assert!(Path::new(&path).is_file());
    fs::remove_file(&path).expect("cleanup test file");
}

#[test]
fn temporary_file_wrapper_delegates_attributes_and_methods() {
    exc::init();
    let path = temp_path("hydro-wrapper-delegate-");
    let file = open_wrapped_file(&path, "w");
    let instance = wrapper_instance(file, &path, false, true);

    // `name` is the wrapper's own attribute; `mode` falls through
    // `__getattr__` to the wrapped file and is cached on the instance.
    assert_eq!(
        value::as_str(attribute(instance, "name")),
        Some(path.as_str())
    );
    let mode = crate::core::methods::getattr(instance, b"mode".as_ptr(), 4);
    assert!(!exc::pending());
    assert!(value::as_str(mode).is_some());
    assert!(value::instance_attr(instance, "mode").is_some());

    // Stream methods are bound on the instance for compiled calls.
    let written = method(instance, "write", &[text("payload")]);
    assert_eq!(value::as_integer(written), Some(7));
    assert!(!exc::pending());
    assert_eq!(method(instance, "__exit__", &[NONE, NONE, NONE]), NONE);
    assert!(!exc::pending());
    fs::remove_file(&path).expect("cleanup test file");
}

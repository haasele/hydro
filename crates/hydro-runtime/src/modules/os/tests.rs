//! Tests for the native `os` / `os.path` surface.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::modules::helpers::test_support::*;

    #[test]
    fn os_urandom_returns_requested_entropy_bytes() {
        exc::init();
        assert!(value::as_bytes(call("os", "urandom", &[int(0)]))
            .expect("urandom(0)")
            .is_empty());
        let first = value::as_bytes(call("os", "urandom", &[int(32)]))
            .expect("urandom(32)")
            .to_vec();
        let second = value::as_bytes(call("os", "urandom", &[int(32)]))
            .expect("urandom(32)")
            .to_vec();
        assert!(!exc::pending());
        assert_eq!(first.len(), 32);
        assert_eq!(second.len(), 32);
        assert_ne!(first, second, "two entropy draws must differ");

        exc::init();
        assert_eq!(call("os", "urandom", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "negative argument not allowed");

        exc::init();
        assert_eq!(call("os", "urandom", &[string("4")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn os_environ_lists_the_process_environment() {
        exc::init();
        std::env::set_var("HYDRO_TEST_OS_ENVIRON", "value");
        let environ = get("os", "environ");
        std::env::remove_var("HYDRO_TEST_OS_ENVIRON");
        let entries = value::as_dict(environ).expect("environ dict");
        let mut found = None;
        for (key, item) in entries {
            if value::as_str(*key) == Some("HYDRO_TEST_OS_ENVIRON") {
                found = Some(*item);
                break;
            }
        }
        let stored = found.expect("os.environ must contain HYDRO_TEST_OS_ENVIRON");
        assert_eq!(value::as_str(stored), Some("value"));
        assert!(!exc::pending());
    }

    #[test]
    fn os_putenv_and_unsetenv_update_the_process_environment() {
        exc::init();
        let name = format!("HYDRO_TEST_PUTENV_{}", std::process::id());
        std::env::remove_var(&name);

        assert_eq!(
            call("os", "putenv", &[string(&name), string("value")]),
            NONE
        );
        assert!(!exc::pending());
        assert_eq!(std::env::var(&name).ok().as_deref(), Some("value"));

        // `os.environ` reads the live process environment, so a new read sees
        // the update (CPython's mapping reflects putenv through the C env).
        let environ = get("os", "environ");
        assert_eq!(
            registry_value(environ, &name).map(value::as_str),
            Some(Some("value"))
        );

        // bytes operands are stored as raw bytes on Unix.
        let bytes_name = value::bytes_new(name.as_bytes().to_vec());
        let bytes_value = value::bytes_new(b"bytes-value".to_vec());
        assert_eq!(call("os", "putenv", &[bytes_name, bytes_value]), NONE);
        assert!(!exc::pending());
        assert_eq!(std::env::var(&name).ok().as_deref(), Some("bytes-value"));

        assert_eq!(call("os", "unsetenv", &[string(&name)]), NONE);
        assert!(!exc::pending());
        assert!(std::env::var_os(&name).is_none());

        // Removing an absent name is not an error.
        assert_eq!(call("os", "unsetenv", &[bytes_name]), NONE);
        assert!(!exc::pending());

        exc::init();
        assert_eq!(call("os", "putenv", &[string("A=B"), string("v")]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "illegal environment variable name");

        exc::init();
        assert_eq!(
            call(
                "os",
                "putenv",
                &[string("HYDRO_TEST_NUL"), value::bytes_new(b"v\0x".to_vec())]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "embedded null byte");

        exc::init();
        assert_eq!(call("os", "putenv", &[string(""), string("v")]), NONE);
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);

        exc::init();
        assert_eq!(call("os", "unsetenv", &[string("A=B")]), NONE);
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);

        // bytearray is bytes-like but not accepted by the converters.
        exc::init();
        assert_eq!(
            call(
                "os",
                "putenv",
                &[
                    value::bytearray_new(b"HYDRO_TEST_BYTEARRAY".to_vec()),
                    string("v")
                ]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        exc::init();
        assert_eq!(call("os", "putenv", &[int(1), string("v")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "putenv() argument 1 must be str or bytes, not int"
        );
    }

    #[test]
    fn os_listdir_returns_real_directory_entries() {
        exc::init();
        let root = temp_root("os-listdir");
        make_dir(&root.join("sub"));
        std::fs::write(root.join("alpha.txt"), b"x").expect("write file");
        let path = root.to_string_lossy().into_owned();

        let list = call("os", "listdir", &[string(&path)]);
        assert!(!exc::pending());
        let names: Vec<String> = value::as_list(list)
            .expect("listdir result")
            .iter()
            .filter_map(|entry| value::as_str(*entry).map(str::to_string))
            .collect();
        assert!(
            names.iter().any(|name| name.as_str() == "alpha.txt"),
            "{names:?}"
        );
        assert!(names.iter().any(|name| name.as_str() == "sub"), "{names:?}");
        // Directory streams never contain the special entries.
        assert!(!names
            .iter()
            .any(|name| name.as_str() == "." || name.as_str() == ".."));

        // The default path is the current directory.
        let current = call("os", "listdir", &[]);
        assert!(!exc::pending());
        assert!(value::as_list(current).is_some());
        let explicit_none = call("os", "listdir", &[NONE]);
        assert!(!exc::pending());
        assert!(value::as_list(explicit_none).is_some());

        // `path` may be passed by name, like CPython's wrapper.
        let keyword = call_kw("os", "listdir", &[], &[("path", string(&path))]);
        assert!(!exc::pending());
        let keyword_names = value::as_list(keyword).expect("keyword result");
        assert!(keyword_names
            .iter()
            .any(|entry| value::as_str(*entry) == Some("alpha.txt")));

        // A bytes path yields bytes names, matching CPython.
        let byte_path = value::bytes_new(path.as_bytes().to_vec());
        let byte_list = call("os", "listdir", &[byte_path]);
        assert!(!exc::pending());
        let byte_names = value::as_list(byte_list).expect("bytes result");
        assert!(byte_names
            .iter()
            .all(|entry| value::as_bytes(*entry).is_some()));
        assert!(byte_names
            .iter()
            .any(|entry| value::as_bytes(*entry) == Some(&b"alpha.txt"[..])));

        // A missing directory reports FileNotFoundError with the directory in
        // the message.
        let missing = root.join("does-not-exist");
        exc::init();
        assert_eq!(
            call("os", "listdir", &[string(&missing.to_string_lossy())]),
            NONE
        );
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_NOT_FOUND_ERROR as i64
        );
        let missing_text = missing.to_string_lossy().into_owned();
        assert!(message().contains(missing_text.as_str()), "{}", message());

        exc::init();
        assert_eq!(call("os", "listdir", &[int(0)]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::NOT_IMPLEMENTED_ERROR as i64);

        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn os_scandir_yields_real_dir_entries() {
        exc::init();
        let root = temp_root("os-scandir");
        make_dir(&root.join("sub"));
        std::fs::write(root.join("alpha.txt"), b"alpha").expect("write file");
        let path = root.to_string_lossy().into_owned();

        let iterator = call("os", "scandir", &[string(&path)]);
        assert!(!exc::pending(), "{}", message());
        assert!(value::as_instance(iterator).is_some());
        // The module attribute is a callable value too (the stdlib calls
        // `os.scandir` through its attribute table).
        let scandir = get("os", "scandir");
        assert!(value::as_function(scandir).is_some());
        let by_value = call_value(scandir, &[string(&path)]);
        assert!(!exc::pending(), "{}", message());
        assert!(value::as_instance(by_value).is_some());
        // Context manager: __enter__ is the iterator itself, __exit__ does not
        // suppress an exception.
        assert_eq!(method(iterator, "__enter__", &[]), iterator);
        assert_eq!(method(iterator, "__exit__", &[NONE, NONE, NONE]), FALSE);
        assert_eq!(method(iterator, "close", &[]), NONE);
        assert!(!exc::pending());
        assert_ne!(call("os", "scandir", &[string(".")]), NONE);
        assert!(!exc::pending());

        // Drain through the iterator protocol (`for`/`list` use it).
        exc::init();
        let iterator = call("os", "scandir", &[string(&path)]);
        let mut entries = Vec::new();
        loop {
            let entry = method(iterator, "__next__", &[]);
            if exc::pending() {
                assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
                let _ = exc::clear();
                break;
            }
            entries.push(entry);
        }
        assert_eq!(entries.len(), 2);
        // `Path.iterdir` (pure Python over `os.scandir`) relies on a stable
        // order for reproducible output.
        let ordered: Vec<String> = entries
            .iter()
            .filter_map(|entry| {
                value::instance_attr(*entry, "name")
                    .and_then(value::as_str)
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(ordered, vec!["alpha.txt".to_string(), "sub".to_string()]);
        let by_name = |wanted: &str| {
            entries.iter().copied().find(|entry| {
                value::instance_attr(*entry, "name").and_then(value::as_str) == Some(wanted)
            })
        };
        let alpha = by_name("alpha.txt").expect("file entry");
        let sub = by_name("sub").expect("directory entry");
        let expected_path = root.join("alpha.txt").to_string_lossy().into_owned();
        assert_eq!(
            value::instance_attr(alpha, "path").and_then(value::as_str),
            Some(expected_path.as_str())
        );
        assert_eq!(method(alpha, "is_file", &[]), TRUE);
        assert_eq!(method(alpha, "is_dir", &[]), FALSE);
        assert_eq!(method(alpha, "is_symlink", &[]), FALSE);
        assert_eq!(
            method_kw(alpha, "is_file", &[], &[("follow_symlinks", FALSE)]),
            TRUE
        );
        assert_eq!(method(sub, "is_dir", &[]), TRUE);
        assert_eq!(method(sub, "is_file", &[]), FALSE);
        let metadata = method(alpha, "stat", &[]);
        assert!(!exc::pending(), "{}", message());
        // `DirEntry.stat()` returns an `os.stat_result` struct-sequence
        // instance; its fields are instance attributes.
        let inode = structseq_field(metadata, "st_ino").expect("st_ino");
        assert_eq!(method(alpha, "inode", &[]), inode);
        assert!(method_kw(alpha, "stat", &[], &[("follow_symlinks", FALSE)]).ne(&NONE));
        let fspath = crate::core::methods::getattr(alpha, b"__fspath__".as_ptr(), 10);
        assert!(!exc::pending(), "{}", message());
        let resolved = call_value(fspath, &[]);
        assert_eq!(
            value::as_str(resolved),
            value::instance_attr(alpha, "path").and_then(value::as_str)
        );

        // A missing directory is an OSError with CPython's wording.
        exc::init();
        let missing = root.join("does-not-exist");
        assert_eq!(
            call("os", "scandir", &[string(&missing.to_string_lossy())]),
            NONE
        );
        assert_eq!(exc::pending_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
        let missing_text = missing.to_string_lossy().into_owned();
        assert!(message().contains(missing_text.as_str()));
    }

    #[test]
    fn os_path_common_helpers_match_posixpath() {
        exc::init();
        let sequence = |items: &[&str]| {
            value::list_new(items.iter().map(|item| string(item)).collect::<Vec<_>>())
        };
        assert_eq!(
            value::as_str(call(
                "os.path",
                "commonprefix",
                &[sequence(&["abc", "abd"])]
            )),
            Some("ab")
        );
        assert_eq!(
            value::as_str(call("os.path", "commonprefix", &[sequence(&[])])),
            Some("")
        );
        let raw = call(
            "os.path",
            "commonprefix",
            &[value::list_new(vec![
                value::bytes_new(b"abc".to_vec()),
                value::bytes_new(b"abd".to_vec()),
            ])],
        );
        assert_eq!(value::as_bytes(raw), Some(&b"ab"[..]));

        assert_eq!(
            value::as_str(call(
                "os.path",
                "commonpath",
                &[sequence(&["/usr/lib", "/usr/local"])]
            )),
            Some("/usr")
        );
        assert_eq!(
            value::as_str(call("os.path", "commonpath", &[sequence(&["/a", "/b"])])),
            Some("/")
        );
        assert_eq!(
            value::as_str(call("os.path", "commonpath", &[sequence(&["a", "b"])])),
            Some("")
        );
        assert_eq!(
            value::as_str(call("os.path", "commonpath", &[sequence(&["a/b", "a/c"])])),
            Some("a")
        );
        exc::init();
        assert_eq!(call("os.path", "commonpath", &[sequence(&[])]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();
        assert_eq!(
            call("os.path", "commonpath", &[sequence(&["a", "/b"])]),
            NONE
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);

        assert_eq!(
            value::as_str(call("os.path", "relpath", &[string("a/b"), string("a")])),
            Some("b")
        );
        assert_eq!(
            value::as_str(call("os.path", "relpath", &[string("a/b"), string("a/c")])),
            Some("../b")
        );
        assert_eq!(
            value::as_str(call("os.path", "relpath", &[string("a"), string("b")])),
            Some("../a")
        );
        // The alias spelling shares `os.path`'s dispatch.
        assert_eq!(
            value::as_str(call(
                "posixpath",
                "commonpath",
                &[sequence(&["/usr/lib", "/usr/local"])]
            )),
            Some("/usr")
        );

        let root = temp_root("os-path-lexists");
        let existing = root.join("present");
        std::fs::write(&existing, b"x").expect("write file");
        assert_eq!(
            call("os.path", "lexists", &[string(&existing.to_string_lossy())]),
            TRUE
        );
        assert_eq!(
            call_value(
                get("os.path", "lexists"),
                &[string(&existing.to_string_lossy())]
            ),
            TRUE
        );
        assert_eq!(
            call(
                "os.path",
                "lexists",
                &[string(&root.join("absent").to_string_lossy())]
            ),
            FALSE
        );
        // ALLOW_MISSING is one cached sentinel across every path spelling.
        let sentinel = get("os.path", "ALLOW_MISSING");
        assert_eq!(sentinel, get("posixpath", "ALLOW_MISSING"));
        assert_eq!(sentinel, get("ntpath", "ALLOW_MISSING"));
    }

    #[cfg(unix)]
    #[test]
    fn os_inheritable_round_trips_fd_cloexec() {
        use std::os::fd::AsRawFd;
        exc::init();
        let root = temp_root("os-inheritable");
        let file = std::fs::File::create(root.join("fd.txt")).expect("create file");
        let fd = file.as_raw_fd();
        assert_eq!(
            call("os", "set_inheritable", &[int(i64::from(fd)), TRUE]),
            NONE
        );
        assert_eq!(call("os", "get_inheritable", &[int(i64::from(fd))]), TRUE);
        assert_eq!(
            call("os", "set_inheritable", &[int(i64::from(fd)), FALSE]),
            NONE
        );
        assert_eq!(call("os", "get_inheritable", &[int(i64::from(fd))]), FALSE);
        assert!(!exc::pending());
        exc::init();
        assert_eq!(call("os", "get_inheritable", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    }

    #[test]
    fn os_access_checks_permission_bits() {
        exc::init();
        assert_eq!(as_int(get("os", "F_OK")), 0);
        assert_eq!(as_int(get("os", "X_OK")), 1);
        assert_eq!(as_int(get("os", "W_OK")), 2);
        assert_eq!(as_int(get("os", "R_OK")), 4);

        let executable = std::env::current_exe().expect("current executable");
        let path = string(&executable.to_string_lossy());
        assert_eq!(call("os", "access", &[path, int(0)]), TRUE);
        assert_eq!(call("os", "access", &[path, int(4)]), TRUE);
        // Modes other than the four supported bits report false.
        assert_eq!(call("os", "access", &[path, int(8)]), FALSE);
        assert_eq!(
            call(
                "os",
                "access",
                &[string("/nonexistent/hydro-access-test"), int(0)]
            ),
            FALSE
        );
        assert!(!exc::pending());
    }

    #[test]
    fn os_makedirs_creates_parents_and_honours_exist_ok() {
        exc::init();
        let root = temp_root("makedirs");
        let nested = root.join("a").join("b").join("c");
        let nested_text = nested.to_string_lossy().into_owned();

        // Missing parents are created recursively.
        assert_eq!(call("os", "makedirs", &[string(&nested_text)]), NONE);
        assert!(!exc::pending(), "makedirs raised");
        assert!(nested.is_dir());

        // An existing leaf directory is an error unless `exist_ok` is true.
        assert_eq!(call("os", "makedirs", &[string(&nested_text)]), NONE);
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_EXISTS_ERROR as i64,
            "{}",
            message()
        );
        assert!(message().contains("[Errno 17]"), "{}", message());
        exc::clear();
        assert_eq!(
            call("os", "makedirs", &[string(&nested_text), int(0o700), TRUE]),
            NONE
        );
        assert!(!exc::pending(), "exist_ok rejected an existing directory");

        // `exist_ok` does not tolerate an existing file.
        let file = root.join("leaf.txt");
        std::fs::write(&file, b"data").expect("write leaf file");
        let file_text = file.to_string_lossy().into_owned();
        assert_eq!(
            call("os", "makedirs", &[string(&file_text), int(0o777), TRUE]),
            NONE
        );
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_EXISTS_ERROR as i64,
            "{}",
            message()
        );
        exc::clear();

        // A `pathlib.Path` operand is accepted (the frontend pads the omitted
        // optional slots with `None`, exercised here explicitly).
        let pathlib_target = root.join("pathlib").join("leaf");
        let path_object = call(
            "pathlib",
            "Path",
            &[string(&pathlib_target.to_string_lossy())],
        );
        assert_eq!(call("os", "makedirs", &[path_object, NONE, TRUE]), NONE);
        assert!(!exc::pending(), "Path makedirs raised");
        assert!(pathlib_target.is_dir());

        // A bytes path is accepted and created.
        let byte_root = root.join("bytes").join("dir");
        let byte_path = value::bytes_new(byte_root.to_string_lossy().as_bytes().to_vec());
        assert_eq!(call("os", "makedirs", &[byte_path]), NONE);
        assert!(!exc::pending(), "bytes makedirs raised");
        assert!(byte_root.is_dir());

        // An empty name reports ENOENT instead of succeeding.
        assert_eq!(call("os", "makedirs", &[string("")]), NONE);
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_NOT_FOUND_ERROR as i64,
            "{}",
            message()
        );
        exc::clear();

        // A non-path operand is a TypeError.
        assert_eq!(call("os", "makedirs", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();

        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    /// Filesystem calls resolve `__fspath__` objects, not only the native
    /// `pathlib.Path` payload: the vendored pure-Python `Path` reaches
    /// `os.mkdir`/`os.makedirs`/`os.rename` as a plain instance.
    #[cfg(unix)]
    #[test]
    fn os_mkdir_and_makedirs_accept_fspath_instances() {
        exc::init();
        let root = temp_root("os-mkdir-fspath");
        let single = root.join("single");
        let single_text = single.to_string_lossy().into_owned();
        assert_eq!(
            call("os", "mkdir", &[path_like_instance(string(&single_text))]),
            NONE
        );
        assert!(!exc::pending(), "{}", message());
        assert!(single.is_dir());

        let nested = root.join("a").join("b");
        let nested_text = nested.to_string_lossy().into_owned();
        assert_eq!(
            call("os", "makedirs", &[path_like_instance(string(&nested_text))]),
            NONE
        );
        assert!(!exc::pending(), "{}", message());
        assert!(nested.is_dir());

        let renamed = root.join("renamed");
        let renamed_text = renamed.to_string_lossy().into_owned();
        assert_eq!(
            call(
                "os",
                "rename",
                &[
                    path_like_instance(string(&single_text)),
                    path_like_instance(string(&renamed_text)),
                ],
            ),
            NONE
        );
        assert!(!exc::pending(), "{}", message());
        assert!(renamed.is_dir());

        let stat = call("os", "stat", &[path_like_instance(string(&renamed_text))]);
        assert!(!exc::pending(), "{}", message());
        let mode = as_int(structseq_field(stat, "st_mode").expect("st_mode"));
        assert_eq!(mode & 0o170000, 0o040000, "directory mode");

        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn os_path_normpath_is_lexical_and_preserves_bytes() {
        exc::init();
        for (input, expected) in [
            ("", "."),
            (".", "."),
            ("./", "."),
            ("a//b/./c/", "a/b/c"),
            ("/a/b/../c", "/a/c"),
            ("../a/../..", "../.."),
            ("..", ".."),
            ("/..", "/"),
            ("//a/../b", "//b"),
            ("///a", "/a"),
            ("//", "//"),
            ("/", "/"),
        ] {
            let result = call("os.path", "normpath", &[string(input)]);
            assert!(!exc::pending(), "normpath({input:?}) raised");
            assert_eq!(value::as_str(result), Some(expected), "{input:?}");
        }

        // A bytes operand yields bytes; a path-like operand yields str.
        let bytes = value::bytes_new(b"//a/./b/../c/".to_vec());
        let result = call("os.path", "normpath", &[bytes]);
        assert_eq!(value::as_bytes(result), Some(&b"//a/c"[..]));

        let path = call("pathlib", "Path", &[string("/tmp/./x/../y")]);
        let result = call("os.path", "normpath", &[path]);
        assert_eq!(value::as_str(result), Some("/tmp/y"));

        // Non-path operands raise TypeError.
        assert_eq!(call("os.path", "normpath", &[int(0)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn os_path_splitdrive_has_an_empty_drive_on_posix() {
        exc::init();
        for input in ["", "relative/path", "/absolute/path", "//host/share"] {
            let result = call("os.path", "splitdrive", &[string(input)]);
            assert!(!exc::pending(), "splitdrive({input:?}) raised");
            let parts = value::as_tuple(result).expect("splitdrive tuple");
            assert_eq!(value::as_str(parts[0]), Some(""));
            assert_eq!(value::as_str(parts[1]), Some(input));
        }

        let bytes = value::bytes_new(b"/absolute/path".to_vec());
        let result = call("os.path", "splitdrive", &[bytes]);
        let parts = value::as_tuple(result).expect("splitdrive tuple");
        assert_eq!(value::as_bytes(parts[0]), Some(&b""[..]));
        assert_eq!(value::as_bytes(parts[1]), Some(&b"/absolute/path"[..]));

        assert_eq!(call("os.path", "splitdrive", &[int(0)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn os_path_splitroot_posix_and_windows_spellings() {
        exc::init();
        let split = |module: &str, input: &str| {
            let result = call(module, "splitroot", &[string(input)]);
            assert!(!exc::pending(), "{module}.splitroot({input:?}) raised");
            let parts = value::as_tuple(result).expect("splitroot tuple");
            (
                value::as_str(parts[0]).expect("drive str"),
                value::as_str(parts[1]).expect("root str"),
                value::as_str(parts[2]).expect("tail str"),
            )
        };
        // POSIX: the platform `os.path` flavour.
        assert_eq!(split("os.path", ""), ("", "", ""));
        assert_eq!(split("os.path", "foo"), ("", "", "foo"));
        assert_eq!(split("os.path", "/foo"), ("", "/", "foo"));
        assert_eq!(split("os.path", "///foo"), ("", "/", "//foo"));
        // Exactly two leading slashes stay the root.
        assert_eq!(split("os.path", "//foo"), ("", "//", "foo"));
        assert_eq!(split("posixpath", "//"), ("", "//", ""));
        assert_eq!(split("posixpath", "C:\\foo"), ("", "", "C:\\foo"));

        // Windows grammar, independent of the host: drive letter, UNC share
        // and rooted/relative forms.
        assert_eq!(split("ntpath", ""), ("", "", ""));
        assert_eq!(split("ntpath", "relative"), ("", "", "relative"));
        assert_eq!(split("ntpath", "C:\\foo"), ("C:", "\\", "foo"));
        assert_eq!(split("ntpath", "C:foo"), ("C:", "", "foo"));
        assert_eq!(
            split("ntpath", "\\\\server\\share\\x"),
            ("\\\\server\\share", "\\", "x")
        );
        assert_eq!(
            split("ntpath", "\\\\server\\share"),
            ("\\\\server\\share", "", "")
        );
        assert_eq!(
            split("ntpath", "\\\\?\\UNC\\server\\share\\x"),
            ("\\\\?\\UNC\\server\\share", "\\", "x")
        );
        assert_eq!(split("ntpath", "\\Windows"), ("", "\\", "Windows"));
        // Alt separators are normalized only for the split decision, while
        // the returned slices keep the original spelling.
        assert_eq!(split("ntpath", "C:/foo/bar"), ("C:", "/", "foo/bar"));

        // Bytes operands keep the bytes flavour.
        let result = call(
            "os.path",
            "splitroot",
            &[value::bytes_new(b"//x/y".to_vec())],
        );
        let parts = value::as_tuple(result).expect("splitroot tuple");
        assert_eq!(value::as_bytes(parts[0]), Some(&b""[..]));
        assert_eq!(value::as_bytes(parts[1]), Some(&b"//"[..]));
        assert_eq!(value::as_bytes(parts[2]), Some(&b"x/y"[..]));
        let result = call(
            "ntpath",
            "splitroot",
            &[value::bytes_new(b"C:\\x".to_vec())],
        );
        let parts = value::as_tuple(result).expect("splitroot tuple");
        assert_eq!(value::as_bytes(parts[0]), Some(&b"C:"[..]));
        assert_eq!(value::as_bytes(parts[1]), Some(&b"\\"[..]));
        assert_eq!(value::as_bytes(parts[2]), Some(&b"x"[..]));

        assert_eq!(call("os.path", "splitroot", &[int(0)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[cfg(unix)]
    #[test]
    fn os_chmod_sets_the_requested_mode_bits() {
        use std::os::unix::fs::PermissionsExt;
        exc::init();
        let root = temp_root("os-chmod");
        let file = root.join("mode.txt");
        std::fs::write(&file, b"x").expect("write file");
        let path = string(&file.to_string_lossy());
        assert_eq!(call("os", "chmod", &[path, int(0o640)]), NONE);
        assert!(!exc::pending(), "{}", message());
        let mode = std::fs::metadata(&file)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o640);

        // The function value reaches the same implementation.
        let chmod = get("os", "chmod");
        assert_ne!(chmod, NONE);
        assert_eq!(call_value(chmod, &[path, int(0o600)]), NONE);
        let mode = std::fs::metadata(&file)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        // A non-None dir_fd is unsupported, like `os.stat` (it is
        // keyword-only in CPython, so the keyword form is the real spelling).
        exc::init();
        assert_eq!(
            call_kw("os", "chmod", &[path, int(0o644)], &[("dir_fd", int(1))]),
            NONE
        );
        assert_eq!(exc::pending_tag(), NOT_IMPLEMENTED_ERROR as i64);
        exc::clear();

        // Missing mode is the usual TypeError.
        assert_eq!(call("os", "chmod", &[path]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[cfg(unix)]
    #[test]
    fn os_mknod_creates_a_fifo_and_reports_errno() {
        use std::os::unix::fs::FileTypeExt;
        exc::init();
        let root = temp_root("os-mknod");
        let fifo = root.join("pipe");
        assert_eq!(
            call(
                "os",
                "mknod",
                &[
                    string(&fifo.to_string_lossy()),
                    int(0o600 | libc::S_IFIFO as i64)
                ]
            ),
            NONE
        );
        assert!(!exc::pending(), "{}", message());
        let file_type = std::fs::symlink_metadata(&fifo)
            .expect("metadata")
            .file_type();
        assert!(file_type.is_fifo());

        // Creating over an existing path surfaces the kernel errno as an
        // OSError subclass instead of silently succeeding.
        exc::init();
        assert_eq!(
            call(
                "os",
                "mknod",
                &[
                    string(&fifo.to_string_lossy()),
                    int(0o600 | libc::S_IFIFO as i64)
                ]
            ),
            NONE
        );
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_EXISTS_ERROR as i64
        );
        assert!(message().contains("[Errno 17]"), "{}", message());
        exc::clear();

        // A non-None dir_fd is unsupported (keyword-only in CPython).
        assert_eq!(
            call_kw(
                "os",
                "mknod",
                &[string(&root.join("other").to_string_lossy()), int(0o600)],
                &[("dir_fd", int(1))]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), NOT_IMPLEMENTED_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn os_pardir_is_the_parent_component() {
        exc::init();
        assert_eq!(value::as_str(get("os", "pardir")), Some(".."));
        assert!(stdlib::constant("os", "pardir").is_some());
        assert!(!exc::pending());
    }

    #[test]
    fn os_pathlike_devnull_and_open_flags() {
        exc::init();
        let pathlike = get("os", "PathLike");
        assert_eq!(value::class_display_name(pathlike), Some("PathLike"));
        assert!(value::as_class(pathlike).is_some());
        assert!(stdlib::constant("os", "PathLike").is_some());

        // `pathlib` calls `os.PathLike.register(PurePath)` at import time.
        // Membership is structural (`__fspath__`), so the registration is a
        // no-op, but the classmethod must exist and accept a class.
        let register = attribute(pathlike, "register");
        assert!(!exc::pending());
        let pure = value::class_new("PurePathFixture".to_string(), NONE, Vec::new());
        assert_eq!(call_value(register, &[pure]), pure);
        assert!(!exc::pending());

        let devnull = if cfg!(windows) { "nul" } else { "/dev/null" };
        assert_eq!(value::as_str(get("os", "devnull")), Some(devnull));

        // The flags match the libc constants used by `os.open`.
        assert_eq!(as_int(get("os", "O_RDONLY")), i64::from(libc::O_RDONLY));
        assert_eq!(as_int(get("os", "O_WRONLY")), i64::from(libc::O_WRONLY));
        assert_eq!(as_int(get("os", "O_RDWR")), i64::from(libc::O_RDWR));
        assert_eq!(as_int(get("os", "O_CREAT")), i64::from(libc::O_CREAT));
        assert_eq!(as_int(get("os", "O_TRUNC")), i64::from(libc::O_TRUNC));
        assert_eq!(as_int(get("os", "O_APPEND")), i64::from(libc::O_APPEND));
        assert_eq!(as_int(get("os", "O_CLOEXEC")), i64::from(libc::O_CLOEXEC));
        for name in [
            "O_RDONLY",
            "O_WRONLY",
            "O_RDWR",
            "O_CREAT",
            "O_TRUNC",
            "O_APPEND",
            "O_CLOEXEC",
        ] {
            assert!(stdlib::constant("os", name).is_some(), "{name}");
        }
    }

    #[test]
    fn os_open_dup2_and_terminal_size() {
        exc::init();
        let path = std::env::temp_dir().join(format!("hydro-os-open-{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let path_value = string(&path.to_string_lossy());
        let flags = as_int(get("os", "O_WRONLY"))
            | as_int(get("os", "O_CREAT"))
            | as_int(get("os", "O_TRUNC"));
        let fd = as_int(call("os", "open", &[path_value, int(flags), int(0o600)]));
        assert!(
            fd >= 0,
            "os.open failed: {}",
            if exc::pending() {
                message()
            } else {
                String::new()
            }
        );
        assert!(!exc::pending());

        let payload = b"hydro-os-open";
        // SAFETY: `fd` is a live descriptor and the buffer is valid.
        let written = unsafe {
            libc::write(
                fd as libc::c_int,
                payload.as_ptr() as *const libc::c_void,
                payload.len(),
            )
        };
        assert_eq!(written as usize, payload.len());

        // `dup2(fd, fd)` is the identity case and returns the descriptor.
        assert_eq!(as_int(call("os", "dup2", &[int(fd), int(fd)])), fd);
        assert!(!exc::pending());

        // A regular file is not a terminal, so the ioctl reports `OSError`.
        exc::init();
        assert_eq!(call("os", "get_terminal_size", &[int(fd)]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::OS_ERROR as i64);
        let text = message();
        assert!(text.starts_with("[Errno"), "{text}");
        assert!(text.contains("Inappropriate ioctl"), "{text}");

        exc::init();
        assert_eq!(call("os", "get_terminal_size", &[string("fd")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "get_terminal_size() argument must be an integer, not str"
        );

        // SAFETY: `fd` was opened above and is closed exactly once.
        unsafe { libc::close(fd as libc::c_int) };
        assert_eq!(
            std::fs::read(&path).expect("read back").as_slice(),
            &payload[..]
        );
        let _ = std::fs::remove_file(&path);

        // Opening a missing path and passing non-integer arguments fail.
        exc::init();
        let readonly = as_int(get("os", "O_RDONLY"));
        assert_eq!(
            call(
                "os",
                "open",
                &[string("/nonexistent/hydro-open-test"), int(readonly)]
            ),
            NONE
        );
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_NOT_FOUND_ERROR as i64
        );
        let text = message();
        assert!(text.starts_with("[Errno 2]"), "{text}");
        assert!(text.contains("/nonexistent/hydro-open-test"), "{text}");

        exc::init();
        assert_eq!(call("os", "open", &[int(1), int(0)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(call("os", "open", &[string("x"), string("y")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(
            call("os", "open", &[string("x"), int(0), string("mode")]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        exc::init();
        assert_eq!(call("os", "dup2", &[string("fd"), int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        // An invalid descriptor is rejected by the kernel with `OSError`.
        exc::init();
        assert_eq!(call("os", "dup2", &[int(-1), int(1)]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::OS_ERROR as i64);
    }

    #[test]
    fn os_functions_and_constants() {
        exc::init();
        assert!(as_int(call("os", "getpid", &[])) > 0);
        assert!(as_int(call("os", "getppid", &[])) >= 0);
        assert!(as_int(call("os", "cpu_count", &[])) >= 1);
        assert!(!value::as_str(call("os", "getcwd", &[]))
            .unwrap_or("")
            .is_empty());

        assert_eq!(
            value::as_str(get("os", "name")),
            Some(if cfg!(windows) { "nt" } else { "posix" })
        );
        assert_eq!(
            value::as_str(get("os", "sep")),
            Some(if cfg!(windows) { "\\" } else { "/" })
        );

        assert_eq!(
            call("os", "getenv", &[string("DEFINITELY_NOT_SET_HYD")]),
            NONE
        );
        assert_eq!(
            value::as_str(call(
                "os",
                "getenv",
                &[string("DEFINITELY_NOT_SET_HYD"), string("fallback")]
            )),
            Some("fallback")
        );

        std::env::set_var("HYDRO_TEST_OS_ENV", "value");
        assert_eq!(
            value::as_str(call("os", "getenv", &[string("HYDRO_TEST_OS_ENV")])),
            Some("value")
        );
        std::env::remove_var("HYDRO_TEST_OS_ENV");

        exc::init();
        assert_eq!(call("os", "getenv", &[int(5)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "str expected, not int");

        exc::init();
        assert_eq!(call("os", "getpid", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "os.getpid() takes 0 arguments (1 given)");

        exc::init();
        assert_eq!(get("os", "nope"), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'os' has no attribute 'nope'");
    }

    #[test]
    fn os_waitstatus_to_exitcode_decodes_and_rejects() {
        exc::init();
        // A normal exit status: the signal field is zero.
        assert_eq!(
            as_int(call("os", "waitstatus_to_exitcode", &[int(7 << 8)])),
            7
        );
        // Killed by SIGKILL (9): a negative exit code.
        assert_eq!(as_int(call("os", "waitstatus_to_exitcode", &[int(9)])), -9);
        // A stopped child has no exit code; so has a negative status.
        exc::init();
        assert_eq!(call("os", "waitstatus_to_exitcode", &[int(0x137f)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();
        assert_eq!(call("os", "waitstatus_to_exitcode", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    }

    #[cfg(unix)]
    #[test]
    fn os_sysconf_and_getloadavg() {
        exc::init();
        let page_size = as_int(call("os", "sysconf", &[string("SC_PAGE_SIZE")]));
        assert!(page_size >= 4096, "page size {page_size}");
        assert!(as_int(call("os", "sysconf", &[string("SC_PHYS_PAGES")])) > 0);
        // Integer configuration names are accepted like CPython.
        #[cfg(unix)]
        assert_eq!(
            page_size,
            as_int(call("os", "sysconf", &[int(i64::from(libc::_SC_PAGESIZE))]))
        );

        let averages = call("os", "getloadavg", &[]);
        assert!(!exc::pending());
        let averages = value::as_tuple(averages).expect("tuple");
        assert_eq!(averages.len(), 3);
        for average in averages {
            assert!(value::as_float(*average).is_some());
        }

        exc::init();
        assert_eq!(call("os", "sysconf", &[string("SC_NOT_A_NAME")]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);

        exc::init();
        assert_eq!(call("os", "sysconf", &[value::float_new(1.0)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[cfg(unix)]
    #[test]
    fn os_uname_exposes_the_platform_identity() {
        exc::init();
        let result = call("os", "uname", &[]);
        assert!(
            !exc::pending(),
            "{}",
            value::to_string(exc::pending_value())
        );
        // Attribute access like `os.uname().release`.
        let sysname = value::instance_attr(result, "sysname").expect("sysname");
        assert_eq!(value::as_str(sysname), Some(platform_system()));
        let machine = value::instance_attr(result, "machine").expect("machine");
        assert_eq!(value::as_str(machine), Some(platform_machine()));
        let release = value::instance_attr(result, "release").expect("release");
        assert!(
            !value::as_str(release).unwrap_or_default().is_empty(),
            "uname release must be the real kernel release"
        );
        let _ = value::instance_attr(result, "nodename").expect("nodename");
        let _ = value::instance_attr(result, "version").expect("version");

        // Tuple unpacking, as used by `system, _, _, _, machine = os.uname()`.
        let fields = value::namedtuple_values(result).expect("uname_result fields");
        assert_eq!(fields.len(), 5);
        for (index, name) in ["sysname", "nodename", "release", "version", "machine"]
            .iter()
            .enumerate()
        {
            let attribute = value::instance_attr(result, name).expect(name);
            assert_eq!(fields[index], attribute, "field {name} out of order");
        }

        // Tuple protocol: `len(os.uname())` and `os.uname()[0]`.
        assert_eq!(crate::core::builtins::len(result), int(5));
        assert_eq!(
            value::as_str(container::subscript(result, int(0))),
            Some(platform_system())
        );
        assert_eq!(
            value::as_str(container::subscript(result, int(-1))),
            Some(platform_machine())
        );
        exc::init();
    }

    #[test]
    fn os_stat_reports_real_metadata() {
        exc::init();
        let root = temp_root("stat");
        let path = root.join("data.txt");
        std::fs::write(&path, b"hello").expect("write stat fixture");
        let stat = call("os", "stat", &[string(&path.to_string_lossy())]);
        assert!(!exc::pending());

        assert_eq!(
            as_int(structseq_field(stat, "st_size").expect("st_size")),
            5
        );
        let mode = as_int(structseq_field(stat, "st_mode").expect("st_mode"));
        assert_eq!(mode & 0o170000, 0o100000, "regular file mode");
        assert!(
            as_int(structseq_field(stat, "st_nlink").expect("st_nlink")) >= 1,
            "st_nlink must be at least one"
        );
        for name in ["st_ino", "st_dev", "st_uid", "st_gid"] {
            let field = structseq_field(stat, name).unwrap_or_else(|| panic!("{name}"));
            assert!(
                as_big(field) >= BigInt::from(0),
                "{name} must be a non-negative integer"
            );
        }
        let mtime = as_float(structseq_field(stat, "st_mtime").expect("st_mtime"));
        assert!(mtime > 0.0);
        assert!(as_float(structseq_field(stat, "st_atime").expect("st_atime")) > 0.0);
        assert!(as_float(structseq_field(stat, "st_ctime").expect("st_ctime")) > 0.0);
        // Nanosecond aliases are exact integers; 2026 timestamps already
        // exceed the tagged range, so they arrive as BigInts.
        let mtime_ns = as_big(structseq_field(stat, "st_mtime_ns").expect("st_mtime_ns"));
        let approx = value::bigint_to_f64(&mtime_ns).expect("ns fits f64") / 1e9;
        assert!((approx - mtime).abs() < 1e-3);
        assert!(
            as_big(structseq_field(stat, "st_atime_ns").expect("st_atime_ns")) >= BigInt::from(0)
        );

        // Directories keep their file-type bits too.
        let dir_stat = call("os", "stat", &[string(&root.to_string_lossy())]);
        assert!(!exc::pending());
        let dir_mode = as_int(structseq_field(dir_stat, "st_mode").expect("st_mode"));
        assert_eq!(dir_mode & 0o170000, 0o040000, "directory mode");
    }

    #[test]
    fn os_stat_missing_path_raises_file_not_found() {
        exc::init();
        let missing = "/nonexistent/hydro-stat-missing";
        assert_eq!(call("os", "stat", &[string(missing)]), NONE);
        assert_eq!(
            exc::pending_tag(),
            i64::from(crate::exc::FILE_NOT_FOUND_ERROR)
        );
        let text = message();
        assert!(
            text.contains("[Errno 2]")
                && text.contains("No such file or directory")
                && text.contains(missing),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn os_stat_follow_symlinks_flag_selects_link_or_target() {
        exc::init();
        let root = temp_root("stat-link");
        let target = root.join("target.txt");
        std::fs::write(&target, b"1234567").expect("write link target");
        let link = root.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let link_value = string(&link.to_string_lossy());
        let followed = call("os", "stat", &[link_value]);
        assert!(!exc::pending());
        assert_eq!(
            as_int(structseq_field(followed, "st_size").expect("st_size")),
            7
        );

        // Keyword calls arrive with the omitted `dir_fd` padded to `None`.
        let link_stat = call("os", "stat", &[link_value, NONE, FALSE]);
        assert!(!exc::pending());
        let link_mode = as_int(structseq_field(link_stat, "st_mode").expect("st_mode"));
        assert_eq!(link_mode & 0o170000, 0o120000, "symbolic link mode");
        assert_ne!(
            as_int(structseq_field(link_stat, "st_size").expect("st_size")),
            7
        );
    }

    #[cfg(unix)]
    #[test]
    fn os_lstat_reports_link_metadata_without_following() {
        exc::init();
        let root = temp_root("lstat-link");
        let target = root.join("target.txt");
        std::fs::write(&target, b"1234567").expect("write lstat target");
        let link = root.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let link_value = string(&link.to_string_lossy());
        let link_stat = call("os", "lstat", &[link_value]);
        assert!(!exc::pending());
        let link_mode = as_int(structseq_field(link_stat, "st_mode").expect("st_mode"));
        assert_eq!(link_mode & 0o170000, 0o120000, "symbolic link mode");
        assert_ne!(
            as_int(structseq_field(link_stat, "st_size").expect("st_size")),
            7
        );

        // `stat` follows the same link to the regular target.
        let target_stat = call("os", "stat", &[link_value]);
        assert!(!exc::pending());
        let target_mode = as_int(structseq_field(target_stat, "st_mode").expect("st_mode"));
        assert_eq!(target_mode & 0o170000, 0o100000, "regular file mode");
    }

    #[test]
    fn os_lstat_missing_path_raises_file_not_found() {
        exc::init();
        let missing = "/nonexistent/hydro-lstat-missing";
        assert_eq!(call("os", "lstat", &[string(missing)]), NONE);
        assert_eq!(
            exc::pending_tag(),
            i64::from(crate::exc::FILE_NOT_FOUND_ERROR)
        );
        let text = message();
        assert!(
            text.contains("[Errno 2]")
                && text.contains("No such file or directory")
                && text.contains(missing),
            "{text}"
        );
    }

    #[test]
    fn os_and_io_constants_resolve() {
        exc::init();
        assert_eq!(value::as_str(get("os", "pathsep")), Some(":"));
        assert_eq!(value::as_str(get("os", "curdir")), Some("."));
        assert_eq!(as_int(get("os", "O_NOCTTY")), libc::O_NOCTTY as i64);
        assert_eq!(as_int(get("io", "SEEK_SET")), 0);
        assert_eq!(as_int(get("io", "SEEK_CUR")), 1);
        assert_eq!(as_int(get("io", "SEEK_END")), 2);
        assert!(!exc::pending());
    }

    #[test]
    fn os_path_isabs_classifies_absolute_paths() {
        exc::init();
        assert_eq!(call("os.path", "isabs", &[string("/tmp/x")]), TRUE);
        assert_eq!(call("os.path", "isabs", &[string("/")]), TRUE);
        assert_eq!(call("os.path", "isabs", &[string("tmp/x")]), FALSE);
        assert_eq!(call("os.path", "isabs", &[string("")]), FALSE);
        assert!(!exc::pending());

        assert_eq!(call("os.path", "isabs", &[int(3)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "isabs() argument must be a path string, not int");
    }

    #[test]
    fn os_fspath_passes_through_and_asks_path_like_objects() {
        exc::init();
        let text_path = string("data.txt");
        assert_eq!(call("os", "fspath", &[text_path]), text_path);
        let raw = value::bytes_new(b"data.bin".to_vec());
        assert_eq!(call("os", "fspath", &[raw]), raw);

        let path = call("pathlib", "Path", &[string("/tmp/data.txt")]);
        assert_eq!(
            value::as_str(call("os", "fspath", &[path])),
            Some("/tmp/data.txt")
        );

        // A class implementing `__fspath__` is asked for its result; the
        // native function stands in for the user method and returns a str.
        let methods = vec![(
            "__fspath__".to_string(),
            value::native_function_new("builtins", "repr", 1),
        )];
        let class = value::class_new("PathLikeFixture".to_string(), NONE, methods);
        let fixture = value::instance_new(class);
        let resolved = call("os", "fspath", &[fixture]);
        assert!(!exc::pending());
        assert!(value::as_str(resolved).is_some_and(|text| !text.is_empty()));
    }

    #[test]
    fn os_fspath_rejects_other_values_and_bad_fspath_results() {
        exc::init();
        assert_eq!(call("os", "fspath", &[int(7)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "expected str, bytes or os.PathLike object, not int"
        );

        exc::init();
        let methods = vec![(
            "__fspath__".to_string(),
            value::native_function_new("builtins", "id", 1),
        )];
        let class = value::class_new("BadPath".to_string(), NONE, methods);
        let bad = value::instance_new(class);
        assert_eq!(call("os", "fspath", &[bad]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "expected __fspath__() to return str or bytes, not int"
        );
    }

    /// Builds an instance whose `__fspath__` returns the value bound to its
    /// `_path` attribute, the way a user path-like class would.
    #[cfg(unix)]
    fn path_like_instance(path: i64) -> i64 {
        let class = value::class_new(
            "HydroPathLike".to_string(),
            NONE,
            vec![(
                "__fspath__".to_string(),
                value::attribute_getter_new(vec!["_path".to_string()]),
            )],
        );
        let instance = value::instance_new(class);
        value::instance_setattr(instance, "_path".to_string(), path);
        instance
    }

    #[cfg(unix)]
    #[test]
    fn os_fspath_resolves_path_like_instances_for_os_path_functions() {
        exc::init();
        let path = path_like_instance(string("/a/b"));
        assert_eq!(value::as_str(call("os", "fspath", &[path])), Some("/a/b"));
        assert_eq!(
            value::as_str(call("os.path", "dirname", &[path])),
            Some("/a")
        );
        assert_eq!(
            value::as_str(call("os.path", "basename", &[path])),
            Some("b")
        );
        let split = call("os.path", "split", &[path]);
        let items = value::as_tuple(split).expect("split tuple");
        assert_eq!(value::as_str(items[0]), Some("/a"));
        assert_eq!(value::as_str(items[1]), Some("b"));
        assert_eq!(call("os.path", "isabs", &[path]), TRUE);
        assert_eq!(
            value::as_str(call("os.path", "join", &[path, string("c")])),
            Some("/a/b/c")
        );
        assert_eq!(
            value::as_str(call("os.path", "abspath", &[path])),
            Some("/a/b")
        );
        assert_eq!(
            value::as_str(call("os.path", "normpath", &[path])),
            Some("/a/b")
        );
        assert_eq!(
            value::as_bytes(call("os", "fsencode", &[path])),
            Some(&b"/a/b"[..])
        );
        assert!(!exc::pending(), "{}", message());
    }

    #[cfg(unix)]
    #[test]
    fn os_path_functions_keep_bytes_returned_by_fspath() {
        exc::init();
        let path = path_like_instance(value::bytes_new(b"/a/b".to_vec()));
        assert_eq!(
            value::as_bytes(call("os.path", "dirname", &[path])),
            Some(&b"/a"[..])
        );
        assert_eq!(
            value::as_bytes(call("os.path", "basename", &[path])),
            Some(&b"b"[..])
        );
        let split = call("os.path", "split", &[path]);
        let items = value::as_tuple(split).expect("split tuple");
        assert_eq!(value::as_bytes(items[0]), Some(&b"/a"[..]));
        assert_eq!(value::as_bytes(items[1]), Some(&b"b"[..]));
        assert_eq!(call("os.path", "isabs", &[path]), TRUE);
        assert_eq!(
            value::as_bytes(call(
                "os.path",
                "join",
                &[path, value::bytes_new(b"c".to_vec())]
            )),
            Some(&b"/a/b/c"[..])
        );
        assert!(!exc::pending(), "{}", message());
    }

    #[test]
    fn os_path_functions_reject_instances_without_fspath() {
        exc::init();
        let class = value::class_new("NotPathLike".to_string(), NONE, Vec::new());
        let instance = value::instance_new(class);
        assert_eq!(call("os.path", "dirname", &[instance]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "dirname() argument must be a path string, not instance"
        );
    }

    #[test]
    fn os_process_filesystem_and_descriptor_primitives() {
        exc::init();
        let encoded = call("os", "fsencode", &[string("h\u{e9}llo")]);
        assert_eq!(value::as_bytes(encoded), Some(&b"h\xc3\xa9llo"[..]));
        assert_eq!(
            value::as_str(call("os", "fsdecode", &[encoded])),
            Some("h\u{e9}llo")
        );
        assert_eq!(
            value::as_bytes(call("os", "fsencode", &[value::bytes_new(b"raw".to_vec())])),
            Some(&b"raw"[..])
        );
        exc::init();
        // `fsdecode` decodes with `surrogateescape`: the undecodable byte
        // becomes the matching lone surrogate (U+DCFF), which `fsencode`
        // maps back to the original byte. No replacement character is used.
        let surrogate = call("os", "fsdecode", &[value::bytes_new(vec![0xff])]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(value::as_str_codes(surrogate), Some(vec![0xDCFF]));
        let roundtrip = call("os", "fsencode", &[surrogate]);
        assert_eq!(value::as_bytes(roundtrip), Some(&[0xff][..]));
        exc::init();
        assert_eq!(call("os", "system", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        exc::init();
        #[cfg(unix)]
        {
            for name in ["getuid", "geteuid", "getgid", "getegid"] {
                assert!(as_big(call("os", name, &[])) >= BigInt::from(0), "{name}");
            }
            assert_eq!(value::as_str(get("os", "defpath")), Some(":/bin:/usr/bin"));
            assert_eq!(get("os", "altsep"), NONE);
            assert!(as_int(get("os", "WNOHANG")) > 0);

            assert_eq!(call("os", "system", &[string("true")]), int(0));
            assert_ne!(call("os", "system", &[string("exit 3")]), int(0));

            let root = temp_root("fstat");
            let path = root.join("data.txt");
            std::fs::write(&path, b"hello").expect("write fstat fixture");
            let file = std::fs::File::open(&path).expect("open fstat fixture");
            use std::os::unix::io::AsRawFd;
            let fd = file.as_raw_fd();
            let metadata = call("os", "fstat", &[int(i64::from(fd))]);
            assert!(!exc::pending());
            assert_eq!(
                as_int(structseq_field(metadata, "st_size").expect("st_size")),
                5
            );
            assert_eq!(
                as_int(structseq_field(metadata, "st_mode").expect("st_mode")) & 0o170000,
                0o100000
            );

            exc::init();
            assert_eq!(call("os", "close", &[int(-1)]), NONE);
            assert_eq!(exc::pending_tag(), crate::exc::OS_ERROR as i64);
            assert!(message().contains("Bad file descriptor"));
        }
    }

    #[test]
    fn os_path_expanduser_and_islink() {
        exc::init();
        let saved = std::env::var_os("HOME");
        std::env::set_var("HOME", "/hydro-home");
        assert_eq!(
            value::as_str(call("os.path", "expanduser", &[string("~")])),
            Some("/hydro-home")
        );
        assert_eq!(
            value::as_str(call("os.path", "expanduser", &[string("~/x")])),
            Some("/hydro-home/x")
        );
        assert_eq!(
            value::as_str(call("os.path", "expanduser", &[string("~/")])),
            Some("/hydro-home/")
        );
        assert_eq!(
            value::as_str(call("os.path", "expanduser", &[string("plain")])),
            Some("plain")
        );
        assert_eq!(
            value::as_str(call(
                "os.path",
                "expanduser",
                &[string("~hydro_no_such_user_9/x")]
            )),
            Some("~hydro_no_such_user_9/x")
        );
        match saved {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }

        #[cfg(unix)]
        {
            let root = temp_root("islink");
            let target = root.join("target");
            std::fs::write(&target, b"x").expect("write link target");
            let link = root.join("link");
            std::os::unix::fs::symlink(&target, &link).expect("create symlink");
            assert_eq!(
                call("os.path", "islink", &[string(&link.to_string_lossy())]),
                TRUE
            );
            assert_eq!(
                call("os.path", "islink", &[string(&target.to_string_lossy())]),
                FALSE
            );
            assert_eq!(
                call("os.path", "islink", &[string("/no/such/hydro-link")]),
                FALSE
            );
        }
    }

    #[test]
    fn os_descriptor_io_helpers_cover_read_write_isatty_and_fdopen() {
        exc::init();
        let root = temp_root("os-descriptor");
        let path = root.join("data.bin");
        let path_text = path.to_string_lossy().into_owned();
        let write_flags = libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC;
        let fd = as_int(call(
            "os",
            "open",
            &[string(&path_text), int(i64::from(write_flags)), int(0o600)],
        ));
        let payload = value::bytes_new(b"abc".to_vec());
        assert_eq!(as_int(call("os", "write", &[int(fd), payload])), 3);
        call("os", "close", &[int(fd)]);

        let read_fd = as_int(call(
            "os",
            "open",
            &[string(&path_text), int(i64::from(libc::O_RDONLY))],
        ));
        let data = call("os", "read", &[int(read_fd), int(16)]);
        assert_eq!(value::as_bytes(data), Some(b"abc".as_slice()));
        call("os", "close", &[int(read_fd)]);

        // `isatty` reports a bool for any descriptor, including a plain file.
        let tty = call("os", "isatty", &[int(read_fd)]);
        assert!(tty == TRUE || tty == FALSE);

        let cwd = call("os", "getcwdb", &[]);
        assert!(value::as_bytes(cwd).is_some());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let expected = std::env::current_dir().expect("cwd");
            assert_eq!(value::as_bytes(cwd), Some(expected.as_os_str().as_bytes()));
        }

        // `fdopen` in write mode hands the descriptor to the file body.
        let fd = as_int(call(
            "os",
            "open",
            &[string(&path_text), int(i64::from(write_flags)), int(0o600)],
        ));
        let stream = call_kw("os", "fdopen", &[int(fd)], &[("mode", string("wb"))]);
        assert!(value::as_file(stream).is_some());
        method(stream, "write", &[value::bytes_new(b"xyz".to_vec())]);
        method(stream, "close", &[]);
        assert_eq!(std::fs::read(&path).expect("read back"), b"xyz");

        // Read mode wraps the descriptor lazily and decodes on read.
        let fd = as_int(call(
            "os",
            "open",
            &[string(&path_text), int(i64::from(libc::O_RDONLY))],
        ));
        let stream = call_kw("os", "fdopen", &[int(fd)], &[("mode", string("rb"))]);
        let data = method(stream, "read", &[]);
        assert_eq!(value::as_bytes(data), Some(b"xyz".as_slice()));
        method(stream, "close", &[]);

        assert_eq!(
            value::as_str(call("os", "strerror", &[int(2)])),
            Some("No such file or directory")
        );
        #[cfg(unix)]
        {
            let link = root.join("link.bin");
            std::os::unix::fs::symlink(&path, &link).expect("symlink");
            let link_text = link.to_string_lossy().into_owned();
            let target = call("os", "readlink", &[string(&link_text)]);
            assert_eq!(value::as_str(target), Some(path_text.as_str()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn os_fdopen_wraps_read_descriptors_lazily_and_owns_them() {
        exc::init();
        let mut fds = [0; 2];
        // SAFETY: `fds` is valid storage for the two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (fds[0], fds[1]);

        // A non-blocking read end with no data yet: the eager implementation
        // read to end-of-file at open time and raised EAGAIN here.
        let flags = unsafe { libc::fcntl(read_fd, libc::F_GETFL) };
        assert!(flags != -1, "F_GETFL on a fresh pipe");
        assert_eq!(
            unsafe { libc::fcntl(read_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        let stream = call_kw(
            "os",
            "fdopen",
            &[int(i64::from(read_fd))],
            &[("mode", string("rb"))],
        );
        assert!(!exc::pending(), "{}", message());
        assert!(value::as_file(stream).is_some());

        // Clear O_NONBLOCK again, then write; closing the writer makes the
        // lazy read see end-of-file after the payload.
        assert_eq!(
            unsafe { libc::fcntl(read_fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) },
            0
        );
        let payload = b"pipe-bytes";
        assert_eq!(
            unsafe { libc::write(write_fd, payload.as_ptr().cast(), payload.len()) },
            payload.len() as libc::ssize_t
        );
        assert_eq!(unsafe { libc::close(write_fd) }, 0);
        let data = method(stream, "read", &[]);
        assert_eq!(value::as_bytes(data), Some(payload.as_slice()));
        // The stream keeps the caller's descriptor, not a snapshot.
        assert_eq!(as_int(method(stream, "fileno", &[])), i64::from(read_fd));

        // Closing the stream closes the descriptor (`closefd=True`).
        method(stream, "close", &[]);
        assert_eq!(unsafe { libc::fcntl(read_fd, libc::F_GETFD) }, -1);

        // A closed descriptor is rejected before any owned handle is built.
        exc::init();
        let rejected = call_kw(
            "os",
            "fdopen",
            &[int(i64::from(read_fd))],
            &[("mode", string("rb"))],
        );
        assert_eq!(rejected, NONE);
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);
        exc::init();

        // Text mode decodes the written bytes on read, not at open time.
        let mut text_fds = [0; 2];
        // SAFETY: `text_fds` is valid storage for the two descriptors.
        assert_eq!(unsafe { libc::pipe(text_fds.as_mut_ptr()) }, 0);
        let expected = "héllo";
        let bytes = expected.as_bytes();
        assert_eq!(
            unsafe { libc::write(text_fds[1], bytes.as_ptr().cast(), bytes.len()) },
            bytes.len() as libc::ssize_t
        );
        assert_eq!(unsafe { libc::close(text_fds[1]) }, 0);
        let text_stream = call_kw(
            "os",
            "fdopen",
            &[int(i64::from(text_fds[0]))],
            &[("mode", string("r"))],
        );
        assert!(!exc::pending(), "{}", message());
        assert_eq!(
            value::as_str(method(text_stream, "read", &[])),
            Some(expected)
        );
        method(text_stream, "close", &[]);
        assert_eq!(unsafe { libc::fcntl(text_fds[0], libc::F_GETFD) }, -1);

        // An explicit encoding is applied when the text is read.
        let mut latin_fds = [0; 2];
        // SAFETY: `latin_fds` is valid storage for the two descriptors.
        assert_eq!(unsafe { libc::pipe(latin_fds.as_mut_ptr()) }, 0);
        assert_eq!(
            unsafe { libc::write(latin_fds[1], b"\xe9".as_ptr().cast(), 1) },
            1
        );
        assert_eq!(unsafe { libc::close(latin_fds[1]) }, 0);
        let latin_stream = call_kw(
            "os",
            "fdopen",
            &[int(i64::from(latin_fds[0]))],
            &[("mode", string("r")), ("encoding", string("latin-1"))],
        );
        assert!(!exc::pending(), "{}", message());
        assert_eq!(
            value::as_str(method(latin_stream, "read", &[])),
            Some("é")
        );
        method(latin_stream, "close", &[]);
    }

    #[test]
    #[cfg(unix)]
    fn os_write_accepts_a_memoryview() {
        exc::init();
        let mut fds = [0; 2];
        // SAFETY: `fds` is valid storage for the two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let view = value::memoryview_abi(value::bytes_new(b"abc".to_vec()));
        let written = call("os", "write", &[int(i64::from(fds[1])), view]);
        assert_eq!(as_int(written), 3);
        let mut buffer = [0u8; 8];
        // SAFETY: `buffer` is a valid destination and `fds[0]` is readable.
        let read = unsafe { libc::read(fds[0], buffer.as_mut_ptr().cast(), buffer.len()) };
        assert_eq!(read, 3);
        assert_eq!(&buffer[..3], b"abc");
        assert_eq!(unsafe { libc::close(fds[0]) }, 0);
        assert_eq!(unsafe { libc::close(fds[1]) }, 0);
    }

    #[test]
    fn os_open_flags_and_os_path_constants_resolve() {
        exc::init();
        assert_eq!(as_int(get("os", "O_EXCL")), libc::O_EXCL as i64);
        assert_eq!(as_int(get("os", "O_NOFOLLOW")), libc::O_NOFOLLOW as i64);
        assert_eq!(as_int(get("os", "O_ACCMODE")), 3);
        assert_eq!(value::as_str(get("os.path", "sep")), Some("/"));
        assert_eq!(get("os.path", "altsep"), NONE);
        assert_eq!(value::as_str(get("os.path", "pathsep")), Some(":"));
        assert_eq!(value::as_str(get("os.path", "extsep")), Some("."));
        assert_eq!(value::as_str(get("os.path", "curdir")), Some("."));
        assert_eq!(value::as_str(get("os.path", "pardir")), Some(".."));
        // `os.path.join`/`normpath` still work with the new constants present.
        let joined = call("os.path", "join", &[string("a"), string("b")]);
        assert_eq!(value::as_str(joined), Some("a/b"));
        assert_eq!(
            value::as_str(call("os.path", "normpath", &[string("a//b/../c")])),
            Some("a/c")
        );
        // One sentinel identity across every path-module spelling.
        let sentinel = get("os.path", "ALLOW_MISSING");
        assert!(value::as_instance(sentinel).is_some());
        assert_eq!(get("posixpath", "ALLOW_MISSING"), sentinel);
        assert_eq!(get("ntpath", "ALLOW_MISSING"), sentinel);
    }

    #[test]
    fn os_chdir_failure_exposes_cpython_members() {
        exc::init();
        let path = "/_this/pa.th/does/not/exist";
        assert_eq!(call("os", "chdir", &[string(path)]), NONE);
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_NOT_FOUND_ERROR as i64
        );
        let failure = exc::pending_value();
        assert_eq!(
            value::as_integer(exc::exception_attr(failure, "errno").expect("errno")),
            Some(2)
        );
        assert_eq!(
            value::as_str(exc::exception_attr(failure, "strerror").expect("strerror")),
            Some("No such file or directory")
        );
        assert_eq!(
            value::as_str(exc::exception_attr(failure, "filename").expect("filename")),
            Some(path)
        );
        assert!(
            value::to_string(failure).contains("[Errno 2]"),
            "{}",
            value::to_string(failure)
        );
        exc::init();
    }

    #[test]
    fn os_unlink_removes_files_and_honours_dir_fd() {
        exc::init();
        let root = temp_root("unlink");
        let path = root.join("gone.txt");
        std::fs::write(&path, b"x").expect("write scratch file");
        let argument = string(path.to_str().expect("utf-8 path"));
        assert_eq!(call("os", "unlink", &[argument]), NONE);
        assert!(!path.exists());
        assert_eq!(call("os", "remove", &[argument]), NONE);
        assert_eq!(
            exc::pending_tag(),
            crate::exc::FILE_NOT_FOUND_ERROR as i64
        );
        exc::clear();
        // A non-None dir_fd has no descriptor-relative form here.
        assert_eq!(call("os", "unlink", &[argument, int(1)]), NONE);
        assert_eq!(exc::pending_tag(), exc::NOT_IMPLEMENTED_ERROR as i64);
        exc::clear();
        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn os_unlink_missing_path_raises_file_not_found() {
        exc::init();
        let root = temp_root("unlink-enoent");
        let missing = root.join("missing.txt");
        let text = missing.to_string_lossy().into_owned();
        assert_eq!(call("os", "unlink", &[string(&text)]), NONE);
        assert_eq!(exc::pending_tag(), exc::FILE_NOT_FOUND_ERROR as i64);
        let pending = exc::pending_value();
        assert_eq!(as_int(attribute(pending, "errno")), i64::from(libc::ENOENT));
        assert_eq!(
            value::as_str(attribute(pending, "filename")),
            Some(text.as_str())
        );
        let rendered = message();
        assert!(
            rendered.contains(&format!("[Errno {}]", libc::ENOENT))
                && rendered.contains("No such file or directory")
                && rendered.contains(text.as_str()),
            "{rendered}"
        );
        exc::clear();
        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn os_unlink_through_regular_file_raises_not_a_directory() {
        exc::init();
        let root = temp_root("unlink-enotdir");
        let file = root.join("plain");
        std::fs::write(&file, b"x").expect("write scratch file");
        let nested = file.join("child");
        let text = nested.to_string_lossy().into_owned();
        assert_eq!(call("os", "unlink", &[string(&text)]), NONE);
        assert_eq!(exc::pending_tag(), exc::NOT_A_DIRECTORY_ERROR as i64);
        assert_eq!(
            as_int(attribute(exc::pending_value(), "errno")),
            i64::from(libc::ENOTDIR)
        );
        let rendered = message();
        assert!(
            rendered.contains(&format!("[Errno {}]", libc::ENOTDIR))
                && rendered.contains("Not a directory"),
            "{rendered}"
        );
        exc::clear();
        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn os_get_exec_path_uses_environment_and_mapping_path() {
        exc::init();
        let default = call("os", "get_exec_path", &[]);
        assert!(!exc::pending());
        let entries = value::as_list(default).expect("get_exec_path list");
        assert!(
            entries.iter().any(|entry| value::as_str(*entry) == Some("/usr/bin")),
            "PATH must name /usr/bin"
        );

        exc::init();
        let env = value::dict_new(vec![(string("PATH"), string("/a:/b"))]);
        let mapped = call("os", "get_exec_path", &[env]);
        assert!(!exc::pending());
        let entries = value::as_list(mapped).expect("mapped get_exec_path list");
        let parts: Vec<_> = entries.iter().map(|entry| value::as_str(*entry)).collect();
        assert_eq!(parts, vec![Some("/a"), Some("/b")]);

        exc::init();
        let both = value::dict_new(vec![
            (string("PATH"), string("/a")),
            (
                value::bytes_new(b"PATH".to_vec()),
                value::bytes_new(b"/b".to_vec()),
            ),
        ]);
        assert_eq!(call("os", "get_exec_path", &[both]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "env cannot contain 'PATH' and b'PATH' keys");
    }

    #[test]
    fn os_confstr_reports_cs_path_and_rejects_unknown_names() {
        exc::init();
        let path = call("os", "confstr", &[string("CS_PATH")]);
        assert!(!exc::pending());
        assert!(
            value::as_str(path).is_some_and(|path| !path.is_empty()),
            "CS_PATH must be non-empty"
        );

        exc::init();
        assert_eq!(call("os", "confstr", &[string("CS_NOPE")]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "unrecognized configuration name");
    }

    #[test]
    fn os_wait_status_predicates_decode_a_stopped_status() {
        exc::init();
        // A stopped child: signal 19 (SIGSTOP on Linux) and the 0x7f marker.
        let stopped = int(0x137f);
        assert_eq!(
            call("os", "WIFSTOPPED", &[stopped]),
            value::TRUE,
            "WIFSTOPPED"
        );
        assert_eq!(
            as_int(call("os", "WSTOPSIG", &[stopped])),
            19,
            "WSTOPSIG"
        );
        assert_eq!(
            call("os", "WIFEXITED", &[stopped]),
            value::FALSE,
            "WIFEXITED"
        );

        exc::init();
        assert_eq!(call("os", "WIFSTOPPED", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "invalid wait status");
    }

    #[cfg(unix)]
    #[test]
    fn os_waitpid_echild_raises_child_process_error() {
        exc::init();
        // nextest runs every test in its own process, so no child is
        // outstanding and the kernel reports ECHILD.
        assert_eq!(
            call("os", "waitpid", &[int(-1), int(i64::from(libc::WNOHANG))]),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::CHILD_PROCESS_ERROR as i64);
        assert_eq!(
            as_int(attribute(exc::pending_value(), "errno")),
            i64::from(libc::ECHILD)
        );
        let rendered = message();
        assert!(
            rendered.contains(&format!("[Errno {}]", libc::ECHILD))
                && rendered.contains("No child processes"),
            "{rendered}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn os_posix_spawn_dups_stdout_and_reaps_the_child() {
        exc::init();
        let mut fds: [libc::c_int; 2] = [-1; 2];
        // SAFETY: `fds` is valid storage for the two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let actions = value::list_new(vec![
            value::tuple_new(vec![int(2), int(i64::from(fds[1])), int(1)]),
            value::tuple_new(vec![int(1), int(i64::from(fds[1]))]),
            value::tuple_new(vec![int(1), int(i64::from(fds[0]))]),
        ]);
        let argv = value::list_new(vec![string("echo"), string("hydro-spawn")]);
        let roots = crate::heap::root_values(&[actions, argv]);
        let pid = as_int(call_kw(
            "os",
            "posix_spawn",
            &[string("/bin/echo"), argv, NONE],
            &[("file_actions", actions)],
        ));
        crate::heap::release_roots(roots);
        assert!(!exc::pending());

        // SAFETY: the parent no longer needs its write end.
        unsafe { libc::close(fds[1]) };
        let mut output = Vec::new();
        loop {
            let mut buffer = [0u8; 64];
            // SAFETY: `buffer` is writable and `fds[0]` is an open descriptor.
            let read = unsafe {
                libc::read(
                    fds[0],
                    buffer.as_mut_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            let interrupted = read < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
            if read > 0 {
                output.extend_from_slice(&buffer[..read as usize]);
            } else if !interrupted {
                break;
            }
        }
        // SAFETY: the read end is no longer needed.
        unsafe { libc::close(fds[0]) };
        assert_eq!(String::from_utf8_lossy(&output).trim(), "hydro-spawn");

        let mut status: libc::c_int = 0;
        // SAFETY: `pid` names the child and `status` is writable.
        let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        assert_eq!(waited, pid as libc::pid_t);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }

    #[test]
    fn os_waitpid_without_a_child_raises_child_process_error() {
        exc::init();
        // A pid far above Linux's `pid_max` cannot be a child of this process,
        // so `waitpid` reports ECHILD without racing other tests for a child.
        let unknown = int(i64::from(i32::MAX - 1));
        assert_eq!(
            call("os", "waitpid", &[unknown, int(i64::from(libc::WNOHANG))]),
            NONE
        );
        assert_eq!(
            exc::pending_tag(),
            crate::exc::CHILD_PROCESS_ERROR as i64
        );
        assert_eq!(message(), "[Errno 10] No child processes");
    }

    #[cfg(unix)]
    #[test]
    fn os_posix_spawn_validates_the_environment() {
        let spawn = |env: i64| {
            exc::init();
            let argv = value::list_new(vec![string("true")]);
            call("os", "posix_spawn", &[string("/bin/true"), argv, env])
        };

        // A name containing `=` would smuggle a second separator into the
        // entry; `parse_envlist` rejects it before any process is created.
        let env = value::dict_new(vec![(string("A=B"), string("x"))]);
        assert_eq!(spawn(env), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "illegal environment variable name");

        let env = value::dict_new(vec![(value::bytes_new(b"A\0B".to_vec()), string("x"))]);
        assert_eq!(spawn(env), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "embedded null byte");

        let env = value::dict_new(vec![(string("A"), value::bytes_new(b"x\0y".to_vec()))]);
        assert_eq!(spawn(env), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "embedded null byte");

        // `=` in the value is data, not a separator, and the pair is passed
        // through to the child.
        exc::init();
        let env = value::dict_new(vec![(string("A"), string("x=y"))]);
        let pid = as_int(spawn(env));
        assert!(!exc::pending(), "{}", message());
        let mut status: libc::c_int = 0;
        // SAFETY: `pid` names the child and `status` is writable.
        let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        assert_eq!(waited, pid as libc::pid_t);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }

    #[cfg(unix)]
    #[test]
    fn os_getsid_matches_the_calling_process() {
        exc::init();
        let pid = as_int(call("os", "getpid", &[]));
        let session = call("os", "getsid", &[int(pid)]);
        let explicit_zero = call("os", "getsid", &[int(0)]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(as_int(session), as_int(explicit_zero));

        // Non-integer arguments and out-of-range pids are rejected.
        exc::init();
        assert_eq!(call("os", "getsid", &[string("pid")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        exc::init();
        assert_eq!(call("os", "getsid", &[int(1i64 << 40)]), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        exc::clear();
    }

    #[cfg(unix)]
    #[test]
    fn os_getgroups_returns_a_list_of_group_ids() {
        exc::init();
        let groups = call("os", "getgroups", &[]);
        assert!(!exc::pending(), "{}", message());
        let items = value::as_list(groups).expect("getgroups list");
        for group in items {
            assert!(as_int(*group) >= 0);
        }
    }

    #[test]
    fn os_dup2_inheritable_keyword_controls_cloexec() {
        exc::init();
        let path = std::env::temp_dir().join(format!("hydro-os-dup2-{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let path_value = string(&path.to_string_lossy());
        let flags = as_int(get("os", "O_WRONLY"))
            | as_int(get("os", "O_CREAT"))
            | as_int(get("os", "O_TRUNC"));
        let source = as_int(call("os", "open", &[path_value, int(flags), int(0o600)]));
        let target = as_int(call("os", "open", &[path_value, int(flags), int(0o600)]));
        assert!(source >= 0 && target >= 0, "{}", message());

        let cloexec = |fd: i64| {
            // SAFETY: `fd` is a live descriptor opened above.
            let flags = unsafe { libc::fcntl(fd as libc::c_int, libc::F_GETFD) };
            flags & libc::FD_CLOEXEC != 0
        };

        assert_eq!(
            as_int(call_kw(
                "os",
                "dup2",
                &[int(source), int(target)],
                &[("inheritable", value::FALSE)]
            )),
            target
        );
        assert!(cloexec(target), "inheritable=False must set FD_CLOEXEC");

        assert_eq!(
            as_int(call_kw(
                "os",
                "dup2",
                &[int(source), int(target)],
                &[("inheritable", value::TRUE)]
            )),
            target
        );
        assert!(
            !cloexec(target),
            "inheritable=True must clear FD_CLOEXEC"
        );

        // SAFETY: both descriptors were opened above and are closed once.
        unsafe {
            libc::close(source as libc::c_int);
            libc::close(target as libc::c_int);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn os_environb_exposes_raw_bytes_and_copies_independently() {
        exc::init();
        std::env::set_var("HYDRO_TEST_OS_ENVIRONB", "value");
        let environb = get("os", "environb");
        std::env::remove_var("HYDRO_TEST_OS_ENVIRONB");
        assert!(!exc::pending(), "{}", message());

        let lookup = |dict: i64, key: &[u8]| {
            value::as_dict(dict).and_then(|entries| {
                entries.iter().find_map(|(name, item)| {
                    (value::as_bytes(*name) == Some(key)).then_some(*item)
                })
            })
        };

        if std::env::var_os("PATH").is_some() {
            let path = lookup(environb, b"PATH").expect("environb must contain b'PATH'");
            assert!(value::as_str(path).is_none(), "environb values are bytes");
        }

        let stored = lookup(environb, b"HYDRO_TEST_OS_ENVIRONB").expect("snapshot entry");
        assert_eq!(value::as_bytes(stored), Some(&b"value"[..]));

        // `copy()` yields an independent bytes-keyed dict.
        let copy = method(environb, "copy", &[]);
        assert!(value::as_dict(copy).is_some());
        let key = value::bytes_new(b"HYDRO_TEST_OS_ENVIRONB_COPY".to_vec());
        let item = value::bytes_new(b"copied".to_vec());
        method(copy, "__setitem__", &[key, item]);
        assert_eq!(
            value::as_bytes(method(copy, "__getitem__", &[key])),
            Some(&b"copied"[..])
        );
        assert!(
            lookup(environb, b"HYDRO_TEST_OS_ENVIRONB_COPY").is_none(),
            "mutating the copy must not touch the environment snapshot"
        );

        // `os.getenvb` reads the same raw bytes and honours a default.
        let name = value::bytes_new(b"HYDRO_TEST_OS_ENVIRONB_GET".to_vec());
        std::env::set_var("HYDRO_TEST_OS_ENVIRONB_GET", "raw");
        let fetched = call("os", "getenvb", &[name]);
        std::env::remove_var("HYDRO_TEST_OS_ENVIRONB_GET");
        assert_eq!(value::as_bytes(fetched), Some(&b"raw"[..]));
        assert_eq!(
            value::as_bytes(call("os", "getenvb", &[name, value::bytes_new(b"fallback".to_vec())])),
            Some(&b"fallback"[..])
        );

        // The bytes environ rejects a `str` name, like CPython's `_check_bytes`.
        exc::init();
        assert_eq!(call("os", "getenvb", &[string("PATH")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "bytes expected, not str");
        exc::clear();
    }

    #[test]
    fn os_path_bytes_operands_preserve_the_bytes_type() {
        exc::init();
        let bytes = |text: &[u8]| value::bytes_new(text.to_vec());

        let dirname = call("os.path", "dirname", &[bytes(b"/bin/echo")]);
        assert_eq!(value::as_bytes(dirname), Some(&b"/bin"[..]));
        let basename = call("os.path", "basename", &[bytes(b"/bin/echo")]);
        assert_eq!(value::as_bytes(basename), Some(&b"echo"[..]));
        let joined = call("os.path", "join", &[bytes(b"/a"), bytes(b"b")]);
        assert_eq!(value::as_bytes(joined), Some(&b"/a/b"[..]));
        let absolute_join = call("os.path", "join", &[bytes(b"/a"), bytes(b"/b")]);
        assert_eq!(value::as_bytes(absolute_join), Some(&b"/b"[..]));

        let split = call("os.path", "split", &[bytes(b"/bin/echo")]);
        let parts = value::as_tuple(split).expect("split tuple");
        assert_eq!(value::as_bytes(parts[0]), Some(&b"/bin"[..]));
        assert_eq!(value::as_bytes(parts[1]), Some(&b"echo"[..]));

        let splitext = call("os.path", "splitext", &[bytes(b"/bin/echo.py")]);
        let parts = value::as_tuple(splitext).expect("splitext tuple");
        assert_eq!(value::as_bytes(parts[0]), Some(&b"/bin/echo"[..]));
        assert_eq!(value::as_bytes(parts[1]), Some(&b".py"[..]));

        assert_eq!(call("os.path", "isabs", &[bytes(b"/x")]), value::TRUE);
        assert_eq!(call("os.path", "isabs", &[bytes(b"x")]), value::FALSE);
        let unchanged = call("os.path", "normcase", &[bytes(b"/X")]);
        assert_eq!(value::as_bytes(unchanged), Some(&b"/X"[..]));

        // str operands keep their byte-for-byte behaviour.
        assert_eq!(
            value::as_str(call("os.path", "dirname", &[string("/bin/echo")])),
            Some("/bin")
        );
        assert_eq!(
            value::as_str(call("os.path", "join", &[string("/a"), string("b")])),
            Some("/a/b")
        );

        // Mixing the two types is a TypeError, like `posixpath.join`.
        assert_eq!(
            call("os.path", "join", &[string("/a"), bytes(b"b")]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();

        // Non-path operands still raise.
        assert_eq!(call("os.path", "basename", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

#[test]
fn os_replace_moves_a_file_over_an_existing_target() {
    exc::init();
    let root = std::env::temp_dir().join(format!("hydro-os-replace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create root");
    let source = root.join("source.txt");
    let target = root.join("target.txt");
    std::fs::write(&source, b"source").expect("write source");
    std::fs::write(&target, b"target").expect("write target");

    let source_arg = string(&source.to_string_lossy());
    let target_arg = string(&target.to_string_lossy());
    assert_eq!(call("os", "replace", &[source_arg, target_arg]), NONE);
    assert!(!exc::pending(), "os.replace raised");
    assert!(!source.exists(), "source survived the rename");
    assert_eq!(
        std::fs::read(&target).expect("read target"),
        b"source".to_vec()
    );

    // A missing source reports the errno CPython raises (ENOENT), the same
    // way `os.rename` does.
    let missing_arg = string(&root.join("missing.txt").to_string_lossy());
    let target_arg = string(&target.to_string_lossy());
    assert_eq!(call("os", "replace", &[missing_arg, target_arg]), NONE);
    assert_eq!(exc::pending_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
    exc::clear();

    // Non-path operands name the failing parameter, like CPython.
    assert_eq!(call("os", "replace", &[int(1), target_arg]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(message().contains("src should be string"));
    exc::clear();
    std::fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn os_path_samefile_and_sameopenfile_compare_identity() {
    use std::os::unix::io::AsRawFd;

    exc::init();
    let root = std::env::temp_dir().join(format!("hydro-os-samefile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create root");
    let first = root.join("first.txt");
    let second = root.join("second.txt");
    std::fs::write(&first, b"x").expect("write first");
    std::fs::write(&second, b"y").expect("write second");

    let first_arg = string(&first.to_string_lossy());
    let second_arg = string(&second.to_string_lossy());
    assert_eq!(
        call("os.path", "samefile", &[first_arg, first_arg]),
        value::TRUE
    );
    assert_eq!(
        call("os.path", "samefile", &[first_arg, second_arg]),
        value::FALSE
    );

    // A path that cannot be stat'ed propagates `os.stat`'s error instead of
    // answering `False` (`genericpath.samefile`).
    let missing_arg = string(&root.join("missing.txt").to_string_lossy());
    assert_eq!(
        call("os.path", "samefile", &[missing_arg, second_arg]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
    exc::clear();

    // Descriptors compare through `fstat`, and `ntpath` reaches the same
    // implementation through the shared path table.
    let handle = std::fs::File::open(&first).expect("open first");
    let descriptor = int(i64::from(handle.as_raw_fd()));
    let other = std::fs::File::open(&second).expect("open second");
    let other_descriptor = int(i64::from(other.as_raw_fd()));
    assert_eq!(
        call("os.path", "sameopenfile", &[descriptor, descriptor]),
        value::TRUE
    );
    assert_eq!(
        call("os.path", "sameopenfile", &[descriptor, other_descriptor]),
        value::FALSE
    );
    assert_eq!(
        call("ntpath", "sameopenfile", &[descriptor, descriptor]),
        value::TRUE
    );
    assert!(!exc::pending(), "sameopenfile raised");

    // A descriptor that is not open is an `OSError(EBADF)`, not an answer.
    assert_eq!(
        call("os.path", "sameopenfile", &[int(-1), int(-1)]),
        NONE
    );
    assert!(exc::pending(), "sameopenfile(-1, -1) answered");
    assert!(message().contains("[Errno 9]"), "{}", message());
    exc::clear();
    std::fs::remove_dir_all(&root).expect("cleanup");
}

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use super::*;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn text(item: &str) -> i64 {
    value::str_alloc(item.to_string())
}

fn temp_root(tag: &str) -> PathBuf {
    let count = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path =
        env::temp_dir().join(format!("hydro-shutil-{}-{tag}-{count}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("create test root");
    path
}

fn error_tag(result: i64) -> i64 {
    assert_eq!(result, NONE);
    assert!(exc::pending(), "expected an exception");
    let tag = exc::pending_tag();
    exc::clear();
    tag
}

#[cfg(unix)]
#[test]
fn which_honours_the_executable_bit() {
    let root = temp_root("which");
    let tool = root.join("tool");
    fs::write(&tool, b"#!/bin/sh\n").expect("write tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("chmod");

    let path_arg = text(&root.to_string_lossy());
    let result = call("which", &[text("tool"), encode_size(1), path_arg]);
    let expected = tool.to_string_lossy().into_owned();
    assert_eq!(value::as_str(result), Some(expected.as_str()));

    fs::set_permissions(&tool, fs::Permissions::from_mode(0o644)).expect("chmod");
    let path_arg = text(&root.to_string_lossy());
    let result = call("which", &[text("tool"), encode_size(1), path_arg]);
    assert_eq!(result, NONE);
    assert!(!exc::pending());

    // Mode 0 only requires existence.
    let path_arg = text(&root.to_string_lossy());
    let result = call("which", &[text("tool"), encode_size(0), path_arg]);
    assert_eq!(value::as_str(result), Some(expected.as_str()));
    fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn which_checks_direct_paths_and_missing_commands() {
    let root = temp_root("which-direct");
    let tool = root.join("direct-tool");
    fs::write(&tool, b"payload").expect("write tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("chmod");
    let direct = tool.to_string_lossy().into_owned();
    let result = call("which", &[text(&direct)]);
    assert_eq!(value::as_str(result), Some(direct.as_str()));

    let path_arg = text(&root.to_string_lossy());
    let result = call("which", &[text("absent-tool"), encode_size(1), path_arg]);
    assert_eq!(result, NONE);
    assert!(!exc::pending());
    fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn disk_usage_reports_filesystem_capacity() {
    let result = call("disk_usage", &[text("/")]);
    assert!(!exc::pending());
    let pairs = value::as_namespace(result).expect("disk usage namespace");
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value::as_integer(*value).expect("byte count"))
            .unwrap_or_else(|| panic!("{name}"))
    };
    let total = field("total");
    let used = field("used");
    let free = field("free");
    assert!(total > 0, "root filesystem reports a positive capacity");
    assert!(used >= 0);
    assert!(free >= 0);
    assert!(used <= total);
    assert!(free <= total);

    // A non-path argument follows the module's TypeError convention.
    assert_eq!(
        error_tag(call("disk_usage", &[encode_size(1)])),
        crate::exc::TYPE_ERROR as i64
    );
}

#[test]
fn terminal_size_uses_environment_then_fallback() {
    let _guard = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous_columns = env::var("COLUMNS").ok();
    let previous_lines = env::var("LINES").ok();
    env::remove_var("COLUMNS");
    env::remove_var("LINES");

    let fallback = value::tuple_new(vec![encode_size(111), encode_size(42)]);
    let result = call("get_terminal_size", &[fallback]);
    let pairs = value::as_namespace(result).expect("terminal size namespace");
    let columns = pairs
        .iter()
        .find(|(name, _)| name.as_str() == "columns")
        .map(|(_, value)| *value)
        .expect("columns");
    let lines = pairs
        .iter()
        .find(|(name, _)| name.as_str() == "lines")
        .map(|(_, value)| *value)
        .expect("lines");
    assert_eq!(value::as_integer(columns), Some(111));
    assert_eq!(value::as_integer(lines), Some(42));

    env::set_var("COLUMNS", "132");
    env::set_var("LINES", "43");
    let result = call("get_terminal_size", &[]);
    let pairs = value::as_namespace(result).expect("terminal size namespace");
    let columns = pairs
        .iter()
        .find(|(name, _)| name.as_str() == "columns")
        .map(|(_, value)| *value)
        .expect("columns");
    let lines = pairs
        .iter()
        .find(|(name, _)| name.as_str() == "lines")
        .map(|(_, value)| *value)
        .expect("lines");
    assert_eq!(value::as_integer(columns), Some(132));
    assert_eq!(value::as_integer(lines), Some(43));

    match previous_columns {
        Some(columns) => env::set_var("COLUMNS", columns),
        None => env::remove_var("COLUMNS"),
    }
    match previous_lines {
        Some(lines) => env::set_var("LINES", lines),
        None => env::remove_var("LINES"),
    }
}

#[test]
fn terminal_size_rejects_a_bad_fallback() {
    let result = call(
        "get_terminal_size",
        &[value::tuple_new(vec![encode_size(1)])],
    );
    assert_eq!(error_tag(result), TYPE_ERROR as i64);
}

#[test]
fn copyfile_copies_contents_and_rejects_directories() {
    let root = temp_root("copyfile");
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    fs::write(&source, b"hello").expect("write source");
    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    let result = call("copyfile", &[source_arg, destination_arg]);
    assert!(value::as_str(result).is_some());
    assert_eq!(fs::read(&destination).expect("read copy"), b"hello");

    let directory = root.join("subdir");
    fs::create_dir(&directory).expect("create subdir");
    let directory_arg = text(&directory.to_string_lossy());
    let target_arg = text(&root.join("out.txt").to_string_lossy());
    let result = call("copyfile", &[directory_arg, target_arg]);
    assert_eq!(error_tag(result), crate::exc::IS_A_DIRECTORY_ERROR as i64);

    // Copying a file onto itself must not truncate it.
    let source_arg = text(&source.to_string_lossy());
    let target_arg = text(&source.to_string_lossy());
    assert_eq!(
        error_tag(call("copyfile", &[source_arg, target_arg])),
        OS_ERROR as i64
    );
    assert_eq!(fs::read(&source).expect("read source"), b"hello");
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn copy_directory_into_existing_directory() {
    let root = temp_root("copy-dir");
    let source = root.join("source");
    fs::create_dir(&source).expect("create source");
    fs::write(source.join("file.txt"), b"payload").expect("write file");
    fs::create_dir(source.join("nested")).expect("create nested");
    fs::write(source.join("nested").join("deep.txt"), b"deep").expect("write deep");
    let destination = root.join("destination");
    fs::create_dir(&destination).expect("create destination");

    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    let result = call("copy", &[source_arg, destination_arg]);
    assert!(!exc::pending(), "copy raised");
    let target = destination.join("source");
    let expected = target.to_string_lossy().into_owned();
    assert_eq!(value::as_str(result), Some(expected.as_str()));
    assert_eq!(
        fs::read(target.join("file.txt")).expect("read copy"),
        b"payload"
    );
    assert_eq!(
        fs::read(target.join("nested").join("deep.txt")).expect("read deep"),
        b"deep"
    );

    // Copying a directory into its own subtree must fail instead of
    // recursing forever.
    let inside = source.join("inner");
    let source_arg = text(&source.to_string_lossy());
    let inside_arg = text(&inside.to_string_lossy());
    assert_eq!(
        error_tag(call("copy", &[source_arg, inside_arg])),
        OS_ERROR as i64
    );
    assert!(!inside.exists());
    fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn copy2_preserves_permissions() {
    let root = temp_root("copy2");
    let source = root.join("mode.txt");
    fs::write(&source, b"mode").expect("write source");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).expect("chmod");
    let destination = root.join("copied.txt");
    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    let result = call("copy2", &[source_arg, destination_arg]);
    assert!(!exc::pending(), "copy2 raised");
    assert_ne!(result, NONE);
    let mode = fs::metadata(&destination)
        .expect("copied metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640);
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn rmtree_removes_trees_and_rejects_files() {
    let root = temp_root("rmtree");
    let tree = root.join("tree");
    fs::create_dir_all(tree.join("a").join("b")).expect("create tree");
    fs::write(tree.join("a").join("b").join("leaf.txt"), b"leaf").expect("write leaf");
    let tree_arg = text(&tree.to_string_lossy());
    assert_eq!(call("rmtree", &[tree_arg]), NONE);
    assert!(!tree.exists());

    let file = root.join("file.txt");
    fs::write(&file, b"data").expect("write file");
    let file_arg = text(&file.to_string_lossy());
    assert_eq!(
        error_tag(call("rmtree", &[file_arg])),
        crate::exc::NOT_A_DIRECTORY_ERROR as i64
    );

    let file_arg = text(&file.to_string_lossy());
    let true_arg = value::TRUE;
    assert_eq!(call("rmtree", &[file_arg, true_arg]), NONE);
    assert!(!exc::pending());
    assert!(file.exists());

    let missing = root.join("missing");
    let missing_arg = text(&missing.to_string_lossy());
    assert_eq!(
        error_tag(call("rmtree", &[missing_arg])),
        crate::exc::FILE_NOT_FOUND_ERROR as i64
    );
    let missing_arg = text(&missing.to_string_lossy());
    assert_eq!(call("rmtree", &[missing_arg, value::TRUE]), NONE);
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn move_renames_files_and_directories() {
    let root = temp_root("move");
    let source = root.join("source.txt");
    fs::write(&source, b"moving").expect("write source");
    let destination = root.join("destination.txt");
    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    let result = call("move", &[source_arg, destination_arg]);
    assert!(!exc::pending(), "move raised");
    assert_eq!(
        value::as_str(result),
        Some(destination.to_string_lossy().into_owned().as_str())
    );
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).expect("read moved"), b"moving");

    let directory = root.join("directory");
    fs::create_dir(&directory).expect("create directory");
    fs::write(directory.join("inner.txt"), b"inner").expect("write inner");
    let holding = root.join("holding");
    fs::create_dir(&holding).expect("create holding");
    let directory_arg = text(&directory.to_string_lossy());
    let holding_arg = text(&holding.to_string_lossy());
    let _ = call("move", &[directory_arg, holding_arg]);
    assert!(!exc::pending(), "move directory raised");
    assert!(!directory.exists());
    assert_eq!(
        fs::read(holding.join("directory").join("inner.txt")).expect("read moved inner"),
        b"inner"
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn path_arguments_reject_other_types() {
    let result = call("rmtree", &[value::encode_int(1).expect("small int")]);
    assert_eq!(error_tag(result), TYPE_ERROR as i64);
}

#[test]
fn copyfileobj_streams_text_and_binary_files() {
    let root = temp_root("copyfileobj");
    let source_path = root.join("source.txt");
    fs::write(&source_path, b"hello world").expect("write source");
    let source = value::file_new_read(
        source_path.to_string_lossy().into_owned(),
        "hello world".to_string(),
    );
    let target_path = root.join("target.txt");
    let target_handle = fs::File::create(&target_path).expect("create target");
    let target = value::file_new_write(
        target_path.to_string_lossy().into_owned(),
        'w',
        target_handle,
        false,
    );
    // A small chunk size forces several read/write rounds.
    assert_eq!(call("copyfileobj", &[source, target, encode_size(4)]), NONE);
    assert!(!exc::pending(), "copyfileobj raised");
    assert_eq!(fs::read(&target_path).expect("read target"), b"hello world");

    // Binary file objects copy raw bytes, including non-UTF-8 payloads.
    let payload = vec![0u8, 0x9f, 0x92, 0x96, 0xff];
    let binary_source = value::file_new_read_bytes("source.bin".to_string(), payload.clone());
    let binary_path = root.join("target.bin");
    let binary_handle = fs::File::create(&binary_path).expect("create binary target");
    let binary_target = value::file_new_write(
        binary_path.to_string_lossy().into_owned(),
        'w',
        binary_handle,
        true,
    );
    assert_eq!(call("copyfileobj", &[binary_source, binary_target]), NONE);
    assert!(!exc::pending(), "binary copyfileobj raised");
    assert_eq!(fs::read(&binary_path).expect("read binary target"), payload);

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn copyfileobj_validates_its_arguments() {
    assert_eq!(error_tag(call("copyfileobj", &[])), TYPE_ERROR as i64);
    assert_eq!(
        error_tag(call("copyfileobj", &[text("source")])),
        TYPE_ERROR as i64
    );

    let root = temp_root("copyfileobj-bad-length");
    let source = value::file_new_read("source".to_string(), "payload".to_string());
    let target_path = root.join("target.txt");
    let target_handle = fs::File::create(&target_path).expect("create target");
    let target = value::file_new_write(
        target_path.to_string_lossy().into_owned(),
        'w',
        target_handle,
        false,
    );
    assert_eq!(
        error_tag(call("copyfileobj", &[source, target, text("not a length")])),
        TYPE_ERROR as i64
    );

    // A non-file source reports the missing `read` method, like CPython.
    let source = value::file_new_read("source".to_string(), "payload".to_string());
    let integer = value::encode_int(1).expect("small int");
    assert_eq!(
        error_tag(call("copyfileobj", &[integer, source])),
        ATTRIBUTE_ERROR as i64
    );

    fs::remove_dir_all(&root).expect("cleanup");
}

/// Stamps a path with whole-second access/modification times.
fn stamp(path: &Path, seconds: u64) {
    let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
    fs::File::options()
        .write(true)
        .open(path)
        .expect("open for stamping")
        .set_times(fs::FileTimes::new().set_accessed(when).set_modified(when))
        .expect("stamp times");
}

#[test]
fn copystat_copies_mode_and_times() {
    let root = temp_root("copystat");
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    fs::write(&source, b"source").expect("write source");
    fs::write(&destination, b"destination").expect("write destination");
    #[cfg(unix)]
    fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).expect("chmod source");
    stamp(&source, 1_000_000);
    stamp(&destination, 2_000_000);

    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    assert_eq!(call("copystat", &[source_arg, destination_arg]), NONE);
    assert!(!exc::pending(), "copystat raised");

    let source_meta = fs::metadata(&source).expect("source metadata");
    let destination_meta = fs::metadata(&destination).expect("destination metadata");
    assert_eq!(
        destination_meta.modified().expect("destination mtime"),
        source_meta.modified().expect("source mtime")
    );
    #[cfg(unix)]
    assert_eq!(
        destination_meta.permissions().mode() & 0o777,
        source_meta.permissions().mode() & 0o777
    );
    // Contents are untouched.
    assert_eq!(
        fs::read(&destination).expect("read destination"),
        b"destination"
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn copystat_applies_directory_mode() {
    let root = temp_root("copystat-dir");
    let source = root.join("source");
    let destination = root.join("destination");
    fs::create_dir(&source).expect("create source");
    fs::create_dir(&destination).expect("create destination");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o750)).expect("chmod source");

    let source_arg = text(&source.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    assert_eq!(call("copystat", &[source_arg, destination_arg]), NONE);
    assert!(!exc::pending(), "copystat on directories raised");
    let mode = fs::metadata(&destination)
        .expect("destination metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o750);
    fs::remove_dir_all(&root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn copystat_with_both_links_leaves_the_targets_alone() {
    use std::os::unix::fs::symlink;
    let root = temp_root("copystat-links");
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    fs::write(&source, b"source").expect("write source");
    fs::write(&destination, b"destination").expect("write destination");
    stamp(&source, 1_000_000);
    stamp(&destination, 2_000_000);
    let source_link = root.join("source_link");
    let destination_link = root.join("destination_link");
    symlink(&source, &source_link).expect("create source link");
    symlink(&destination, &destination_link).expect("create destination link");

    let before = fs::metadata(&destination)
        .expect("destination metadata")
        .modified()
        .expect("destination mtime");
    let source_arg = text(&source_link.to_string_lossy());
    let destination_arg = text(&destination_link.to_string_lossy());
    assert_eq!(
        call("copystat", &[source_arg, destination_arg, value::FALSE]),
        NONE
    );
    assert!(!exc::pending(), "copystat on a link pair raised");
    // `follow_symlinks=False` did not follow: the destination keeps its
    // own timestamps. The link itself carries the copied times.
    let after = fs::metadata(&destination)
        .expect("destination metadata")
        .modified()
        .expect("destination mtime");
    assert_eq!(before, after);

    // Following is still the default, so a link pair is followed unless
    // explicitly disabled.
    let source_arg = text(&source_link.to_string_lossy());
    let destination_arg = text(&destination_link.to_string_lossy());
    assert_eq!(call("copystat", &[source_arg, destination_arg]), NONE);
    assert!(!exc::pending(), "copystat follow raised");
    assert_eq!(
        fs::metadata(&destination)
            .expect("destination metadata")
            .modified()
            .expect("destination mtime"),
        fs::metadata(&source)
            .expect("source metadata")
            .modified()
            .expect("source mtime")
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn copystat_reports_a_missing_source() {
    let root = temp_root("copystat-missing");
    let missing = root.join("absent.txt");
    let destination = root.join("destination.txt");
    fs::write(&destination, b"x").expect("write destination");
    let missing_arg = text(&missing.to_string_lossy());
    let destination_arg = text(&destination.to_string_lossy());
    assert_eq!(
        error_tag(call("copystat", &[missing_arg, destination_arg])),
        crate::exc::FILE_NOT_FOUND_ERROR as i64
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn unknown_function_reports_attribute_error() {
    let result = call("definitely_not_a_shutil_function", &[]);
    assert_eq!(error_tag(result), ATTRIBUTE_ERROR as i64);
}

/// The archive name a `make_archive` call returned.
fn archived(result: i64) -> PathBuf {
    assert!(!exc::pending(), "make_archive raised");
    PathBuf::from(value::as_str(result).expect("archive name"))
}

/// Whether `haystack` contains `needle`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn make_archive_writes_tar_and_zip_archives() {
    let root = temp_root("make-archive");
    let dist = root.join("dist");
    fs::create_dir_all(dist.join("sub")).expect("create tree");
    fs::write(dist.join("file1"), b"xxx").expect("write file1");
    fs::write(dist.join("sub").join("file2"), b"yyy").expect("write file2");
    let base = root.join("archive");

    let tarball = archived(call(
        "make_archive",
        &[
            text(&base.to_string_lossy()),
            text("tar"),
            text(&root.to_string_lossy()),
            text("dist"),
        ],
    ));
    // With `root_dir` the name is absolute, like CPython's `_make_tarball`.
    assert_eq!(tarball, root.join("archive.tar"));
    let bytes = fs::read(&tarball).expect("read tarball");
    assert!(contains(&bytes, b"ustar"), "no ustar header in {tarball:?}");
    assert!(contains(&bytes, b"dist/file1"), "file1 missing from tar");
    assert!(contains(&bytes, b"dist/sub/file2"), "file2 missing from tar");

    let zipfile = archived(call(
        "make_archive",
        &[
            text(&base.to_string_lossy()),
            text("zip"),
            text(&root.to_string_lossy()),
            text("dist"),
        ],
    ));
    assert_eq!(zipfile, root.join("archive.zip"));
    let bytes = fs::read(&zipfile).expect("read zipfile");
    assert_eq!(&bytes[..4], b"PK\x03\x04", "no ZIP local header");
    assert!(contains(&bytes, b"PK\x01\x02"), "no central directory");
    assert!(contains(&bytes, b"PK\x05\x06"), "no end-of-directory");
    assert!(contains(&bytes, b"dist/file1"), "file1 missing from zip");
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn make_archive_rejects_an_unknown_format() {
    let root = temp_root("make-archive-format");
    let base = text(&root.join("archive").to_string_lossy());
    assert_eq!(
        error_tag(call("make_archive", &[base, text("xxx")])),
        crate::exc::VALUE_ERROR as i64
    );
    assert!(
        !root.join("archive.xxx").exists(),
        "an unknown format wrote a file"
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn make_archive_requires_a_directory_root() {
    let root = temp_root("make-archive-root");
    let file = root.join("plain.txt");
    fs::write(&file, b"x").expect("write file");
    let base = text(&root.join("archive").to_string_lossy());
    assert_eq!(
        error_tag(call(
            "make_archive",
            &[base, text("tar"), text(&file.to_string_lossy())]
        )),
        crate::exc::NOT_A_DIRECTORY_ERROR as i64
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn make_archive_dry_run_returns_the_name_without_writing() {
    let root = temp_root("make-archive-dry-run");
    fs::create_dir_all(root.join("dist")).expect("create tree");
    let base = root.join("archive");
    let name = archived(call(
        "make_archive",
        &[
            text(&base.to_string_lossy()),
            text("gztar"),
            text(&root.to_string_lossy()),
            text("dist"),
            NONE,
            value::TRUE,
        ],
    ));
    assert_eq!(name, root.join("archive.tar.gz"));
    assert!(!name.exists(), "dry_run wrote the archive");
    fs::remove_dir_all(&root).expect("cleanup");
}

// Archive format registry

/// The names `get_archive_formats()` reports, in the order it returns them.
fn archive_format_names() -> Vec<String> {
    let formats = call("get_archive_formats", &[]);
    assert!(!exc::pending(), "get_archive_formats raised");
    value::as_list(formats)
        .expect("get_archive_formats returns a list")
        .iter()
        .map(|pair| {
            let pair = value::as_tuple(*pair).expect("a (name, description) tuple");
            assert_eq!(pair.len(), 2, "a format entry is a 2-tuple");
            value::as_str(pair[0])
                .expect("a format name is a str")
                .to_string()
        })
        .collect()
}

/// The description `get_archive_formats()` reports for `name`.
fn archive_format_description(name: &str) -> Option<String> {
    let formats = call("get_archive_formats", &[]);
    assert!(!exc::pending(), "get_archive_formats raised");
    value::as_list(formats)?.iter().find_map(|pair| {
        let pair = value::as_tuple(*pair)?;
        if value::as_str(pair[0])? != name {
            return None;
        }
        Some(value::as_str(pair[1])?.to_string())
    })
}

#[test]
fn archive_format_registry_registers_reports_and_unregisters() {
    // The registry is process state: keep a concurrent heap reset from freeing
    // the values it holds while this test uses them.
    let _guard = crate::heap::heap_reset_test_guard();
    // The built-in formats CPython installs at import are reported first,
    // sorted by name (CPython sorts the `(name, description)` pairs).
    let builtins = archive_format_names();
    for name in ["bztar", "gztar", "tar", "xztar", "zip"] {
        assert!(builtins.iter().any(|known| known == name), "{name} missing");
    }
    let mut sorted = builtins.clone();
    sorted.sort();
    assert_eq!(builtins, sorted, "formats must be sorted by name");
    assert_eq!(
        archive_format_description("zip").as_deref(),
        Some("ZIP file")
    );

    // A format registered by the program joins the registry with its
    // description; the archiver value is never called by this test.
    let archiver = value::native_function_new("test", "archiver", 2);
    let extra_args = value::list_new(vec![value::tuple_new(vec![
        text("compress"),
        text("none"),
    ])]);
    assert_eq!(
        call(
            "register_archive_format",
            &[
                text("hydro-probe"),
                archiver,
                extra_args,
                text("probe file")
            ]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_archive_format raised");
    assert!(archive_format_names().iter().any(|name| name == "hydro-probe"));
    assert_eq!(
        archive_format_description("hydro-probe").as_deref(),
        Some("probe file")
    );

    // A repeated registration replaces the description and keeps one entry.
    assert_eq!(
        call(
            "register_archive_format",
            &[
                text("hydro-probe"),
                archiver,
                NONE,
                text("replaced probe file")
            ]
        ),
        NONE
    );
    assert!(!exc::pending(), "re-registration raised");
    assert_eq!(
        archive_format_description("hydro-probe").as_deref(),
        Some("replaced probe file")
    );
    assert_eq!(
        archive_format_names()
            .iter()
            .filter(|name| name.as_str() == "hydro-probe")
            .count(),
        1
    );

    // `unregister_archive_format` removes it again; a second removal of the
    // same name reports the unknown format.
    assert_eq!(
        call("unregister_archive_format", &[text("hydro-probe")]),
        NONE
    );
    assert!(!exc::pending(), "unregister_archive_format raised");
    assert!(!archive_format_names().iter().any(|name| name == "hydro-probe"));
    assert_eq!(
        error_tag(call("unregister_archive_format", &[text("hydro-probe")])),
        crate::exc::VALUE_ERROR as i64
    );
}

#[test]
fn register_archive_format_validates_its_arguments() {
    let _guard = crate::heap::heap_reset_test_guard();
    // A non-callable archiver is rejected, exactly like CPython.
    assert_eq!(
        error_tag(call(
            "register_archive_format",
            &[text("hydro-bad"), encode_size(1)]
        )),
        TYPE_ERROR as i64
    );
    // `extra_args` must be a sequence of 2-item sequences.
    let archiver = value::native_function_new("test", "archiver", 2);
    assert_eq!(
        error_tag(call(
            "register_archive_format",
            &[text("hydro-bad"), archiver, encode_size(1)]
        )),
        TYPE_ERROR as i64
    );
    let extra_args = value::list_new(vec![value::tuple_new(vec![
        encode_size(1),
        encode_size(2),
        encode_size(3),
    ])]);
    assert_eq!(
        error_tag(call(
            "register_archive_format",
            &[text("hydro-bad"), archiver, extra_args]
        )),
        TYPE_ERROR as i64
    );
    // None of the rejected calls installed the format.
    assert!(!archive_format_names().iter().any(|name| name == "hydro-bad"));
}

/// A probe archiver's result: `<base_name>|<base_dir>|<cwd>|<keywords>`.
///
/// The keyword names are sorted, so the test can compare one string instead of
/// depending on the registry's internal shape.
extern "C" fn archive_probe(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one slot per declared parameter
    // (`base_name`, `base_dir`, `**kwargs`).
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let base_name = value::as_str(slots[0]).unwrap_or_default().to_string();
    let base_dir = value::as_str(slots[1]).unwrap_or_default().to_string();
    let mut keywords: Vec<String> = value::as_dict(slots[2])
        .map(|pairs| {
            pairs
                .iter()
                .map(|(name, _)| value::as_str(*name).unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default();
    keywords.sort();
    let directory = env::current_dir()
        .map(|directory| directory.to_string_lossy().into_owned())
        .unwrap_or_default();
    value::str_alloc(format!(
        "{base_name}|{base_dir}|{directory}|{}",
        keywords.join(",")
    ))
}

/// The same probe, registered as a `supports_root_dir` archiver: it reports the
/// `root_dir` keyword instead of being called inside `root_dir`.
extern "C" fn root_dir_probe(argv: *const i64) -> i64 {
    archive_probe(argv)
}

/// Builds a callable archiver whose body is `probe`.
///
/// `make_archive` calls a registered format as `function(base_name, base_dir,
/// **kwargs)`, so the probe declares two positional parameters plus `**kwargs`.
fn probe_archiver(probe: extern "C" fn(*const i64) -> i64) -> i64 {
    let archiver = value::function_new(probe as *const () as usize, 3, "archiver".to_string());
    value::function_set_signature(
        archiver,
        vec![
            value::ParamMeta {
                name: "base_name".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "base_dir".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "kwargs".to_string(),
                kind: hydro_ir::ParamKind::KwArg,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(archiver, probe as *const () as usize);
    archiver
}

#[test]
fn make_archive_runs_a_registered_archiver() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("custom-archive");
    fs::create_dir_all(root.join("dist")).expect("create tree");
    let archiver = probe_archiver(archive_probe);
    let extra_args = value::list_new(vec![value::tuple_new(vec![
        text("compress"),
        text("none"),
    ])]);
    assert_eq!(
        call(
            "register_archive_format",
            &[text("hydro-probe"), archiver, extra_args, NONE]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_archive_format raised");

    let before = env::current_dir().expect("current directory");
    let base = root.join("archive");
    let result = call(
        "make_archive",
        &[
            text(&base.to_string_lossy()),
            text("hydro-probe"),
            text(&root.to_string_lossy()),
            text("dist"),
        ],
    );
    assert!(!exc::pending(), "make_archive raised");
    // The archiver ran, received CPython's positional arguments, the four
    // standard keywords plus the registered extra argument, and ran inside
    // `root_dir` (this archiver does not declare `supports_root_dir`).
    // `current_dir` reports the resolved path, so compare against that.
    let inside = fs::canonicalize(&root).expect("resolved root");
    let expected = format!(
        "{}|dist|{}|compress,dry_run,group,logger,owner",
        base.to_string_lossy(),
        inside.to_string_lossy()
    );
    assert_eq!(value::as_str(result), Some(expected.as_str()));
    // `make_archive` returns the archiver's own result and restores the
    // working directory afterwards.
    assert_eq!(env::current_dir().expect("current directory"), before);

    let unknown = call(
        "make_archive",
        &[text(&base.to_string_lossy()), text("hydro-probe-absent")],
    );
    assert_eq!(error_tag(unknown), crate::exc::VALUE_ERROR as i64);
    assert_eq!(
        call("unregister_archive_format", &[text("hydro-probe")]),
        NONE
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn make_archive_passes_root_dir_to_a_supporting_archiver() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("custom-archive-root-dir");
    let archiver = probe_archiver(root_dir_probe);
    assert!(value::function_setattr(
        archiver,
        "supports_root_dir",
        value::TRUE
    ));
    assert_eq!(
        call(
            "register_archive_format",
            &[text("hydro-root-probe"), archiver, NONE, NONE]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_archive_format raised");

    let before = env::current_dir().expect("current directory");
    let result = call(
        "make_archive",
        &[
            text("relative-name"),
            text("hydro-root-probe"),
            text(&root.to_string_lossy()),
            text("dist"),
        ],
    );
    assert!(!exc::pending(), "make_archive raised");
    // The archiver kept the caller's `base_name` spelling, was not moved into
    // `root_dir` and received it as a keyword argument instead.
    let expected = format!(
        "relative-name|dist|{}|dry_run,group,logger,owner,root_dir",
        before.to_string_lossy()
    );
    assert_eq!(value::as_str(result), Some(expected.as_str()));
    assert_eq!(env::current_dir().expect("current directory"), before);
    assert_eq!(
        call("unregister_archive_format", &[text("hydro-root-probe")]),
        NONE
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

// Exception classes

/// The class of the pending exception, cleared like [`error_tag`].
fn raised_class(result: i64) -> i64 {
    assert_eq!(result, NONE);
    assert!(exc::pending(), "expected an exception");
    let class = value::type_class(exc::pending_value());
    exc::clear();
    class
}

#[test]
fn exception_classes_form_cpythons_hierarchy() {
    let _guard = crate::heap::heap_reset_test_guard();
    let os_error = exc::exception_class(OS_ERROR);
    let exception = exc::exception_class(exc::EXCEPTION);

    // `class Error(OSError)`, cached: two reads return the same class object.
    let error = super::error_class();
    assert_eq!(value::class_mro(error).get(1).copied(), Some(os_error));
    assert_eq!(super::error_class(), error);
    // `class SameFileError(Error)`.
    let same_file = same_file_error_class();
    assert_eq!(value::class_mro(same_file).get(1).copied(), Some(error));
    assert!(value::is_subclass_of(same_file, error));
    assert!(value::is_subclass_of(same_file, os_error));
    // `class RegistryError(Exception)` and `class _GiveupOnFastCopy(Exception)`.
    assert_eq!(
        value::class_mro(registry_error_class()).get(1).copied(),
        Some(exception)
    );
    assert_eq!(
        value::class_mro(giveup_on_fast_copy_class()).get(1).copied(),
        Some(exception)
    );
    // `class ReadError(OSError)`, the base of the archive decoding failures.
    assert_eq!(
        value::class_mro(read_error_class()).get(1).copied(),
        Some(os_error)
    );

    // They are the module attributes `from shutil import Error` reads.
    assert_eq!(constant_module("shutil", "Error"), Some(error));
    assert_eq!(constant_module("shutil", "SameFileError"), Some(same_file));
    assert_eq!(
        constant_module("shutil", "RegistryError"),
        Some(registry_error_class())
    );
    assert_eq!(
        constant_module("shutil", "ReadError"),
        Some(read_error_class())
    );
    assert_eq!(
        constant_module("shutil", "_GiveupOnFastCopy"),
        Some(giveup_on_fast_copy_class())
    );
    assert_eq!(constant_module("shutil", "SpecialFileError"), None);
}

#[test]
fn copyfile_reports_the_same_file_error() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("same-file");
    let source = root.join("source.txt");
    fs::write(&source, b"payload").expect("write source");
    // A source that is its own destination raises `SameFileError`
    // (`SameFileError(Error)`, so `except OSError` still catches it) and the
    // file keeps its contents.
    assert_eq!(
        raised_class(call(
            "copyfile",
            &[text(&source.to_string_lossy()), text(&source.to_string_lossy())]
        )),
        same_file_error_class()
    );
    assert_eq!(fs::read(&source).expect("read source"), b"payload");
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn exec_error_is_the_deprecated_runtime_error_alias() {
    let _guard = crate::heap::heap_reset_test_guard();
    // CPython 3.14 dropped the class: `shutil.__getattr__` warns and answers
    // the `RuntimeError` class, which is what the deprecated name reads.
    assert_eq!(
        constant_module("shutil", "ExecError"),
        Some(exc::exception_class(exc::RUNTIME_ERROR))
    );
    assert!(!exc::pending(), "reading ExecError raised");
}

// Unpack format registry

/// The `(name, extensions, description)` triples `get_unpack_formats()` reports.
fn unpack_formats() -> Vec<(String, Vec<String>, String)> {
    let formats = call("get_unpack_formats", &[]);
    assert!(!exc::pending(), "get_unpack_formats raised");
    value::as_list(formats)
        .expect("get_unpack_formats returns a list")
        .iter()
        .map(|entry| {
            let entry = value::as_tuple(*entry).expect("a (name, extensions, description) tuple");
            assert_eq!(entry.len(), 3, "an unpack format entry is a 3-tuple");
            let name = value::as_str(entry[0])
                .expect("a format name is a str")
                .to_string();
            let extensions = value::as_list(entry[1])
                .expect("the extensions are a list")
                .iter()
                .map(|extension| {
                    value::as_str(*extension)
                        .expect("an extension is a str")
                        .to_string()
                })
                .collect();
            let description = value::as_str(entry[2])
                .expect("a description is a str")
                .to_string();
            (name, extensions, description)
        })
        .collect()
}

#[test]
fn unpack_format_registry_registers_reports_and_unregisters() {
    let _guard = crate::heap::heap_reset_test_guard();
    let builtins = unpack_formats();
    let names: Vec<&str> = builtins
        .iter()
        .map(|(name, _, _)| name.as_str())
        .collect();
    // CPython sorts the `(name, extensions, description)` triples, so the
    // built-in formats come back ordered by name.
    assert_eq!(names, ["bztar", "gztar", "tar", "xztar", "zip"]);
    let zip = builtins
        .iter()
        .find(|(name, _, _)| name == "zip")
        .expect("zip");
    assert_eq!(zip.1, [".zip"]);
    assert_eq!(zip.2, "ZIP file");
    let gztar = builtins
        .iter()
        .find(|(name, _, _)| name == "gztar")
        .expect("gztar");
    assert_eq!(gztar.1, [".tar.gz", ".tgz"]);
    assert_eq!(gztar.2, "gzip'ed tar-file");

    // A format registered by the program joins the registry with the
    // extensions and description it was registered with; the unpacker value is
    // never called by this test.
    let unpacker = value::native_function_new("test", "unpacker", 3);
    let extensions = value::list_new(vec![text(".hydro-probe"), text(".hydro2")]);
    assert_eq!(
        call(
            "register_unpack_format",
            &[
                text("hydro-unpack"),
                extensions,
                unpacker,
                NONE,
                text("probe archive")
            ]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_unpack_format raised");
    let registered = unpack_formats();
    let probe = registered
        .iter()
        .find(|(name, _, _)| name == "hydro-unpack")
        .expect("the registered format");
    assert_eq!(probe.1, [".hydro-probe", ".hydro2"]);
    assert_eq!(probe.2, "probe archive");

    // `_check_unpack_options`: an extension may belong to one format only.
    assert_eq!(
        raised_class(call(
            "register_unpack_format",
            &[
                text("hydro-other"),
                value::list_new(vec![text(".hydro-probe")]),
                value::native_function_new("test", "other", 3),
            ]
        )),
        registry_error_class()
    );

    // `unregister_unpack_format` removes it again; a second removal reports the
    // `KeyError` CPython's `del _UNPACK_FORMATS[name]` raises.
    assert_eq!(
        call("unregister_unpack_format", &[text("hydro-unpack")]),
        NONE
    );
    assert!(!exc::pending(), "unregister_unpack_format raised");
    assert!(!unpack_formats()
        .iter()
        .any(|(name, _, _)| name == "hydro-unpack"));
    assert_eq!(
        error_tag(call("unregister_unpack_format", &[text("hydro-unpack")])),
        exc::KEY_ERROR as i64
    );
    assert_eq!(
        unpack_formats().len(),
        5,
        "the registry is back to the built-in formats"
    );
}

#[test]
fn register_unpack_format_validates_its_arguments() {
    let _guard = crate::heap::heap_reset_test_guard();
    // A non-callable unpacker is rejected, exactly like CPython.
    assert_eq!(
        error_tag(call(
            "register_unpack_format",
            &[
                text("hydro-bad"),
                value::list_new(vec![text(".hydro-bad")]),
                encode_size(1)
            ]
        )),
        TYPE_ERROR as i64
    );
    // `extensions` must be a sequence and `extra_args` a sequence of
    // 2-item sequences.
    let unpacker = value::native_function_new("test", "unpacker", 3);
    assert_eq!(
        error_tag(call(
            "register_unpack_format",
            &[text("hydro-bad"), encode_size(2), unpacker]
        )),
        TYPE_ERROR as i64
    );
    assert_eq!(
        error_tag(call(
            "register_unpack_format",
            &[
                text("hydro-bad"),
                value::list_new(vec![text(".hydro-bad")]),
                unpacker,
                encode_size(1)
            ]
        )),
        TYPE_ERROR as i64
    );
    // None of the rejected calls installed the format.
    assert!(!unpack_formats()
        .iter()
        .any(|(name, _, _)| name == "hydro-bad"));
}

// unpack_archive

#[test]
fn unpack_archive_extracts_a_zip_archive() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("unpack-zip");
    let dist = root.join("dist");
    fs::create_dir_all(dist.join("sub")).expect("create tree");
    fs::write(dist.join("file1"), b"xxx").expect("write file1");
    fs::write(dist.join("sub").join("file2"), b"yyy").expect("write file2");
    let base = root.join("archive");
    let archive = archived(call(
        "make_archive",
        &[
            text(&base.to_string_lossy()),
            text("zip"),
            text(&root.to_string_lossy()),
            text("dist"),
        ],
    ));
    let bytes = fs::read(&archive).expect("read archive");
    assert_eq!(&bytes[..4], b"PK\x03\x04", "not a ZIP file");

    let target = root.join("unpacked");
    // Without `format` the built-in format registered for `.zip` claims the
    // filename.
    assert_eq!(
        call(
            "unpack_archive",
            &[
                text(&archive.to_string_lossy()),
                text(&target.to_string_lossy())
            ]
        ),
        NONE
    );
    assert!(!exc::pending(), "unpack_archive raised");
    assert_eq!(
        fs::read(target.join("dist").join("file1")).expect("file1"),
        b"xxx"
    );
    assert_eq!(
        fs::read(target.join("dist").join("sub").join("file2")).expect("file2"),
        b"yyy"
    );
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn unpack_archive_extracts_tar_and_gztar_archives() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("unpack-tar");
    let dist = root.join("dist");
    fs::create_dir_all(dist.join("sub")).expect("create tree");
    fs::write(dist.join("file1"), b"xxx").expect("write file1");
    fs::write(dist.join("sub").join("file2"), b"yyy").expect("write file2");

    // `tar` is resolved from the filename; `gztar` is named explicitly, so both
    // resolution branches and the uncompressed and gzip containers are
    // exercised.
    for (format, explicit) in [("tar", false), ("gztar", true)] {
        let base = root.join(format!("archive-{format}"));
        let archive = archived(call(
            "make_archive",
            &[
                text(&base.to_string_lossy()),
                text(format),
                text(&root.to_string_lossy()),
                text("dist"),
            ],
        ));
        let target = root.join(format!("unpacked-{format}"));
        let archive_arg = text(&archive.to_string_lossy());
        let target_arg = text(&target.to_string_lossy());
        let result = if explicit {
            call(
                "unpack_archive",
                &[archive_arg, target_arg, text(format)],
            )
        } else {
            call("unpack_archive", &[archive_arg, target_arg])
        };
        assert_eq!(result, NONE);
        assert!(!exc::pending(), "unpack_archive raised for {format}");
        assert_eq!(
            fs::read(target.join("dist").join("file1")).expect("file1"),
            b"xxx",
            "{format}"
        );
        assert_eq!(
            fs::read(target.join("dist").join("sub").join("file2")).expect("file2"),
            b"yyy",
            "{format}"
        );
    }
    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn unpack_archive_reports_unknown_formats() {
    let _guard = crate::heap::heap_reset_test_guard();
    let root = temp_root("unpack-unknown");
    let archive = root.join("archive.hydro-unknown");
    fs::write(&archive, b"not an archive").expect("write archive");
    // No registered extension claims the name: `ReadError`, like CPython's
    // `_unpack_zipfile`/`_unpack_tarfile` failures.
    assert_eq!(
        raised_class(call("unpack_archive", &[text(&archive.to_string_lossy())])),
        read_error_class()
    );
    // An explicit unknown format is a `ValueError` instead.
    assert_eq!(
        error_tag(call(
            "unpack_archive",
            &[text(&archive.to_string_lossy()), NONE, text("xxx")]
        )),
        exc::VALUE_ERROR as i64
    );

    // A file whose extension claims a format that cannot decode it reports a
    // `ReadError` and leaves no destination behind.
    let fake = root.join("archive.zip");
    fs::write(&fake, b"not a zip file").expect("write fake");
    let target = root.join("unpacked");
    assert_eq!(
        raised_class(call(
            "unpack_archive",
            &[
                text(&fake.to_string_lossy()),
                text(&target.to_string_lossy())
            ]
        )),
        read_error_class()
    );
    assert!(!target.exists(), "a rejected archive created the target");
    fs::remove_dir_all(&root).expect("cleanup");
}

/// The arguments the last unpack probe received:
/// `filename|extract_dir|extra`.
static UNPACK_PROBE: Mutex<Option<String>> = Mutex::new(None);

/// A probe unpacker: records its arguments and returns `None`.
extern "C" fn unpack_probe(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one slot per declared parameter
    // (`filename`, `extract_dir`, `**kwargs`).
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let filename = value::as_str(slots[0]).unwrap_or_default().to_string();
    let extract_dir = value::as_str(slots[1]).unwrap_or_default().to_string();
    let extra = value::as_dict(slots[2])
        .and_then(|pairs| {
            pairs
                .iter()
                .find(|(name, _)| value::as_str(*name) == Some("extra"))
                .map(|(_, value)| *value)
        })
        .map(value::to_string)
        .unwrap_or_default();
    if let Ok(mut recorded) = UNPACK_PROBE.lock() {
        *recorded = Some(format!("{filename}|{extract_dir}|{extra}"));
    }
    NONE
}

#[test]
fn unpack_archive_runs_a_registered_unpacker() {
    let _guard = crate::heap::heap_reset_test_guard();
    // `probe_archiver` builds the `(a, b, **kwargs)` shape an unpacker is
    // called with: `filename` and `extract_dir` positionally, the registered
    // extra arguments as keywords.
    let unpacker = probe_archiver(unpack_probe);
    let extra_args = value::list_new(vec![value::tuple_new(vec![
        text("extra"),
        encode_size(1),
    ])]);
    assert_eq!(
        call(
            "register_unpack_format",
            &[
                text("hydro-unpack-probe"),
                value::list_new(vec![text(".hydro-bo")]),
                unpacker,
                extra_args,
            ]
        ),
        NONE
    );
    assert!(!exc::pending(), "register_unpack_format raised");
    if let Ok(mut recorded) = UNPACK_PROBE.lock() {
        *recorded = None;
    }

    // The registered extension claims the filename, and the unpacker receives
    // the caller's spelling of both paths plus the extra keyword argument.
    assert_eq!(
        call(
            "unpack_archive",
            &[text("stuff.hydro-bo"), text("xx")]
        ),
        NONE
    );
    assert!(!exc::pending(), "unpack_archive raised");
    assert_eq!(
        UNPACK_PROBE.lock().ok().and_then(|slot| slot.clone()),
        Some("stuff.hydro-bo|xx|1".to_string())
    );

    assert_eq!(
        call("unregister_unpack_format", &[text("hydro-unpack-probe")]),
        NONE
    );
    // The extension is free again, so the name no longer resolves.
    assert_eq!(
        raised_class(call(
            "unpack_archive",
            &[text("stuff.hydro-bo"), text("xx")]
        )),
        read_error_class()
    );
}


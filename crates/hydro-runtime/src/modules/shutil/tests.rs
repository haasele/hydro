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
    let result = call("copytree", &[]);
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

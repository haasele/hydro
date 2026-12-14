//! `shutil`: filesystem copy/move helpers used by the benchmarks.
//!
//! Only the file-oriented subset is implemented: `which`,
//! `get_terminal_size`, `copyfile`, `copyfileobj`, `copy`, `copy2`, `rmtree`
//! and `move`, plus `copymode`/`copystat` for metadata-only copies and
//! `make_archive` for zip/tar archives (see [`archive`], which writes the
//! containers because the runtime has no `tarfile`/`zipfile`).
//! Path arguments are strings or `pathlib.Path` objects; every other type is
//! rejected with `TypeError`, and filesystem failures surface as `OSError`
//! with Python's `[Errno N] message: 'path'` rendering, except that a source
//! which is its own destination raises the module's `SameFileError` subclass,
//! as `copyfile` does in CPython. `copyfileobj` instead streams between
//! file-like objects through their own `read`/`write` methods, so their errors
//! propagate unchanged.
//!
//! `copy2` preserves permissions (and file access/modification times where
//! the platform exposes them); `copy` copies contents and permissions.
//! Directory copies recurse and reproduce symlinks as symlinks. Special
//! files (sockets, fifos, devices) are rejected by the entry points and
//! skipped while walking a directory, matching `shutil.copytree`'s
//! `ignore_dangling_symlinks`-style tolerance for unsupported entries.
//!
//! `make_archive` dispatches through the process-global archive-format
//! registry, which mirrors CPython's `_ARCHIVE_FORMATS` ordered dict:
//! [`register_archive_format`] adds a callable format,
//! [`unregister_archive_format`] removes one and [`get_archive_formats`]
//! reports the `(name, description)` pairs. The built-in formats (`zip`,
//! `tar`, `gztar`, `bztar`, `xztar`) are installed on first use and write their
//! container natively; a format a program registers runs its callable with the
//! keyword arguments CPython's `make_archive` builds.
//!
//! `unpack_archive` is the mirror image: it resolves the format through the
//! process-global unpack-format registry (`_UNPACK_FORMATS`, ordered by
//! extension), extracts the container natively (see [`archive`]'s readers) and
//! reports a filename no format claims as `ReadError`. The registry has the same
//! three entry points as the archive one: [`register_unpack_format`],
//! [`unregister_unpack_format`] and [`get_unpack_formats`].
//!
//! The module's exception classes (`Error`, `SameFileError`, `RegistryError`,
//! `ReadError`, `_GiveupOnFastCopy`) are real class values deriving from the
//! `OSError`/`Exception` bases CPython gives them, and `ExecError` keeps its
//! 3.14 meaning: a deprecated alias that warns and answers the `RuntimeError`
//! class.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::ModuleDef;
use crate::exc::{self, ATTRIBUTE_ERROR, OS_ERROR, TYPE_ERROR};
use crate::value::{self, NONE};

mod archive;

/// Raises `OSError` with a literal message and returns the dummy value.
fn os_error_message(message: &str) -> i64 {
    exc::raise_with_message(OS_ERROR, message)
}

/// Raises `OSError` for a failed filesystem operation on `path`.
fn io_error(error: io::Error, path: &Path) -> i64 {
    let path = path.to_string_lossy();
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => {
            let detail = text.split(" (os error").next().unwrap_or(text.as_str());
            exc::raise_with_message(OS_ERROR, &format!("[Errno {code}] {detail}: '{path}'"))
        }
        None => exc::raise_with_message(OS_ERROR, &format!("{text}: '{path}'")),
    }
}

/// Reads an optional path-like argument; `None`/missing select the default.
fn optional_path(
    args: &[i64],
    index: usize,
    function: &str,
    name: &str,
) -> Result<Option<String>, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(None),
        Some(arg) => {
            if let Some(text) = value::as_path_like(arg) {
                return Ok(Some(text.to_string()));
            }
            // A path-like *instance* (an `importlib.resources` Traversable,
            // a custom `os.PathLike`) resolves through `__fspath__`, exactly
            // like CPython's `os.fspath` operand conversion.
            if let Some(instance) = value::as_instance(arg) {
                if crate::modules::os::class_has_fspath(instance.class) {
                    let resolved = crate::modules::helpers::paths::os_fspath(arg);
                    if exc::pending() {
                        return Err(NONE);
                    }
                    if let Some(text) = value::as_str(resolved) {
                        return Ok(Some(text.to_string()));
                    }
                }
            }
            Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}() argument '{name}' must be str or pathlib.Path, not {}",
                    value::type_name(arg)
                ),
            ))
        }
    }
}

/// Reads a required path-like argument.
fn required_path(args: &[i64], index: usize, function: &str, name: &str) -> Result<String, i64> {
    match optional_path(args, index, function, name)? {
        Some(text) => Ok(text),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() missing required argument: '{name}'"),
        )),
    }
}

/// Reads an optional string argument (`which`'s `path` is not a path-like
/// value: it is the PATH list itself).
fn optional_text(
    args: &[i64],
    index: usize,
    function: &str,
    name: &str,
) -> Result<Option<String>, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(None),
        Some(arg) => match value::as_str(arg) {
            Some(text) => Ok(Some(text.to_string())),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}() argument '{name}' must be str, not {}",
                    value::type_name(arg)
                ),
            )),
        },
    }
}

/// Reads an optional integer argument.
fn optional_int(
    args: &[i64],
    index: usize,
    function: &str,
    name: &str,
) -> Result<Option<i64>, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(None),
        Some(arg) => match value::as_integer(arg) {
            Some(number) => Ok(Some(number)),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}() argument '{name}' must be int, not {}",
                    value::type_name(arg)
                ),
            )),
        },
    }
}

/// Reads an optional boolean flag (`None` selects `false`).
fn optional_flag(args: &[i64], index: usize) -> bool {
    match args.get(index).copied() {
        None | Some(NONE) => false,
        Some(arg) => value::truthy(arg),
    }
}

/// Encodes a non-negative terminal dimension.
fn encode_size(size: i64) -> i64 {
    value::encode_int(size).unwrap_or(NONE)
}

/// `shutil.which(cmd, mode=1, path=None)`.
fn which(args: &[i64]) -> i64 {
    let command = match optional_text(args, 0, "which", "cmd") {
        Ok(Some(command)) => command,
        Ok(None) => return NONE,
        Err(error) => return error,
    };
    let mode = match optional_int(args, 1, "which", "mode") {
        Ok(Some(mode)) => mode,
        Ok(None) => 1,
        Err(error) => return error,
    };
    if command.is_empty() {
        return NONE;
    }
    let path = match optional_text(args, 2, "which", "path") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let has_separator = command.contains(std::path::MAIN_SEPARATOR)
        || (std::path::MAIN_SEPARATOR != '/' && command.contains('/'));
    if has_separator {
        let candidate = PathBuf::from(&command);
        return if access_ok(&candidate, mode) {
            value::str_alloc(command)
        } else {
            NONE
        };
    }
    let path = path.unwrap_or_else(|| env::var("PATH").unwrap_or_default());
    for directory in env::split_paths(&path) {
        let candidate = directory.join(&command);
        if access_ok(&candidate, mode) {
            return value::str_alloc(candidate.to_string_lossy().into_owned());
        }
    }
    NONE
}

/// `os.access`-style check: existence plus the requested mode bits.
fn access_ok(path: &Path, mode: i64) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if mode == 0 {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bits = metadata.permissions().mode();
        if mode & 1 != 0 && bits & 0o111 == 0 {
            return false;
        }
        if mode & 2 != 0 && bits & 0o222 == 0 {
            return false;
        }
        if mode & 4 != 0 && bits & 0o444 == 0 {
            return false;
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        true
    }
}

/// Parses a `(columns, lines)` fallback pair.
fn fallback_pair(fallback: i64) -> Result<(i64, i64), i64> {
    let items = match value::as_tuple(fallback) {
        Some(items) => items,
        None => match value::as_list(fallback) {
            Some(items) => items,
            None => {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "get_terminal_size() fallback must be a 2-tuple, not {}",
                        value::type_name(fallback)
                    ),
                ))
            }
        },
    };
    if items.len() != 2 {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "get_terminal_size() fallback must be a 2-tuple",
        ));
    }
    let mut sizes = [0i64; 2];
    for (slot, item) in sizes.iter_mut().zip(items) {
        let Some(number) = value::as_integer(*item) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "get_terminal_size() fallback entries must be int",
            ));
        };
        if number < 0 {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "get_terminal_size() fallback entries must be non-negative",
            ));
        }
        *slot = number;
    }
    Ok((sizes[0], sizes[1]))
}

/// Reads a positive dimension from the environment.
fn environment_size(name: &str) -> Option<i64> {
    let text = env::var(name).ok()?;
    let number = text.trim().parse::<i64>().ok()?;
    (number > 0).then_some(number)
}

/// `shutil.get_terminal_size(fallback=None)` returns a namespace with
/// `columns` and `lines`.
fn get_terminal_size(args: &[i64]) -> i64 {
    let fallback = match args.first().copied() {
        None | Some(NONE) => (80, 24),
        Some(arg) => match fallback_pair(arg) {
            Ok(pair) => pair,
            Err(error) => return error,
        },
    };
    let columns = environment_size("COLUMNS").unwrap_or(fallback.0);
    let lines = environment_size("LINES").unwrap_or(fallback.1);
    value::namespace_new(vec![
        ("columns".to_string(), encode_size(columns)),
        ("lines".to_string(), encode_size(lines)),
    ])
}

/// `shutil.disk_usage(path)`: filesystem capacity in bytes.
///
/// CPython returns a namedtuple `(total, used, free)`; like
/// [`get_terminal_size`], Hydro exposes the same fields as a namespace. The
/// arithmetic mirrors CPython's `os.statvfs` wrapper: `total` is the block
/// count, `free` is the unprivileged available count (`f_bavail`) and `used`
/// excludes only the root-reserved blocks (`f_bfree`), so `used + free` can
/// be smaller than `total`.
fn disk_usage(args: &[i64]) -> i64 {
    let path = match required_path(args, 0, "disk_usage", "path") {
        Ok(path) => path,
        Err(error) => return error,
    };
    #[cfg(unix)]
    {
        use std::ffi::{CString, OsStr};
        use std::os::unix::ffi::OsStrExt;

        let Ok(c_path) = CString::new(OsStr::new(&path).as_bytes()) else {
            return exc::raise_with_message(exc::VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `statvfs` fills a plain C struct and only reads `c_path`.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
            return io_error(io::Error::last_os_error(), Path::new(&path));
        }
        let frsize = u128::from(stat.f_frsize);
        let total = u128::from(stat.f_blocks) * frsize;
        let free = u128::from(stat.f_bavail) * frsize;
        let used = u128::from(stat.f_blocks.saturating_sub(stat.f_bfree)) * frsize;
        let encode_bytes = |bytes: u128| encode_size(bytes.min(i64::MAX as u128) as i64);
        value::namespace_new(vec![
            ("total".to_string(), encode_bytes(total)),
            ("used".to_string(), encode_bytes(used)),
            ("free".to_string(), encode_bytes(free)),
        ])
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "shutil.disk_usage is not supported on this platform",
        )
    }
}

/// Copies a symlink itself.
#[cfg(unix)]
fn copy_symlink(from: &Path, to: &Path) -> io::Result<()> {
    let target = fs::read_link(from)?;
    let _ = fs::remove_file(to);
    std::os::unix::fs::symlink(target, to)
}

#[cfg(windows)]
fn copy_symlink(from: &Path, to: &Path) -> io::Result<()> {
    let target = fs::read_link(from)?;
    let _ = fs::remove_file(to);
    if fs::metadata(from)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
    {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
    }
}

#[cfg(not(any(unix, windows)))]
fn copy_symlink(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported on this platform",
    ))
}

/// Applies permissions and times from `metadata` to a regular file.
fn copy_metadata(metadata: &fs::Metadata, path: &Path) -> io::Result<()> {
    let accessed = metadata.accessed().ok();
    let modified = metadata.modified().ok();
    if accessed.is_some() || modified.is_some() {
        let mut times = fs::FileTimes::new();
        if let Some(accessed) = accessed {
            times = times.set_accessed(accessed);
        }
        if let Some(modified) = modified {
            times = times.set_modified(modified);
        }
        // A read-only handle is enough for `futimens`/`SetFileTime`; opening
        // for writing would fail when the source mode is read-only. Time
        // restoration is best-effort: an unreadable file still copies.
        if let Ok(file) = fs::File::open(path) {
            let _ = file.set_times(times);
        }
    }
    // Apply the mode last: a read-only source mode must not make the
    // destination unopenable for the timestamp update above.
    fs::set_permissions(path, metadata.permissions())
}

/// Whether both paths refer to the same existing file.
#[cfg(unix)]
fn same_file(from: &Path, to: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(from), fs::metadata(to)) {
        (Ok(from), Ok(to)) => from.dev() == to.dev() && from.ino() == to.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(from: &Path, to: &Path) -> bool {
    match (fs::canonicalize(from), fs::canonicalize(to)) {
        (Ok(from), Ok(to)) => from == to,
        _ => false,
    }
}

/// Rejects an existing destination that is not a regular file or directory
/// (a fifo/device/socket would block or fail inside `fs::copy`).
fn reject_special_destination(path: &Path) -> Option<i64> {
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() && !metadata.is_dir() => Some(os_error_message(
            &format!("cannot overwrite special file '{}'", path.to_string_lossy()),
        )),
        _ => None,
    }
}

/// Copies a regular file, optionally preserving its metadata.
fn copy_regular_file(from: &Path, to: &Path, preserve: bool) -> io::Result<()> {
    if same_file(from, to) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and destination are the same file",
        ));
    }
    fs::copy(from, to)?;
    if preserve {
        if let Ok(metadata) = fs::metadata(from) {
            copy_metadata(&metadata, to)?;
        }
    }
    Ok(())
}

/// Whether `target` resolves inside `source` (guards a directory copy into
/// its own subtree, which would recurse forever).
fn is_inside(source: &Path, target: &Path) -> bool {
    let Ok(source) = fs::canonicalize(source) else {
        return false;
    };
    let resolved = match fs::canonicalize(target) {
        Ok(target) => target,
        Err(_) => {
            let Some(parent) = target.parent() else {
                return false;
            };
            let Ok(parent) = fs::canonicalize(parent) else {
                return false;
            };
            match target.file_name() {
                Some(name) => parent.join(name),
                None => return false,
            }
        }
    };
    resolved.starts_with(&source)
}

/// Recursively copies `from` into `to`.
fn copy_tree(from: &Path, to: &Path, preserve: bool) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            copy_symlink(&source, &target)?;
        } else if file_type.is_dir() {
            copy_tree(&source, &target, preserve)?;
        } else if file_type.is_file() {
            copy_regular_file(&source, &target, preserve)?;
        }
        // Sockets, fifos and device nodes are not reproducible by a plain
        // byte copy; skip them rather than aborting the whole tree.
    }
    // Apply the directory mode after populating it: a read-only source
    // directory must not block writing its children.
    if preserve {
        if let Ok(metadata) = fs::metadata(from) {
            let _ = fs::set_permissions(to, metadata.permissions());
        }
    }
    Ok(())
}

/// Removes `path` recursively, treating a missing path as success.
fn remove_path(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let result = if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Resolves the final destination for `src` copied/moved to `dst`: an
/// existing directory receives the source's base name.
fn destination_target(src: &Path, dst: &Path) -> Result<PathBuf, i64> {
    match fs::metadata(dst) {
        Ok(metadata) if metadata.is_dir() => {
            let Some(name) = src.file_name() else {
                return Err(os_error_message(&format!(
                    "invalid source path '{}'",
                    src.to_string_lossy()
                )));
            };
            Ok(dst.join(name))
        }
        Ok(_) => {
            if fs::metadata(src).map(|meta| meta.is_dir()).unwrap_or(false) {
                Err(os_error_message(&format!(
                    "cannot overwrite non-directory '{}' with directory '{}'",
                    dst.to_string_lossy(),
                    src.to_string_lossy()
                )))
            } else {
                Ok(dst.to_path_buf())
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(dst.to_path_buf()),
        Err(error) => Err(io_error(error, dst)),
    }
}

/// `shutil.COPY_BUFSIZE` on POSIX.
const COPY_BUFSIZE: i64 = 256 * 1024;

/// `shutil.copyfileobj(fsrc, fdst, length=0)`: copies chunks from a readable
/// file-like object into a writable one until `read` reports end of file.
///
/// A zero (or missing) `length` selects `COPY_BUFSIZE`; a negative length is
/// handed to `read`, which then reads until EOF, exactly like CPython. Errors
/// raised by `read`/`write` (including a missing attribute on a non-file
/// operand) propagate unchanged. Returns `None`.
fn copyfileobj(args: &[i64]) -> i64 {
    let Some(source) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "copyfileobj() missing required argument: 'fsrc'",
        );
    };
    let Some(destination) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "copyfileobj() missing required argument: 'fdst'",
        );
    };
    let length = match optional_int(args, 2, "copyfileobj", "length") {
        Ok(Some(length)) if length != 0 => length,
        Ok(_) => COPY_BUFSIZE,
        Err(error) => return error,
    };
    // A length above the tagged-integer range becomes a heap int; root it so
    // the collector keeps it alive across `read` allocations.
    let limit = crate::ops::int_result(length);
    let roots = crate::heap::root_values(&[limit]);
    let result = copyfileobj_chunks(source, destination, limit);
    crate::heap::release_roots(roots);
    result
}

/// Runs the `read`/`write` loop of [`copyfileobj`] with a prepared buffer
/// length.
fn copyfileobj_chunks(source: i64, destination: i64, limit: i64) -> i64 {
    loop {
        let chunk = crate::methods::call(source, b"read".as_ptr(), 4, 1, [limit].as_ptr());
        if exc::pending() {
            return NONE;
        }
        // `read` returned an empty str/bytes: end of stream.
        if !value::truthy(chunk) {
            return NONE;
        }
        // `chunk` is not otherwise reachable, so root it while `write` runs.
        let roots = crate::heap::root_values(&[chunk]);
        let _ = crate::methods::call(destination, b"write".as_ptr(), 5, 1, [chunk].as_ptr());
        crate::heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
    }
}

/// `shutil.copymode(src, dst)`: copy the permission bits without content.
fn copymode(args: &[i64]) -> i64 {
    let source = match required_path(args, 0, "copymode", "src") {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let destination = match required_path(args, 1, "copymode", "dst") {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let permissions = match std::fs::metadata(&source) {
        Ok(metadata) => metadata.permissions(),
        Err(error) => return io_error(error, Path::new(&source)),
    };
    match std::fs::set_permissions(&destination, permissions) {
        Ok(()) => NONE,
        Err(error) => io_error(error, Path::new(&destination)),
    }
}

/// Whether `path` itself (not its target) is a symbolic link.
fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// Applies `metadata`'s access/modification times to `path`.
///
/// `follow == false` updates a symlink itself, which only `utimensat` with
/// `AT_SYMLINK_NOFOLLOW` can do. The path form is used (not a file handle) so
/// a destination the caller cannot open for reading still gets its times set.
#[cfg(unix)]
fn set_path_times(metadata: &fs::Metadata, path: &Path, follow: bool) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let target = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let times = [
        libc::timespec {
            tv_sec: metadata.atime() as libc::time_t,
            tv_nsec: metadata.atime_nsec() as _,
        },
        libc::timespec {
            tv_sec: metadata.mtime() as libc::time_t,
            tv_nsec: metadata.mtime_nsec() as _,
        },
    ];
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    // SAFETY: `target` is a NUL-terminated path and `times` holds exactly the
    // two entries `utimensat` reads; both live for the call.
    let status = unsafe { libc::utimensat(libc::AT_FDCWD, target.as_ptr(), times.as_ptr(), flags) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Non-Unix fallback: the std handle is the only time-setting entry point and
/// it always follows symlinks, so a link's own times are left alone.
#[cfg(not(unix))]
fn set_path_times(metadata: &fs::Metadata, path: &Path, follow: bool) -> io::Result<()> {
    if !follow {
        return Ok(());
    }
    let accessed = metadata.accessed()?;
    let modified = metadata.modified()?;
    let file = fs::File::open(path)?;
    file.set_times(
        fs::FileTimes::new()
            .set_accessed(accessed)
            .set_modified(modified),
    )
}

/// `shutil.copystat(src, dst, *, follow_symlinks=True)`: copy the permission
/// bits and the access/modification times, leaving the contents alone.
///
/// Like CPython, symlinks are followed unless `follow_symlinks` is false *and*
/// both names are links themselves. Times are applied before the mode so a
/// read-only source mode cannot block the timestamp update.
fn copystat(args: &[i64]) -> i64 {
    let source = match required_path(args, 0, "copystat", "src") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let destination = match required_path(args, 1, "copystat", "dst") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let follow_symlinks = match args.get(2).copied() {
        None | Some(NONE) => true,
        Some(argument) => value::truthy(argument),
    };
    let source_path = Path::new(&source);
    let destination_path = Path::new(&destination);
    let follow = follow_symlinks || !(is_symlink(source_path) && is_symlink(destination_path));
    let metadata = match if follow {
        fs::metadata(source_path)
    } else {
        fs::symlink_metadata(source_path)
    } {
        Ok(metadata) => metadata,
        Err(error) => return io_error(error, source_path),
    };
    if let Err(error) = set_path_times(&metadata, destination_path, follow) {
        return io_error(error, destination_path);
    }
    if !follow {
        // `lchmod` does not exist on Linux, so a symlink's own mode cannot be
        // set; CPython warns and continues in the same situation. The times
        // above still land on the link.
        return NONE;
    }
    match fs::set_permissions(destination_path, metadata.permissions()) {
        Ok(()) => NONE,
        Err(error) => io_error(error, destination_path),
    }
}

/// `shutil.copyfile(src, dst)`.
fn copyfile(args: &[i64]) -> i64 {
    let source = match required_path(args, 0, "copyfile", "src") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let destination = match required_path(args, 1, "copyfile", "dst") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let source_path = Path::new(&source);
    let destination_path = Path::new(&destination);
    match fs::metadata(source_path) {
        Ok(metadata) if metadata.is_dir() => {
            return os_error_message(&format!(
                "[Errno 21] Is a directory: '{}'",
                source_path.to_string_lossy()
            ))
        }
        Ok(metadata) if !metadata.is_file() => {
            return os_error_message(&format!(
                "cannot copy special file '{}'",
                source_path.to_string_lossy()
            ))
        }
        Ok(_) => {}
        Err(error) => return io_error(error, source_path),
    }
    if let Some(error) = reject_special_destination(destination_path) {
        return error;
    }
    // CPython checks this before it opens anything, so a file copied onto
    // itself is never truncated.
    if same_file(source_path, destination_path) {
        return same_file_error(&source, &destination);
    }
    match copy_regular_file(source_path, destination_path, false) {
        Ok(()) => value::str_alloc(destination),
        Err(error) => io_error(error, destination_path),
    }
}

/// Shared implementation of `copy` (`preserve == false`) and `copy2`.
fn copy_entry(args: &[i64], function: &str, preserve: bool) -> i64 {
    let source = match required_path(args, 0, function, "src") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let destination = match required_path(args, 1, function, "dst") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let source_path = Path::new(&source);
    let destination_path = Path::new(&destination);
    let metadata = match fs::metadata(source_path) {
        Ok(metadata) => metadata,
        Err(error) => return io_error(error, source_path),
    };
    if !metadata.is_file() && !metadata.is_dir() {
        return os_error_message(&format!(
            "cannot copy special file '{}'",
            source_path.to_string_lossy()
        ));
    }
    let target = match destination_target(source_path, destination_path) {
        Ok(target) => target,
        Err(error) => return error,
    };
    if let Some(error) = reject_special_destination(&target) {
        return error;
    }
    if !metadata.is_dir() && same_file(source_path, &target) {
        // `copy`/`copy2` reach the same-file check through `copyfile`, which
        // raises `SameFileError`.
        return same_file_error(&source, &destination);
    }
    let result = if metadata.is_dir() {
        if is_inside(source_path, &target) {
            return os_error_message(&format!(
                "cannot copy directory '{}' into itself '{}'",
                source_path.to_string_lossy(),
                target.to_string_lossy()
            ));
        }
        copy_tree(source_path, &target, preserve)
    } else {
        copy_regular_file(source_path, &target, preserve)
    };
    match result {
        Ok(()) => value::str_alloc(target.to_string_lossy().into_owned()),
        Err(error) => io_error(error, &target),
    }
}

/// `shutil.rmtree(path, ignore_errors=False)`.
fn rmtree(args: &[i64]) -> i64 {
    let path = match required_path(args, 0, "rmtree", "path") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let ignore_errors = optional_flag(args, 1);
    let path = Path::new(&path);
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return if ignore_errors {
                NONE
            } else {
                io_error(error, path)
            }
        }
        Err(error) => return io_error(error, path),
    };
    if !metadata.is_dir() {
        if ignore_errors {
            return NONE;
        }
        return os_error_message(&format!(
            "[Errno 20] Not a directory: '{}'",
            path.to_string_lossy()
        ));
    }
    match fs::remove_dir_all(path) {
        Ok(()) => NONE,
        Err(_) if ignore_errors => NONE,
        Err(error) => io_error(error, path),
    }
}

/// Cross-device rename failures fall back to copy + delete.
#[cfg(unix)]
fn is_cross_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(18) // EXDEV
}

#[cfg(windows)]
fn is_cross_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
}

#[cfg(not(any(unix, windows)))]
fn is_cross_device(_error: &io::Error) -> bool {
    false
}

/// `shutil.move(src, dst)`.
fn move_entry(args: &[i64]) -> i64 {
    let source = match required_path(args, 0, "move", "src") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let destination = match required_path(args, 1, "move", "dst") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let source_path = Path::new(&source);
    let destination_path = Path::new(&destination);
    let metadata = match fs::symlink_metadata(source_path) {
        Ok(metadata) => metadata,
        Err(error) => return io_error(error, source_path),
    };
    if !metadata.is_file() && !metadata.is_dir() && !metadata.file_type().is_symlink() {
        return os_error_message(&format!(
            "cannot move special file '{}'",
            source_path.to_string_lossy()
        ));
    }
    let target = match destination_target(source_path, destination_path) {
        Ok(target) => target,
        Err(error) => return error,
    };
    match fs::rename(source_path, &target) {
        Ok(()) => return value::str_alloc(target.to_string_lossy().into_owned()),
        Err(error) if !is_cross_device(&error) => return io_error(error, source_path),
        Err(_) => {}
    }
    // Different filesystems: copy the tree/file (with metadata) and remove
    // the source once the copy succeeded.
    let copied = if metadata.is_dir() {
        copy_tree(source_path, &target, true)
    } else if metadata.file_type().is_symlink() {
        copy_symlink(source_path, &target)
    } else {
        copy_regular_file(source_path, &target, true)
    };
    if let Err(error) = copied {
        let _ = remove_path(&target);
        return io_error(error, &target);
    }
    match remove_path(source_path) {
        Ok(()) => value::str_alloc(target.to_string_lossy().into_owned()),
        Err(error) => io_error(error, source_path),
    }
}

// Exception classes

/// Cached `shutil.<name>` exception class deriving directly from `base`.
///
/// The classes are real values — `except shutil.Error`, `raise
/// shutil.SameFileError(...)` and `cls.__bases__` all have to see the hierarchy
/// — so they are built with [`value::class_new`] and cached in the shared
/// registry exactly like `csv.Error` and `socket.gaierror`. The native
/// exception classes are rebuilt per heap generation, so an entry whose direct
/// base is not the base the live generation installed belongs to an earlier
/// runtime initialisation and is replaced; a fresh entry is rooted while the
/// registry publishes it.
fn cached_exception_class(name: &str, base: i64, doc: &str) -> i64 {
    let key = format!("shutil.{name}.class");
    if let Some(class) = crate::core::globals::registry_get(&key) {
        if value::class_mro(class).get(1) == Some(&base) {
            return class;
        }
    }
    if base == NONE && exc::pending() {
        return NONE;
    }
    let class = value::class_new(name.to_string(), base, Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    if !doc.is_empty() {
        let text = value::str_alloc(doc.to_string());
        crate::heap::push_scoped_root(text);
        value::class_set_attr(class, "__doc__".to_string(), text);
    }
    crate::core::globals::registry_set(&key, class);
    crate::heap::release_roots(roots);
    class
}

/// `shutil.Error`: the module's filesystem error, an `OSError` subclass like
/// CPython's (`class Error(OSError)`).
fn error_class() -> i64 {
    cached_exception_class("Error", exc::exception_class(OS_ERROR), "")
}

/// `shutil.SameFileError`: raised when a source and its destination are the
/// same file (`class SameFileError(Error)`).
fn same_file_error_class() -> i64 {
    cached_exception_class(
        "SameFileError",
        error_class(),
        "Raised when source and destination are the same file.",
    )
}

/// `shutil.RegistryError`: a failed registry operation (`class
/// RegistryError(Exception)`).
fn registry_error_class() -> i64 {
    cached_exception_class(
        "RegistryError",
        exc::exception_class(exc::EXCEPTION),
        "Raised when a registry operation with the archiving and unpacking registries fails",
    )
}

/// `shutil.ReadError`: an archive that cannot be read (`class
/// ReadError(OSError)`).
fn read_error_class() -> i64 {
    cached_exception_class(
        "ReadError",
        exc::exception_class(OS_ERROR),
        "Raised when an archive cannot be read",
    )
}

/// `shutil._GiveupOnFastCopy`: the private signal the copy helpers catch to
/// fall back on a plain `read`/`write` loop (`class
/// _GiveupOnFastCopy(Exception)`).
fn giveup_on_fast_copy_class() -> i64 {
    cached_exception_class(
        "_GiveupOnFastCopy",
        exc::exception_class(exc::EXCEPTION),
        "Raised as a signal to fallback on using raw read()/write() file copy when fast-copy functions fail to do so.",
    )
}

/// `shutil.ExecError`: CPython 3.14 has no such class any more.
///
/// `Lib/shutil.py` resolves the name through the module `__getattr__`, which
/// calls `warnings._deprecated("shutil.ExecError", f"{_DEPRECATED_MSG}; it
/// isn't raised by any shutil function.", remove=(3, 16))` and answers the
/// `RuntimeError` class. The message below is that helper's rendering with
/// `name="shutil.ExecError"` and `remove="3.16"`, so a reader that imports the
/// deprecated name sees the same warning and the same class.
fn exec_error_value() -> i64 {
    const MESSAGE: &str = "'shutil.ExecError' is deprecated and slated for removal in \
                           Python 3.16; it isn't raised by any shutil function.";
    crate::modules::warnings::warn_category(MESSAGE, exc::DEPRECATION_WARNING);
    if exc::pending() {
        // A filter turned the warning into an error; the attribute read
        // reports it exactly like the CPython `__getattr__` would.
        return NONE;
    }
    exc::exception_class(exc::RUNTIME_ERROR)
}

/// Raises `class(message)` and returns the dummy value.
fn raise_exception(class: i64, message: &str) -> i64 {
    let text = value::str_alloc(message.to_string());
    let roots = crate::heap::root_values(&[class, text]);
    let instance = crate::builtins::call(class, 1, [text].as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    exc::raise_value(instance)
}

/// Raises `shutil.ReadError(message)` and returns the dummy value.
///
/// This is what `_unpack_zipfile`/`_unpack_tarfile` report for an archive they
/// cannot decode, and what `unpack_archive` raises when no registered format
/// claims the filename.
fn read_error(message: &str) -> i64 {
    raise_exception(read_error_class(), message)
}

/// Raises the `SameFileError` CPython's `copyfile` raises when both names refer
/// to one file: `SameFileError("{src!r} and {dst!r} are the same file")`.
fn same_file_error(source: &str, destination: &str) -> i64 {
    raise_exception(
        same_file_error_class(),
        &format!("'{source}' and '{destination}' are the same file"),
    )
}

/// Materialises the class-valued module attributes `shutil` exposes.
fn constant_module(_module: &str, name: &str) -> Option<i64> {
    Some(match name {
        "Error" => error_class(),
        "SameFileError" => same_file_error_class(),
        "RegistryError" => registry_error_class(),
        "ReadError" => read_error_class(),
        "_GiveupOnFastCopy" => giveup_on_fast_copy_class(),
        "ExecError" => exec_error_value(),
        // `shutil.os`: the imported `os` module, observable as
        // `shutil.os is os`.
        "os" => crate::modules::module_value_by_name("os"),
        _ => return None,
    })
}

// Archive format registry

/// The archiver of one registered format.
///
/// A built-in format has no Python-level function in CPython either: its
/// container is written by `_make_tarball`/`_make_zipfile`, which this module
/// implements natively in [`archive`]. A program-registered format stores the
/// callable itself, exactly like `_ARCHIVE_FORMATS[name]`.
#[derive(Clone, Copy)]
enum Archiver {
    /// A built-in format, written by the runtime.
    Native(ArchiveFormat),
    /// The callable a program registered with `register_archive_format`.
    Callable(i64),
}

/// One `_ARCHIVE_FORMATS` value: `(function, extra_args, description)`.
struct ArchiveFormatEntry {
    /// The archiver function.
    archiver: Archiver,
    /// The `(name, value)` keyword arguments stored with the format, or `None`
    /// when none were supplied. The names stay the registered values (CPython
    /// does not require strings here; a non-string name is rejected when the
    /// archiver is called).
    extra_args: Option<Vec<(i64, i64)>>,
    /// The value `get_archive_formats` reports for the format.
    description: i64,
}

/// The formats CPython's `shutil` registers at import time, with the
/// description `get_archive_formats` reports for each (`zstdtar` is absent:
/// the runtime links no zstd).
const BUILTIN_ARCHIVE_FORMATS: [(&str, &str); 5] = [
    ("tar", "uncompressed tar file"),
    ("gztar", "gzip'ed tar-file"),
    ("zip", "ZIP file"),
    ("bztar", "bzip2'ed tar-file"),
    ("xztar", "xz'ed tar-file"),
];

/// The process-global archive-format registry, mirroring CPython's
/// `_ARCHIVE_FORMATS` ordered dict: `entries` keeps registration order, a
/// repeated name replaces its entry in place, and the built-in formats are
/// installed on first use.
struct ArchiveRegistry {
    /// The heap generation the entries belong to. A program reset drops every
    /// root and the values it referenced, so entries from an older generation
    /// are discarded instead of being dereferenced (see
    /// [`crate::heap::generation`]).
    generation: u64,
    /// Whether the built-in formats are installed for this generation
    /// (`unregister_archive_format` may remove one of them permanently).
    installed: bool,
    /// Registered formats in dict order.
    entries: Vec<(String, ArchiveFormatEntry)>,
}

/// The registry; its values live in Rust memory, so they are rooted
/// explicitly (see [`root_registered_value`]).
static ARCHIVE_FORMATS: LazyLock<Mutex<ArchiveRegistry>> = LazyLock::new(|| {
    Mutex::new(ArchiveRegistry {
        generation: 0,
        installed: false,
        entries: Vec::new(),
    })
});

/// Keeps a registry-owned value reachable for the collector.
///
/// The registry outlives every call and every thread, so it needs a
/// process-wide root: a scoped root ([`crate::heap::root_values`]) is released
/// by the marker of the call that created it, and a persistent root belongs to
/// the registering thread's registration and dies with that thread. A process
/// root is dropped only by a program reset, which also drops the entries above
/// (their generation then differs).
///
/// A removed entry keeps its root: the collector has no per-value release for
/// process roots, so unregistering retains the archiver instead of handing the
/// collector a value that may still be reachable from a copy taken under the
/// registry lock.
fn root_registered_value(value: i64) {
    crate::heap::add_global_root(value);
}

/// Locks the registry, recovering the guard if a previous panic poisoned it,
/// and installs the built-in formats for the current heap generation.
fn archive_registry() -> MutexGuard<'static, ArchiveRegistry> {
    let mut registry = ARCHIVE_FORMATS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let generation = crate::heap::generation();
    if registry.generation != generation {
        // The reset already dropped the roots (and the values they kept); the
        // Rust-side entries must not outlive them.
        registry.entries.clear();
        registry.generation = generation;
        registry.installed = false;
    }
    if !registry.installed {
        registry.installed = true;
        for (name, description) in BUILTIN_ARCHIVE_FORMATS {
            let Some(format) = ArchiveFormat::parse(name) else {
                continue;
            };
            let description = value::str_alloc(description.to_string());
            root_registered_value(description);
            registry.entries.push((
                name.to_string(),
                ArchiveFormatEntry {
                    archiver: Archiver::Native(format),
                    extra_args: None,
                    description,
                },
            ));
        }
    }
    registry
}

/// The archiver and extra keyword arguments of `name`, copied out of the
/// registry.
///
/// The registry lock is not held while the archiver runs: a registered format
/// is ordinary Python code, which may register another format itself.
fn archive_format_lookup(name: &str) -> Option<(Archiver, Vec<(i64, i64)>)> {
    let registry = archive_registry();
    let (_, entry) = registry
        .entries
        .iter()
        .find(|(registered, _)| registered.as_str() == name)?;
    Some((entry.archiver, entry.extra_args.clone().unwrap_or_default()))
}

/// `shutil.register_archive_format(name, function, extra_args=None,
/// description='')`.
///
/// `extra_args` is a sequence of `(name, value)` pairs that are passed as
/// keyword arguments to `function`; a non-sequence, or an element that is not
/// a 2-item sequence, raises the `TypeError` CPython raises.
fn register_archive_format(args: &[i64]) -> i64 {
    let Some(name) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "register_archive_format() missing required argument: 'name'",
        );
    };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "register_archive_format() argument 'name' must be str, not {}",
                value::type_name(name)
            ),
        );
    };
    let Some(function) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "register_archive_format() missing required argument: 'function'",
        );
    };
    if !value::truthy(crate::builtins::callable(function)) {
        // CPython: `raise TypeError('The %s object is not callable' % function)`.
        let rendered = value::to_string(function);
        let rendered = if exc::pending() {
            exc::clear();
            value::type_name(function).to_string()
        } else {
            rendered
        };
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("The {rendered} object is not callable"),
        );
    }
    let extra_args = match args.get(2).copied() {
        // `None` (also the padded slot of an omitted argument) selects no
        // extra arguments, exactly like CPython's `extra_args = []`.
        None | Some(NONE) => None,
        Some(target) => {
            let Some(items) = value::as_tuple(target).or_else(|| value::as_list(target)) else {
                return exc::raise_with_message(TYPE_ERROR, "extra_args needs to be a sequence");
            };
            let mut pairs = Vec::with_capacity(items.len());
            for item in items {
                let pair = value::as_tuple(*item).or_else(|| value::as_list(*item));
                let Some(pair) = pair.filter(|pair| pair.len() == 2) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "extra_args elements are : (arg_name, value)",
                    );
                };
                pairs.push((pair[0], pair[1]));
            }
            Some(pairs)
        }
    };
    let description = match args.get(3).copied() {
        // An omitted `description` is the empty string (the compiler pads the
        // slot with `None`), which is also CPython's default.
        None | Some(NONE) => value::str_alloc(String::new()),
        Some(description) => description,
    };
    {
        let mut registry = archive_registry();
        root_registered_value(function);
        root_registered_value(description);
        if let Some(pairs) = &extra_args {
            for (name, value) in pairs {
                root_registered_value(*name);
                root_registered_value(*value);
            }
        }
        let entry = ArchiveFormatEntry {
            archiver: Archiver::Callable(function),
            extra_args,
            description,
        };
        match registry
            .entries
            .iter_mut()
            .find(|(registered, _)| registered.as_str() == name)
        {
            // A repeated name replaces its entry but keeps its dict position,
            // like `_ARCHIVE_FORMATS[name] = ...`.
            Some((_, existing)) => *existing = entry,
            None => registry.entries.push((name.to_string(), entry)),
        }
    }
    NONE
}

/// `shutil.unregister_archive_format(name)`.
///
/// CPython 3.14.9 removes the dict item (`del`), which reports an unknown name
/// as `KeyError`; this module reports the `ValueError` its public contract
/// documents (`unknown archive format: <name>`).
fn unregister_archive_format(args: &[i64]) -> i64 {
    let Some(name) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "unregister_archive_format() missing required argument: 'name'",
        );
    };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unregister_archive_format() argument 'name' must be str, not {}",
                value::type_name(name)
            ),
        );
    };
    let mut registry = archive_registry();
    let Some(position) = registry
        .entries
        .iter()
        .position(|(registered, _)| registered.as_str() == name)
    else {
        return exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!("unknown archive format: {name}"),
        );
    };
    registry.entries.remove(position);
    NONE
}

/// `shutil.get_archive_formats()`: the `(name, description)` pairs of every
/// registered format, sorted by name.
///
/// CPython builds the pairs in dict order and sorts the resulting list, which
/// orders it by name (names are unique). The list, not the dict, is what the
/// caller sees; both are built here from the registry snapshot.
fn get_archive_formats() -> i64 {
    let mut formats: Vec<(String, i64)> = {
        let registry = archive_registry();
        registry
            .entries
            .iter()
            .map(|(name, entry)| (name.clone(), entry.description))
            .collect()
    };
    formats.sort_by(|left, right| left.0.cmp(&right.0));
    let list = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[list]);
    // The descriptions only live in the registry, which another thread may
    // clear while the list is built: root the snapshot for the whole build.
    let descriptions: Vec<i64> = formats.iter().map(|(_, description)| *description).collect();
    let description_roots = crate::heap::root_values(&descriptions);
    for (name, description) in formats {
        let name = value::str_alloc(name);
        let item_roots = crate::heap::root_values(&[name, description]);
        let pair = value::tuple_new(vec![name, description]);
        crate::heap::release_roots(item_roots);
        let pair_roots = crate::heap::root_values(std::slice::from_ref(&pair));
        crate::container::list_append(list, pair);
        crate::heap::release_roots(pair_roots);
    }
    crate::heap::release_roots(description_roots);
    crate::heap::release_roots(roots);
    list
}

// Unpack format registry

/// The extractor of one registered unpack format.
///
/// A built-in format has no Python-level function in CPython either: its
/// container is unpacked by `_unpack_tarfile`/`_unpack_zipfile`, which this
/// module implements natively in [`archive`]. A program-registered format
/// stores the callable itself, exactly like `_UNPACK_FORMATS[name][1]`.
#[derive(Clone, Copy)]
enum Unpacker {
    /// A built-in format, extracted by the runtime.
    Native(UnpackFormat),
    /// The callable a program registered with `register_unpack_format`.
    Callable(i64),
}

/// The containers the runtime extracts itself.
///
/// One variant serves every tar flavor because CPython registers all of them
/// with `_unpack_tarfile`, which lets `tarfile.open` sniff the compression from
/// the stream instead of from the format name.
#[derive(Clone, Copy)]
enum UnpackFormat {
    Tar,
    Zip,
}

/// One `_UNPACK_FORMATS` value:
/// `(extensions, function, extra_args, description)`.
struct UnpackFormatEntry {
    /// The `extensions` value as registered. CPython stores the sequence
    /// object itself and `get_unpack_formats` reports that same object.
    extensions: i64,
    /// The extensions as plain strings, for the filename-suffix lookup.
    suffixes: Vec<String>,
    /// The extractor.
    unpacker: Unpacker,
    /// The `(name, value)` keyword arguments stored with the format, or `None`
    /// when none were supplied.
    extra_args: Option<Vec<(i64, i64)>>,
    /// The value `get_unpack_formats` reports for the format.
    description: i64,
}

/// The unpack formats CPython's `shutil` registers at import time, in its
/// registration order (`_find_unpack_format` takes the first suffix match, so
/// the order is part of the contract).
///
/// The compression flavors share [`UnpackFormat::Tar`]; `zstdtar` is absent for
/// the same reason `make_archive` has no `zstdtar`: the runtime links no zstd.
const BUILTIN_UNPACK_FORMATS: [(&str, &[&str], UnpackFormat, &str); 5] = [
    ("tar", &[".tar"], UnpackFormat::Tar, "uncompressed tar file"),
    ("zip", &[".zip"], UnpackFormat::Zip, "ZIP file"),
    (
        "gztar",
        &[".tar.gz", ".tgz"],
        UnpackFormat::Tar,
        "gzip'ed tar-file",
    ),
    (
        "bztar",
        &[".tar.bz2", ".tbz2"],
        UnpackFormat::Tar,
        "bzip2'ed tar-file",
    ),
    (
        "xztar",
        &[".tar.xz", ".txz"],
        UnpackFormat::Tar,
        "xz'ed tar-file",
    ),
];

/// The process-global unpack-format registry, mirroring CPython's
/// `_UNPACK_FORMATS` ordered dict: `entries` keeps registration order, a
/// repeated name replaces its entry in place, and the built-in formats are
/// installed on first use.
struct UnpackRegistry {
    /// The heap generation the entries belong to (see [`archive_registry`]).
    generation: u64,
    /// Whether the built-in formats are installed for this generation
    /// (`unregister_unpack_format` may remove one of them permanently).
    installed: bool,
    /// Registered formats in dict order.
    entries: Vec<(String, UnpackFormatEntry)>,
}

/// The registry; its values live in Rust memory, so they are rooted explicitly
/// through the same [`root_registered_value`] the archive registry uses.
static UNPACK_FORMATS: LazyLock<Mutex<UnpackRegistry>> = LazyLock::new(|| {
    Mutex::new(UnpackRegistry {
        generation: 0,
        installed: false,
        entries: Vec::new(),
    })
});

/// Locks the unpack registry, recovering the guard if a previous panic poisoned
/// it, and installs the built-in formats for the current heap generation.
fn unpack_registry() -> MutexGuard<'static, UnpackRegistry> {
    let mut registry = UNPACK_FORMATS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let generation = crate::heap::generation();
    if registry.generation != generation {
        // The reset already dropped the roots (and the values they kept).
        registry.entries.clear();
        registry.generation = generation;
        registry.installed = false;
    }
    if !registry.installed {
        registry.installed = true;
        for (name, suffixes, format, description) in BUILTIN_UNPACK_FORMATS {
            let mut items = Vec::with_capacity(suffixes.len());
            for suffix in suffixes {
                let item = value::str_alloc((*suffix).to_string());
                root_registered_value(item);
                items.push(item);
            }
            let extensions = value::list_new(items);
            root_registered_value(extensions);
            let description = value::str_alloc(description.to_string());
            root_registered_value(description);
            registry.entries.push((
                name.to_string(),
                UnpackFormatEntry {
                    extensions,
                    suffixes: suffixes.iter().map(|suffix| (*suffix).to_string()).collect(),
                    unpacker: Unpacker::Native(format),
                    extra_args: None,
                    description,
                },
            ));
        }
    }
    registry
}

/// The extractor and extra keyword arguments of the format registered as
/// `name`, copied out of the registry.
///
/// The lock is not held while the extractor runs: a registered format is
/// ordinary Python code, which may register another format itself.
fn unpack_format_lookup(name: &str) -> Option<(Unpacker, Vec<(i64, i64)>)> {
    let registry = unpack_registry();
    let (_, entry) = registry
        .entries
        .iter()
        .find(|(registered, _)| registered.as_str() == name)?;
    Some((
        entry.unpacker,
        entry.extra_args.clone().unwrap_or_default(),
    ))
}

/// The extractor and extra keyword arguments of the first registered format
/// whose extensions claim `filename` (CPython's `_find_unpack_format`).
fn unpack_format_find(filename: &str) -> Option<(Unpacker, Vec<(i64, i64)>)> {
    let registry = unpack_registry();
    registry
        .entries
        .iter()
        .find(|(_, entry)| {
            entry
                .suffixes
                .iter()
                .any(|suffix| filename.ends_with(suffix.as_str()))
        })
        .map(|(_, entry)| {
            (
                entry.unpacker,
                entry.extra_args.clone().unwrap_or_default(),
            )
        })
}

/// The extensions of a format registration as plain strings.
///
/// CPython iterates whatever sequence it was given (`for extension in
/// extensions`), and a `str` is a sequence of characters. A member that is not
/// a string can never match a filename suffix, so it is dropped instead of
/// failing the registration.
fn extension_suffixes(extensions: i64) -> Option<Vec<String>> {
    if let Some(text) = value::as_str(extensions) {
        return Some(text.chars().map(|ch| ch.to_string()).collect());
    }
    let items = value::as_tuple(extensions).or_else(|| value::as_list(extensions))?;
    Some(
        items
            .iter()
            .filter_map(|item| value::as_str(*item).map(str::to_string))
            .collect(),
    )
}

/// The `(name, value)` extra-argument pairs of `extra_args`, validated the way
/// `register_archive_format` validates its own.
///
/// CPython stores `extra_args` unchecked and fails when the format is unpacked
/// (`dict(extra_args)`); this module rejects a malformed sequence at
/// registration time, like its archive counterpart.
fn extra_args_pairs(extra_args: i64) -> Result<Option<Vec<(i64, i64)>>, i64> {
    if extra_args == NONE {
        return Ok(None);
    }
    let Some(items) = value::as_tuple(extra_args).or_else(|| value::as_list(extra_args)) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "extra_args needs to be a sequence",
        ));
    };
    let mut pairs = Vec::with_capacity(items.len());
    for item in items {
        let pair = value::as_tuple(*item).or_else(|| value::as_list(*item));
        let Some(pair) = pair.filter(|pair| pair.len() == 2) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "extra_args elements are : (arg_name, value)",
            ));
        };
        pairs.push((pair[0], pair[1]));
    }
    Ok(Some(pairs))
}

/// `shutil.register_unpack_format(name, extensions, function, extra_args=None,
/// description='')`.
///
/// CPython runs `_check_unpack_options` first: no extension may belong to
/// another (or the same) format yet, and `function` must be callable. Both
/// checks precede the registration, so a rejected call leaves the registry
/// untouched.
fn register_unpack_format(args: &[i64]) -> i64 {
    let Some(name) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "register_unpack_format() missing required argument: 'name'",
        );
    };
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "register_unpack_format() argument 'name' must be str, not {}",
                value::type_name(name)
            ),
        );
    };
    let Some(extensions) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "register_unpack_format() missing required argument: 'extensions'",
        );
    };
    let Some(suffixes) = extension_suffixes(extensions) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "register_unpack_format() argument 'extensions' must be a sequence, not {}",
                value::type_name(extensions)
            ),
        );
    };
    let Some(function) = args.get(2).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "register_unpack_format() missing required argument: 'function'",
        );
    };
    {
        // `_check_unpack_options`: every extension must still be free.
        let registry = unpack_registry();
        let conflict = registry.entries.iter().find_map(|(registered, entry)| {
            entry
                .suffixes
                .iter()
                .find(|suffix| suffixes.contains(suffix))
                .map(|suffix| (suffix.clone(), registered.clone()))
        });
        if let Some((extension, registered)) = conflict {
            drop(registry);
            return raise_exception(
                registry_error_class(),
                &format!("{extension} is already registered for \"{registered}\""),
            );
        }
    }
    if !value::truthy(crate::builtins::callable(function)) {
        // CPython: `raise TypeError('The registered function must be a
        // callable')`.
        return exc::raise_with_message(
            TYPE_ERROR,
            "The registered function must be a callable",
        );
    }
    let extra_args = match extra_args_pairs(args.get(3).copied().unwrap_or(NONE)) {
        Ok(pairs) => pairs,
        Err(raised) => return raised,
    };
    let description = match args.get(4).copied() {
        // An omitted `description` is the empty string (the compiler pads the
        // slot with `None`), which is also CPython's default.
        None | Some(NONE) => value::str_alloc(String::new()),
        Some(description) => description,
    };
    {
        let mut registry = unpack_registry();
        root_registered_value(extensions);
        root_registered_value(function);
        root_registered_value(description);
        if let Some(pairs) = &extra_args {
            for (name, value) in pairs {
                root_registered_value(*name);
                root_registered_value(*value);
            }
        }
        let entry = UnpackFormatEntry {
            extensions,
            suffixes,
            unpacker: Unpacker::Callable(function),
            extra_args,
            description,
        };
        match registry
            .entries
            .iter_mut()
            .find(|(registered, _)| registered.as_str() == name)
        {
            // A repeated name replaces its entry but keeps its dict position,
            // like `_UNPACK_FORMATS[name] = ...`.
            Some((_, existing)) => *existing = entry,
            None => registry.entries.push((name.to_string(), entry)),
        }
    }
    NONE
}

/// `shutil.unregister_unpack_format(name)`.
///
/// CPython removes the dict item (`del _UNPACK_FORMATS[name]`), so an unknown
/// name raises `KeyError` carrying that name.
fn unregister_unpack_format(args: &[i64]) -> i64 {
    let Some(name) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "unregister_unpack_format() missing required argument: 'name'",
        );
    };
    if value::as_str(name).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unregister_unpack_format() argument 'name' must be str, not {}",
                value::type_name(name)
            ),
        );
    }
    let mut registry = unpack_registry();
    let position = value::as_str(name).and_then(|name| {
        registry
            .entries
            .iter()
            .position(|(registered, _)| registered.as_str() == name)
    });
    let Some(position) = position else {
        drop(registry);
        return exc::raise_key_error(name);
    };
    registry.entries.remove(position);
    NONE
}

/// `get_unpack_formats()`: the `(name, extensions, description)` triples of
/// every registered format, sorted by name.
fn get_unpack_formats() -> i64 {
    let mut formats: Vec<(String, i64, i64)> = {
        let registry = unpack_registry();
        registry
            .entries
            .iter()
            .map(|(name, entry)| (name.clone(), entry.extensions, entry.description))
            .collect()
    };
    formats.sort_by(|left, right| left.0.cmp(&right.0));
    let list = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[list]);
    // The extensions and descriptions only live in the registry, which another
    // thread may clear while the list is built: root the snapshot.
    let owned: Vec<i64> = formats
        .iter()
        .flat_map(|(_, extensions, description)| [*extensions, *description])
        .collect();
    let owned_roots = crate::heap::root_values(&owned);
    for (name, extensions, description) in formats {
        let name = value::str_alloc(name);
        let item_roots = crate::heap::root_values(&[name, extensions, description]);
        let triple = value::tuple_new(vec![name, extensions, description]);
        crate::heap::release_roots(item_roots);
        let triple_roots = crate::heap::root_values(std::slice::from_ref(&triple));
        crate::container::list_append(list, triple);
        crate::heap::release_roots(triple_roots);
    }
    crate::heap::release_roots(owned_roots);
    crate::heap::release_roots(roots);
    list
}

// unpack_archive

/// `shutil.unpack_archive(filename, extract_dir=None, format=None)`: extracts
/// an archive into `extract_dir` (the current directory by default).
///
/// CPython's two branches are kept apart: an explicit `format` must name a
/// registered format (`ValueError: Unknown unpack format '<name>'`), while a
/// missing one is resolved from the filename's registered extensions and
/// reports `ReadError: Unknown archive format '<filename>'` when no format
/// claims it. The destination directory is created by the extractor as it
/// writes members, exactly like `extractall`.
fn unpack_archive(args: &[i64]) -> i64 {
    let filename = match required_path(args, 0, "unpack_archive", "filename") {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let extract_dir = match optional_path(args, 1, "unpack_archive", "extract_dir") {
        Ok(Some(dir)) => dir,
        Ok(None) => match env::current_dir() {
            Ok(directory) => directory.to_string_lossy().into_owned(),
            Err(error) => return io_error(error, Path::new(".")),
        },
        Err(raised) => return raised,
    };
    let format_name = match optional_text(args, 2, "unpack_archive", "format") {
        Ok(format) => format,
        Err(raised) => return raised,
    };
    let resolved = match format_name {
        Some(name) => match unpack_format_lookup(&name) {
            Some(resolved) => resolved,
            None => {
                return exc::raise_with_message(
                    exc::VALUE_ERROR,
                    &format!("Unknown unpack format '{name}'"),
                )
            }
        },
        None => match unpack_format_find(&filename) {
            Some(resolved) => resolved,
            None => {
                return read_error(&format!("Unknown archive format '{filename}'"));
            }
        },
    };
    run_unpacker(resolved.0, &resolved.1, &filename, &extract_dir)
}

/// Runs one unpack format's extractor with its stored extra arguments.
fn run_unpacker(
    unpacker: Unpacker,
    extra_args: &[(i64, i64)],
    filename: &str,
    extract_dir: &str,
) -> i64 {
    match unpacker {
        Unpacker::Native(format) => {
            let extracted = match format {
                UnpackFormat::Tar => archive::unpack_tar(Path::new(filename), Path::new(extract_dir)),
                UnpackFormat::Zip => archive::unpack_zip(Path::new(filename), Path::new(extract_dir)),
            };
            match extracted {
                Ok(()) => NONE,
                Err(raised) => raised,
            }
        }
        Unpacker::Callable(function) => {
            call_unpacker(function, extra_args, filename, extract_dir)
        }
    }
}

/// Calls a program-registered extractor as `function(filename, extract_dir,
/// **extra_args)`, which is the shape CPython's `unpack_archive` uses and what
/// an unpacker expects (it raises `ReadError` itself when it cannot decode the
/// archive). Its result is discarded: `unpack_archive` returns `None`.
fn call_unpacker(
    function: i64,
    extra_args: &[(i64, i64)],
    filename: &str,
    extract_dir: &str,
) -> i64 {
    // Everything the extractor receives lives only in Rust memory until the
    // call returns, so root it for exactly this call: one marker taken before
    // the first allocation covers every value pushed after it.
    let roots = crate::heap::root_values(&[function]);
    let mut pairs: Vec<i64> = Vec::with_capacity(extra_args.len() * 2);
    for (name, value) in extra_args {
        let Some(name) = value::as_str(*name) else {
            // `func(**kwargs)` in CPython rejects a non-string key with this
            // message.
            crate::heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
        };
        let name = value::str_alloc(name.to_string());
        crate::heap::push_scoped_root(name);
        crate::heap::push_scoped_root(*value);
        pairs.push(name);
        pairs.push(*value);
    }
    let filename = value::str_alloc(filename.to_string());
    crate::heap::push_scoped_root(filename);
    let extract_dir = value::str_alloc(extract_dir.to_string());
    crate::heap::push_scoped_root(extract_dir);
    let argv = [filename, extract_dir];
    crate::builtins::call_kw(
        function,
        argv.len(),
        argv.as_ptr(),
        pairs.len() / 2,
        pairs.as_ptr(),
    );
    crate::heap::release_roots(roots);
    NONE
}

// make_archive

/// The archive formats `make_archive` recognises, mirroring CPython's
/// `_ARCHIVE_FORMATS` table (`zstdtar` is absent: the runtime links no zstd).
#[derive(Clone, Copy)]
enum ArchiveFormat {
    Zip,
    Tar,
    Gztar,
    Bztar,
    Xztar,
}

impl ArchiveFormat {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "zip" => Self::Zip,
            "tar" => Self::Tar,
            "gztar" => Self::Gztar,
            "bztar" => Self::Bztar,
            "xztar" => Self::Xztar,
            _ => return None,
        })
    }

    /// The suffix CPython's formats append to `base_name`.
    fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::Tar => ".tar",
            Self::Gztar => ".tar.gz",
            Self::Bztar => ".tar.bz2",
            Self::Xztar => ".tar.xz",
        }
    }

    /// The compression the tar writer applies (`zip` carries its own).
    fn compression(self) -> archive::Compression {
        match self {
            Self::Zip | Self::Tar => archive::Compression::None,
            Self::Gztar => archive::Compression::Gzip,
            Self::Bztar => archive::Compression::Bzip2,
            Self::Xztar => archive::Compression::Xz,
        }
    }
}

/// `shutil.make_archive(base_name, format, root_dir=None, base_dir=None,
/// verbose=0, dry_run=0, owner=None, group=None, logger=None)`: writes the
/// requested archive and returns its filename.
///
/// CPython implements this wrapper in Python over `tarfile`/`zipfile`; the
/// runtime writes the built-in containers itself (see [`archive`]) and keeps
/// everything the wrapper does around the writer: an unknown `format` raises
/// `ValueError`, `root_dir` must be a directory, `base_dir` defaults to the
/// current directory, `dry_run` skips the write, and the returned name is
/// absolute exactly when `root_dir` was given — the spelling
/// `_make_tarball`/`_make_zipfile` report when they handle `root_dir`
/// themselves and therefore never `chdir`. `verbose` is unused, exactly as
/// CPython's deprecated parameter is.
///
/// The `format` is resolved through the archive-format registry, so a format a
/// program registered runs its own archiver
/// ([`make_callable_archive`]) instead of a built-in writer.
fn make_archive(args: &[i64]) -> i64 {
    let base_name = match required_path(args, 0, "make_archive", "base_name") {
        Ok(name) => name,
        Err(raised) => return raised,
    };
    let format_name = match optional_text(args, 1, "make_archive", "format") {
        Ok(Some(name)) => name,
        Ok(None) => {
            return exc::raise_with_message(
                TYPE_ERROR,
                "make_archive() missing required argument: 'format'",
            )
        }
        Err(raised) => return raised,
    };
    // CPython looks the format up before anything else, so an unknown name
    // wins over a bad `root_dir` (both raise before the archive is written).
    let Some((archiver, extra_args)) = archive_format_lookup(&format_name) else {
        return exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!("unknown archive format '{format_name}'"),
        );
    };
    let root_dir = match optional_path(args, 2, "make_archive", "root_dir") {
        Ok(root) => root,
        Err(raised) => return raised,
    };
    let base_dir = match optional_path(args, 3, "make_archive", "base_dir") {
        Ok(Some(dir)) => dir,
        Ok(None) => ".".to_string(),
        Err(raised) => return raised,
    };
    match archiver {
        Archiver::Native(format) => {
            make_native_archive(format, &base_name, root_dir.as_deref(), &base_dir, args)
        }
        Archiver::Callable(function) => make_callable_archive(
            function,
            &extra_args,
            &base_name,
            root_dir.as_deref(),
            &base_dir,
            args,
        ),
    }
}

/// Writes one of the built-in archives (`zip`, `tar`, `gztar`, `bztar`,
/// `xztar`) with the runtime's own container writer.
fn make_native_archive(
    format: ArchiveFormat,
    base_name: &str,
    root_dir: Option<&str>,
    base_dir: &str,
    args: &[i64],
) -> i64 {
    let dry_run = optional_flag(args, 5);
    let ownership = archive_ownership(args.get(6).copied(), args.get(7).copied());
    // CPython stats `root_dir` first: a non-directory raises
    // `NotADirectoryError(ENOTDIR)` before the archive name is looked at.
    if let Some(root) = root_dir {
        match fs::metadata(root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                let message = format!("[Errno 20] Not a directory: '{root}'");
                return exc::raise_os_error_with_members(
                    &message,
                    i64::from(libc::ENOTDIR),
                    "Not a directory",
                    Some(root),
                );
            }
            Err(error) => return io_error(error, Path::new(root)),
        }
    }
    let archive_name = format!("{base_name}{}", format.extension());
    if dry_run {
        return value::str_alloc(archive_filename(&archive_name, root_dir.is_some()));
    }
    let read_root = match root_dir {
        Some(root) => Path::new(root).join(base_dir),
        None => PathBuf::from(base_dir),
    };
    // The zip format skips the `base_dir` entry when that is the current
    // directory; the tar formats always store `base_dir` as the first member.
    let include_root =
        !matches!(format, ArchiveFormat::Zip) || archive::zip_name(base_dir) != ".";
    let mut entries = Vec::new();
    if let Err(raised) = collect_entries(&read_root, base_dir, include_root, &mut entries) {
        return raised;
    }
    let result = match format {
        ArchiveFormat::Zip => archive::write_zip(Path::new(&archive_name), &entries),
        _ => archive::write_tar(
            Path::new(&archive_name),
            &entries,
            format.compression(),
            &ownership,
        ),
    };
    match result {
        Ok(()) => value::str_alloc(archive_filename(&archive_name, root_dir.is_some())),
        Err(raised) => raised,
    }
}

/// Runs the archiver a program registered for `format`, exactly like CPython's
/// generic branch of `make_archive`.
///
/// CPython calls `func(base_name, base_dir, **kwargs)` where `kwargs` starts as
/// `dry_run`, `logger`, `owner` and `group`, takes the registered extra
/// arguments next (an existing name keeps its position) and gets `root_dir`
/// last — but only when the archiver declares `supports_root_dir`. Any other
/// archiver is called with the process changed into `root_dir` instead, which
/// is why the working directory is restored around the call. The archiver's
/// result is returned unchanged.
fn make_callable_archive(
    function: i64,
    extra_args: &[(i64, i64)],
    base_name: &str,
    root_dir: Option<&str>,
    base_dir: &str,
    args: &[i64],
) -> i64 {
    let dry_run = optional_flag(args, 5);
    let mut keywords: Vec<(String, i64)> = vec![
        ("dry_run".to_string(), args.get(5).copied().unwrap_or(NONE)),
        ("logger".to_string(), args.get(8).copied().unwrap_or(NONE)),
        ("owner".to_string(), args.get(6).copied().unwrap_or(NONE)),
        ("group".to_string(), args.get(7).copied().unwrap_or(NONE)),
    ];
    for (name, value) in extra_args {
        let Some(name) = value::as_str(*name) else {
            // `func(**kwargs)` in CPython rejects a non-string key with this
            // message, so a format registered with `[(1, 2)]` only fails when
            // it is actually used.
            return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
        };
        match keywords
            .iter_mut()
            .find(|(existing, _)| existing.as_str() == name)
        {
            Some(entry) => entry.1 = *value,
            None => keywords.push((name.to_string(), *value)),
        }
    }
    let supports_root_dir = archiver_supports_root_dir(function);
    if exc::pending() {
        return NONE;
    }
    let mut base_name = base_name.to_string();
    // The `root_dir` keyword value, when the archiver accepts it.
    let mut root_keyword: Option<String> = None;
    let mut saved_dir = None;
    if let Some(root) = root_dir {
        match fs::metadata(root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                let message = format!("[Errno 20] Not a directory: '{root}'");
                return exc::raise_os_error_with_members(
                    &message,
                    i64::from(libc::ENOTDIR),
                    "Not a directory",
                    Some(root),
                );
            }
            Err(error) => return io_error(error, Path::new(root)),
        }
        if supports_root_dir {
            // `kwargs['root_dir'] = root_dir`, added after the extra arguments.
            root_keyword = Some(root.to_string());
        } else {
            // CPython makes the name absolute before changing directory, so
            // the archiver still sees the caller's `base_name` spelling.
            base_name = archive_filename(&base_name, true);
            saved_dir = match env::current_dir() {
                Ok(directory) => Some(directory),
                Err(error) => return io_error(error, Path::new(root)),
            };
            if !dry_run {
                if let Err(error) = env::set_current_dir(root) {
                    return io_error(error, Path::new(root));
                }
            }
        }
    }
    // Everything the archiver receives lives only in Rust memory until the call
    // returns, so root it for exactly this call: one marker taken before the
    // first allocation covers every value pushed after it, including the
    // keyword-name strings allocated in the loop.
    let roots = crate::heap::root_values(&[function]);
    let base_name_value = value::str_alloc(base_name);
    crate::heap::push_scoped_root(base_name_value);
    let base_dir_value = value::str_alloc(base_dir.to_string());
    crate::heap::push_scoped_root(base_dir_value);
    if let Some(root) = root_keyword {
        let root = value::str_alloc(root);
        crate::heap::push_scoped_root(root);
        keywords.push(("root_dir".to_string(), root));
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, value) in keywords {
        let name = value::str_alloc(name);
        // `pairs` is Rust memory the collector does not scan: the name must
        // stay rooted while the remaining pairs are allocated.
        crate::heap::push_scoped_root(name);
        crate::heap::push_scoped_root(value);
        pairs.push(name);
        pairs.push(value);
    }
    let argv = [base_name_value, base_dir_value];
    let result = crate::builtins::call_kw(
        function,
        argv.len(),
        argv.as_ptr(),
        pairs.len() / 2,
        pairs.as_ptr(),
    );
    crate::heap::release_roots(roots);
    if let Some(previous) = saved_dir {
        // CPython restores the working directory in a `finally`; a failure to
        // restore must not replace the archiver's own exception.
        if let Err(error) = env::set_current_dir(&previous) {
            if !exc::pending() {
                return io_error(error, &previous);
            }
        }
    }
    result
}

/// Whether a registered archiver declares CPython's `supports_root_dir` flag.
fn archiver_supports_root_dir(function: i64) -> bool {
    const ATTRIBUTE: &str = "supports_root_dir";
    let attribute = crate::methods::getattr(function, ATTRIBUTE.as_ptr(), ATTRIBUTE.len());
    if exc::pending() {
        // CPython's `getattr(func, 'supports_root_dir', False)`: only a missing
        // attribute selects the default, any other failure propagates (the
        // caller returns while it is still pending).
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            exc::clear();
        }
        return false;
    }
    value::truthy(attribute)
}

/// Collects the archive members of `path`, whose archive name is `name`.
///
/// `include_self` stores `path` itself (`tar` always does, `zip` skips a
/// `base_dir` of `.`). Directories are walked in sorted order so two runs over
/// the same tree produce identical archives, and entries without reproducible
/// content (sockets, fifos, device nodes) are skipped the way a byte copy
/// skips them.
fn collect_entries(
    path: &Path,
    name: &str,
    include_self: bool,
    entries: &mut Vec<archive::Entry>,
) -> Result<(), i64> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(error, path))?;
    let file_type = metadata.file_type();
    if !file_type.is_dir() && !file_type.is_file() && !file_type.is_symlink() {
        return Ok(());
    }
    if include_self {
        entries.push(archive::Entry {
            path: path.to_path_buf(),
            name: name.to_string(),
        });
    }
    if !file_type.is_dir() {
        return Ok(());
    }
    let mut children: Vec<PathBuf> = match fs::read_dir(path) {
        Ok(children) => children
            .filter_map(|child| child.ok())
            .map(|child| child.path())
            .collect(),
        Err(error) => return Err(io_error(error, path)),
    };
    children.sort();
    for child in children {
        let Some(child_name) = child
            .file_name()
            .map(|child_name| child_name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let child_arcname = if name.is_empty() {
            child_name
        } else {
            format!("{name}/{child_name}")
        };
        collect_entries(&child, &child_arcname, true, entries)?;
    }
    Ok(())
}

/// Resolves `make_archive`'s `owner`/`group` into the identity a tar header
/// stores.
///
/// An `int` is used as the id. A name is looked up through the native
/// `pwd`/`grp` modules; an unknown name leaves the owner of the file on disk
/// in place, which is what CPython's `_get_uid`/`_get_gid` fall back to after
/// their warning.
fn archive_ownership(owner: Option<i64>, group: Option<i64>) -> archive::Ownership {
    let (uid, uname) = account_identity(owner, "getpwnam", "pw_uid");
    let (gid, gname) = account_identity(group, "getgrnam", "gr_gid");
    archive::Ownership {
        uid,
        gid,
        uname,
        gname,
    }
}

/// Resolves one `owner`/`group` argument: `(id, name)` when it named an
/// account, `(id, None)` for an explicit integer id.
fn account_identity(
    argument: Option<i64>,
    lookup: &str,
    field: &str,
) -> (Option<u32>, Option<String>) {
    let Some(argument) = argument.filter(|argument| *argument != NONE) else {
        return (None, None);
    };
    if let Some(id) = value::as_integer(argument) {
        return match u32::try_from(id) {
            Ok(id) => (Some(id), None),
            Err(_) => (None, None),
        };
    }
    let Some(name) = value::as_str(argument) else {
        return (None, None);
    };
    let record = match lookup {
        "getpwnam" => crate::modules::pwd::call(lookup, &[argument]),
        _ => crate::modules::grp::call(lookup, &[argument]),
    };
    if exc::pending() {
        exc::clear();
        return (None, None);
    }
    match value::instance_attr(record, field).and_then(value::as_integer) {
        Some(id) => match u32::try_from(id) {
            Ok(id) => (Some(id), Some(name.to_string())),
            Err(_) => (None, None),
        },
        None => (None, None),
    }
}

/// The name `make_archive` returns: the caller's spelling, made absolute when
/// `root_dir` was passed (CPython's formats answer `os.path.abspath` then).
fn archive_filename(name: &str, absolute: bool) -> String {
    if !absolute {
        return name.to_string();
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return name.to_string();
    }
    match env::current_dir() {
        Ok(directory) => directory.join(path).to_string_lossy().into_owned(),
        Err(_) => name.to_string(),
    }
}

/// `shutil.ignore_patterns(*patterns)`: a callable that filters directory
/// entries by `fnmatch`-style patterns.
fn ignore_patterns(args: &[i64]) -> i64 {
    let patterns = value::tuple_new(args.to_vec());
    let roots = crate::heap::root_values(std::slice::from_ref(&patterns));
    let filter = value::native_function_new("shutil", "ignore_patterns_filter", 3);
    let result = value::partial_new(filter, vec![patterns]);
    crate::heap::release_roots(roots);
    result
}

/// The callable body: `(patterns, dir, names) -> set(names matching)`.
fn ignore_patterns_filter(args: &[i64]) -> i64 {
    let patterns = args
        .first()
        .copied()
        .and_then(|patterns| value::as_tuple(patterns).or_else(|| value::as_list(patterns)))
        .map(|patterns| patterns.to_vec())
        .unwrap_or_default();
    let names = args
        .get(2)
        .copied()
        .and_then(|names| {
            value::as_list(names)
                .or_else(|| value::as_tuple(names))
                .or_else(|| value::as_set(names))
        })
        .map(|names| names.to_vec())
        .unwrap_or_default();
    let mut matched: Vec<i64> = Vec::new();
    for name in names {
        let Some(text) = value::as_str(name) else {
            continue;
        };
        let skip = patterns.iter().any(|pattern| {
            value::as_str(*pattern).is_some_and(|pattern| glob_match(text, pattern))
        });
        if skip {
            matched.push(name);
        }
    }
    let roots = crate::heap::root_values(&matched);
    let result = value::set_new(matched);
    crate::heap::release_roots(roots);
    result
}

/// `fnmatch` matching for the subset the ignore patterns use (`*`, `?`).
fn glob_match(name: &str, pattern: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    glob_match_at(&name, &pattern, 0, 0)
}

fn glob_match_at(name: &[char], pattern: &[char], mut n: usize, mut p: usize) -> bool {
    while p < pattern.len() {
        match pattern[p] {
            '*' => {
                // Collapse consecutive stars.
                while p + 1 < pattern.len() && pattern[p + 1] == '*' {
                    p += 1;
                }
                if p + 1 == pattern.len() {
                    return true;
                }
                for skip in n..=name.len() {
                    if glob_match_at(name, pattern, skip, p + 1) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if n >= name.len() {
                    return false;
                }
                n += 1;
                p += 1;
            }
            literal => {
                if n >= name.len() || name[n] != literal {
                    return false;
                }
                n += 1;
                p += 1;
            }
        }
    }
    n == name.len()
}

/// `shutil.copytree(src, dst, symlinks=False, ignore=None, ...)`.
fn copytree(args: &[i64]) -> i64 {
    let source = match required_path(args, 0, "copytree", "src") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let destination = match required_path(args, 1, "copytree", "dst") {
        Ok(path) => path,
        Err(error) => return error,
    };
    let ignore = args.get(3).copied().unwrap_or(NONE);
    let dirs_exist_ok = args.get(6).copied().map(value::truthy).unwrap_or(false);
    match copytree_impl(&source, &destination, ignore, dirs_exist_ok) {
        Ok(()) => NONE,
        Err(error) => error,
    }
}

fn copytree_impl(
    source: &str,
    destination: &str,
    ignore: i64,
    dirs_exist_ok: bool,
) -> Result<(), i64> {
    let source_path = Path::new(source);
    let destination_path = Path::new(destination);
    let metadata = fs::symlink_metadata(source_path).map_err(|error| io_error(error, source_path))?;
    if !metadata.is_dir() {
        return Err(os_error_message(&format!(
            "{} is not a directory",
            source_path.to_string_lossy()
        )));
    }
    if destination_path.exists() {
        if !dirs_exist_ok {
            return Err(os_error_message(&format!(
                "destination '{}' already exists",
                destination_path.to_string_lossy()
            )));
        }
    } else if let Err(error) = fs::create_dir_all(destination_path) {
        return Err(io_error(error, destination_path));
    }
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    match fs::read_dir(source_path) {
        Ok(reader) => {
            for entry in reader.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                entries.push((name, entry.path()));
            }
        }
        Err(error) => return Err(io_error(error, source_path)),
    }
    let mut skip: Vec<String> = Vec::new();
    if ignore != NONE {
        let name_values: Vec<i64> = entries
            .iter()
            .map(|(name, _)| value::str_alloc(name.clone()))
            .collect();
        let name_roots = crate::heap::root_values(&name_values);
        let names = value::list_new(name_values);
        crate::heap::release_roots(name_roots);
        let dir_value = value::str_alloc(source.to_string());
        let roots = crate::heap::root_values(&[dir_value, names, ignore]);
        let result = crate::builtins::call(ignore, 2, [dir_value, names].as_ptr());
        crate::heap::release_roots(roots);
        if exc::pending() {
            return Err(NONE);
        }
        if let Some(items) = value::as_list(result)
            .or_else(|| value::as_tuple(result))
            .or_else(|| value::as_set(result))
        {
            for item in items {
                if let Some(name) = value::as_str(*item) {
                    skip.push(name.to_string());
                }
            }
        }
    }
    for (name, path) in entries {
        if skip.iter().any(|skipped| skipped == &name) {
            continue;
        }
        let target = destination_path.join(&name);
        let entry_meta = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => return Err(io_error(error, &path)),
        };
        if entry_meta.is_dir() {
            copytree_impl(
                &path.to_string_lossy(),
                &target.to_string_lossy(),
                ignore,
                true,
            )?;
        } else {
            let source_value = value::str_alloc(path.to_string_lossy().into_owned());
            let target_value = value::str_alloc(target.to_string_lossy().into_owned());
            let roots = crate::heap::root_values(&[source_value, target_value]);
            let _ = copy_entry(&[source_value, target_value], "copy2", true);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(NONE);
            }
        }
    }
    Ok(())
}

/// Dispatches a native `shutil` function.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "which" => which(args),
        "get_terminal_size" => get_terminal_size(args),
        "disk_usage" => disk_usage(args),
        "copyfile" => copyfile(args),
        "copymode" => copymode(args),
        "copystat" => copystat(args),
        "copyfileobj" => copyfileobj(args),
        "copy" => copy_entry(args, "copy", false),
        "copy2" => copy_entry(args, "copy2", true),
        "copytree" => copytree(args),
        "ignore_patterns" => ignore_patterns(args),
        "ignore_patterns_filter" => ignore_patterns_filter(args),
        "rmtree" => rmtree(args),
        "move" => move_entry(args),
        "make_archive" => make_archive(args),
        "register_archive_format" => register_archive_format(args),
        "unregister_archive_format" => unregister_archive_format(args),
        "get_archive_formats" => get_archive_formats(),
        "unpack_archive" => unpack_archive(args),
        "register_unpack_format" => register_unpack_format(args),
        "unregister_unpack_format" => unregister_unpack_format(args),
        "get_unpack_formats" => get_unpack_formats(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'shutil' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch: the central spec declares every parameter this
/// module accepts (`make_archive`'s `root_dir`, `register_archive_format`'s
/// `extra_args`, ...), and the shared binder already moved a named one into
/// its positional slot. A name that reaches this hook is therefore unknown.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("shutil.{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    call(function, args)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant_module: Some(constant_module),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;


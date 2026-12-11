//! `shutil`: filesystem copy/move helpers used by the benchmarks.
//!
//! Only the file-oriented subset is implemented: `which`,
//! `get_terminal_size`, `copyfile`, `copyfileobj`, `copy`, `copy2`, `rmtree`
//! and `move`, plus `copymode`/`copystat` for metadata-only copies and
//! `make_archive` for zip/tar archives (see [`archive`], which writes the
//! containers because the runtime has no `tarfile`/`zipfile`).
//! Path arguments are strings or `pathlib.Path` objects; every other type is
//! rejected with `TypeError`, and filesystem failures surface as `OSError`
//! with Python's `[Errno N] message: 'path'` rendering. `copyfileobj` instead
//! streams between file-like objects through their own `read`/`write`
//! methods, so their errors propagate unchanged.
//!
//! `copy2` preserves permissions (and file access/modification times where
//! the platform exposes them); `copy` copies contents and permissions.
//! Directory copies recurse and reproduce symlinks as symlinks. Special
//! files (sockets, fifos, devices) are rejected by the entry points and
//! skipped while walking a directory, matching `shutil.copytree`'s
//! `ignore_dangling_symlinks`-style tolerance for unsupported entries.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
        Some(arg) => match value::as_path_like(arg) {
            Some(text) => Ok(Some(text.to_string())),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}() argument '{name}' must be str or pathlib.Path, not {}",
                    value::type_name(arg)
                ),
            )),
        },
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
/// runtime writes the container itself (see [`archive`]) and keeps everything
/// the wrapper does around the writer: an unknown `format` raises
/// `ValueError`, `root_dir` must be a directory, `base_dir` defaults to the
/// current directory, the archive's parent directory is created, `dry_run`
/// skips the write, and the returned name is absolute exactly when `root_dir`
/// was given — the spelling `_make_tarball`/`_make_zipfile` report when they
/// handle `root_dir` themselves and therefore never `chdir`. `verbose` is
/// unused, exactly as CPython's deprecated parameter is.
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
    let Some(format) = ArchiveFormat::parse(&format_name) else {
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
    let dry_run = optional_flag(args, 5);
    let ownership = archive_ownership(args.get(6).copied(), args.get(7).copied());
    // CPython stats `root_dir` first: a non-directory raises
    // `NotADirectoryError(ENOTDIR)` before the archive name is looked at.
    if let Some(root) = root_dir.as_deref() {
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
    let read_root = match root_dir.as_deref() {
        Some(root) => Path::new(root).join(&base_dir),
        None => PathBuf::from(&base_dir),
    };
    // The zip format skips the `base_dir` entry when that is the current
    // directory; the tar formats always store `base_dir` as the first member.
    let include_root =
        !matches!(format, ArchiveFormat::Zip) || archive::zip_name(&base_dir) != ".";
    let mut entries = Vec::new();
    if let Err(raised) = collect_entries(&read_root, &base_dir, include_root, &mut entries) {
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
        "rmtree" => rmtree(args),
        "move" => move_entry(args),
        "make_archive" => make_archive(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'shutil' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;


//! `os` and `os.path`: process, filesystem, descriptor and environment
//! primitives.
//!
//! One directory owns both spellings. `posix`/`posixpath` reach this
//! implementation through the alias table; `ntpath` shares every member
//! except `splitroot`, which keeps the Windows grammar in [`ntpath_splitroot`].

use std::borrow::Cow;

use super::ModuleDef;
use super::*;

/// Additional `os.open` flags. The static `os` spec declares the core eight;
/// the rest are the C library values this build links against, so a caller
/// passing them to `os.open` gets the descriptor the kernel would create.
fn os_flag_constant(name: &str) -> Option<i64> {
    if name == "linesep" {
        return Some(value::str_from_bytes(b"\n"));
    }
    Some(encode_int(match name {
        "O_EXCL" => libc::O_EXCL as i64,
        "O_NOFOLLOW" => libc::O_NOFOLLOW as i64,
        "O_DIRECTORY" => libc::O_DIRECTORY as i64,
        "O_SYNC" => libc::O_SYNC as i64,
        "O_DSYNC" => libc::O_DSYNC as i64,
        "O_ASYNC" => libc::O_ASYNC as i64,
        "O_NONBLOCK" | "O_NDELAY" => libc::O_NONBLOCK as i64,
        "O_ACCMODE" => (libc::O_RDONLY | libc::O_WRONLY | libc::O_RDWR) as i64,
        // POSIX has no binary/text distinction; the constant exists so code
        // that passes it unconditionally (CPython's `_pyio`) still compiles.
        "O_BINARY" => 0,
        "SEEK_DATA" => 3,
        "SEEK_HOLE" => 4,
        _ => return None,
    }))
}

/// `os.path`'s path-flavour constants. `os.path` on POSIX follows the same
/// separator rules as `os`; `altsep` is `None` and `extsep` is `.`.
fn os_path_constant(name: &str) -> Option<i64> {
    Some(match name {
        "sep" => {
            let sep = if cfg!(windows) { "\\" } else { "/" };
            value::str_from_bytes(sep.as_bytes())
        }
        "altsep" => {
            if cfg!(windows) {
                value::str_from_bytes(b"/")
            } else {
                NONE
            }
        }
        "pathsep" => {
            let pathsep = if cfg!(windows) { ";" } else { ":" };
            value::str_from_bytes(pathsep.as_bytes())
        }
        "extsep" => value::str_from_bytes(b"."),
        "curdir" => value::str_from_bytes(b"."),
        "pardir" => value::str_from_bytes(b".."),
        // POSIX filenames are byte strings decoded as UTF-8 with
        // `surrogateescape`, so arbitrary Unicode names are supported.
        // CPython on POSIX reports False: PEP 529 removed the locale-codec
        // dependency, but the flag kept its historical value.
        "supports_unicode_filenames" => value::FALSE,
        // CPython 3.14's `os.path.ALLOW_MISSING`: a unique sentinel that
        // `pathlib` passes to distinguish "argument omitted" from an explicit
        // `None`. It is a cached instance so identity comparisons hold across
        // `os.path`/`posixpath`/`ntpath` spellings.
        "ALLOW_MISSING" => os_path_allow_missing(),
        _ => return None,
    })
}

/// Cached `os.path.ALLOW_MISSING` sentinel.
fn os_path_allow_missing() -> i64 {
    const KEY: &str = "os.path.ALLOW_MISSING";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let class = value::class_new("ALLOW_MISSING".to_string(), NONE, Vec::new());
    let class_roots = heap::root_values(&[class]);
    let sentinel = value::instance_new(class);
    let sentinel_roots = heap::root_values(&[sentinel]);
    globals::registry_set(KEY, sentinel);
    heap::release_roots(sentinel_roots);
    heap::release_roots(class_roots);
    sentinel
}

// __future__

/// `__future__._Feature.__init__(optionalRelease, mandatoryRelease,
/// compiler_flag)`: CPython's release-record class carries the three
/// attributes the standard library reads (`codeop`/`doctest` use
/// `compiler_flag`).
/// `os.environ`: the process environment as a stable mapping.
///
/// CPython returns one live mapping; test helpers such as
/// `test.support.os_helper.EnvironmentVarGuard` keep that object and mutate
/// it. Hydro keeps a cached dict so repeated reads share identity and a
/// mutation made through `os.environ` is visible to later reads (the
/// `putenv`/`unsetenv` operations update the same dict).
fn environ_dict() -> i64 {
    const KEY: &str = "os.environ";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let dict = value::dict_new(Vec::new());
    let roots = crate::heap::root_values(&[dict]);
    for (name, contents) in std::env::vars_os() {
        let key = value::str_alloc(name.to_string_lossy().into_owned());
        let item = value::str_alloc(contents.to_string_lossy().into_owned());
        if let Some(mut entries) = value::dict_pairs_mut(dict) {
            entries.set(key, item);
        }
        crate::heap::write_barrier_edge(dict, key);
        crate::heap::write_barrier_edge(dict, item);
    }
    crate::heap::release_roots(roots);
    globals::registry_set(KEY, dict);
    dict
}

/// `os._Environ`: the type CPython gives `os.environ`.
///
/// Hydro's `os.environ` is a plain dict (programs mutate it directly), so this
/// class exists for the type markers that name it (rich's `pretty` keys its
/// brace table by `os._Environ`).
fn environ_class() -> i64 {
    const KEY: &str = "os._Environ.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let class = value::class_new("_Environ".to_string(), NONE, Vec::new());
    globals::registry_set(KEY, class);
    class
}

/// Looks up `name` in the cached `os.environ` mapping, if it was materialised.
fn environ_cached_get(name: &str) -> Option<i64> {
    let dict = globals::registry_get("os.environ")?;
    value::as_dict(dict)?
        .iter()
        .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item))
}

/// The `os.environ` view of `name`: `Some(None)` when the mapping is
/// materialised but the name is absent (callers must not fall back to the raw
/// process environment), `None` when the mapping was never materialised.
///
/// Programs mutate the cached dict directly (`EnvironmentVarGuard` does), so
/// native helpers that read the environment (`getenv`, `expanduser`) must
/// consult it before the process environment.
fn environ_mapping_get(name: &str) -> Option<Option<i64>> {
    let dict = globals::registry_get("os.environ")?;
    let pairs = value::as_dict(dict)?;
    Some(
        pairs
            .iter()
            .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item)),
    )
}

/// Updates the cached `os.environ` mapping after a process-environment change.
fn environ_cached_set(name: &str, item: Option<i64>) {
    let Some(dict) = globals::registry_get("os.environ") else {
        return;
    };
    let Some(mut entries) = value::dict_pairs_mut(dict) else {
        return;
    };
    let key = value::str_alloc(name.to_string());
    match item {
        Some(item) => {
            entries.set(key, item);
        }
        None => {
            entries.remove(key);
        }
    }
}

/// Raw bytes of an `OsStr` on this platform.
fn os_os_str_bytes(text: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        text.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        text.to_string_lossy().into_owned().into_bytes()
    }
}

/// Fresh dict for `os.environb`: the process environment with raw `bytes`
/// keys and values, mirroring [`environ_dict`].
fn environb_dict() -> i64 {
    let dict = value::dict_new(Vec::new());
    for (name, contents) in std::env::vars_os() {
        let key = value::bytes_new(os_os_str_bytes(&name));
        let item = value::bytes_new(os_os_str_bytes(&contents));
        if let Some(mut entries) = value::dict_pairs_mut(dict) {
            entries.set(key, item);
        }
        crate::heap::write_barrier_edge(dict, key);
        crate::heap::write_barrier_edge(dict, item);
    }
    dict
}

// random

/// Payload of an instance's `__fspath__()` result.
enum FspathPayload {
    Text(String),
    Bytes(Vec<u8>),
}

/// Resolves a path-like instance through `os.fspath`.
///
/// Only objects that actually define a `__fspath__` method are asked, so an
/// arbitrary instance keeps the caller's own `TypeError` wording. `None` means
/// the argument is not such an object, or `__fspath__` raised (the exception is
/// then pending).
fn os_instance_fspath(argument: i64) -> Option<FspathPayload> {
    let instance = value::as_instance(argument)?;
    if !matches!(
        value::class_lookup(instance.class, "__fspath__"),
        Some(value::ClassEntry::Method(..))
    ) {
        return None;
    }
    let resolved = os_fspath(argument);
    if exc::pending() {
        return None;
    }
    if let Some(text) = value::as_str(resolved) {
        return Some(FspathPayload::Text(text.to_string()));
    }
    value::as_bytes(resolved).map(|bytes| FspathPayload::Bytes(bytes.to_vec()))
}

fn os_path_arg(function: &str, arg: i64) -> Option<Cow<'static, str>> {
    if let Some(text) = value::as_str(arg) {
        return Some(Cow::Borrowed(text));
    }
    if let Some(path) = value::as_path(arg) {
        return Some(Cow::Borrowed(path.path()));
    }
    if let Some(FspathPayload::Text(text)) = os_instance_fspath(arg) {
        return Some(Cow::Owned(text));
    }
    if exc::pending() {
        return None;
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{}() argument must be a path string, not {}",
            function,
            value::type_name(arg)
        ),
    );
    None
}

/// Lexically normalises an absolute path: drops `.` components and resolves
/// `..` without touching the filesystem (like `os.path.normpath`).
fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            std::path::Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            std::path::Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// `posixpath.basename` semantics: the text after the last separator,
/// including the empty result for a trailing separator.
fn path_basename(path: &str) -> String {
    match path.rfind(std::path::MAIN_SEPARATOR) {
        Some(index) => path[index + 1..].to_string(),
        None => path.to_string(),
    }
}

/// `posixpath.dirname` semantics: the text up to the last separator with
/// trailing separators removed, except for a pure root.
fn path_dirname(path: &str) -> String {
    let separator = std::path::MAIN_SEPARATOR;
    let Some(index) = path.rfind(separator) else {
        return String::new();
    };
    let head = &path[..=index];
    if head.chars().all(|ch| ch == separator) {
        return head.to_string();
    }
    head.trim_end_matches(separator).to_string()
}

/// Splits a trailing extension. A leading dot in the file name is part of the
/// name, and a trailing dot is an (empty) extension, like `os.path.splitext`.
fn path_splitext(path: &str) -> (String, String) {
    let separator = std::path::MAIN_SEPARATOR;
    let start = path.rfind(separator).map_or(0, |index| index + 1);
    let Some(dot) = path[start..].rfind('.') else {
        return (path.to_string(), String::new());
    };
    if dot == 0 {
        return (path.to_string(), String::new());
    }
    let cut = start + dot;
    (path[..cut].to_string(), path[cut..].to_string())
}

/// `posixpath.basename` for raw path bytes.
fn path_basename_bytes(path: &[u8]) -> Vec<u8> {
    let separator = std::path::MAIN_SEPARATOR as u8;
    match path.iter().rposition(|byte| *byte == separator) {
        Some(index) => path[index + 1..].to_vec(),
        None => path.to_vec(),
    }
}

/// `posixpath.dirname` for raw path bytes.
fn path_dirname_bytes(path: &[u8]) -> Vec<u8> {
    let separator = std::path::MAIN_SEPARATOR as u8;
    let Some(index) = path.iter().rposition(|byte| *byte == separator) else {
        return Vec::new();
    };
    let head = &path[..=index];
    if head.iter().all(|byte| *byte == separator) {
        return head.to_vec();
    }
    let end = head
        .iter()
        .rposition(|byte| *byte != separator)
        .map_or(0, |index| index + 1);
    head[..end].to_vec()
}

/// `posixpath.splitext` for raw path bytes.
fn path_splitext_bytes(path: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let separator = std::path::MAIN_SEPARATOR as u8;
    let start = path
        .iter()
        .rposition(|byte| *byte == separator)
        .map_or(0, |index| index + 1);
    let Some(dot) = path[start..].iter().rposition(|byte| *byte == b'.') else {
        return (path.to_vec(), Vec::new());
    };
    if dot == 0 {
        return (path.to_vec(), Vec::new());
    }
    let cut = start + dot;
    (path[..cut].to_vec(), path[cut..].to_vec())
}

/// Builds an `os.path` result from raw bytes, restoring the operand flavour.
fn os_path_bytes_result(bytes_mode: bool, bytes: Vec<u8>) -> i64 {
    if bytes_mode {
        return value::bytes_new(bytes);
    }
    match String::from_utf8(bytes) {
        Ok(text) => value::str_alloc(text),
        Err(error) => value::str_alloc(String::from_utf8_lossy(error.as_bytes()).into_owned()),
    }
}

/// `os.path.join`: joins components under `posixpath` rules, preserving the
/// first operand's `str`/`bytes` type (mixing the two raises `TypeError`).
/// `site.makepath` reaches it directly to build a site-path candidate.
pub(crate) fn os_path_join(args: &[i64]) -> i64 {
    if args.is_empty() {
        return value::str_alloc(String::new());
    }
    let Some(first) = os_path_operand_compat("join", args[0]) else {
        return NONE;
    };
    let bytes_mode = matches!(first, OsPathOperand::Bytes(_));
    let mut joined = match first {
        OsPathOperand::Text(path) => path.as_bytes().to_vec(),
        OsPathOperand::Bytes(path) => path,
    };
    let separator = std::path::MAIN_SEPARATOR as u8;
    for arg in &args[1..] {
        let Some(part) = os_path_operand_compat("join", *arg) else {
            return NONE;
        };
        let (part, absolute) = match part {
            OsPathOperand::Text(path) => {
                if bytes_mode {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "Can't mix strings and bytes in path components",
                    );
                }
                (
                    path.as_bytes().to_vec(),
                    std::path::Path::new(path.as_ref()).is_absolute(),
                )
            }
            OsPathOperand::Bytes(path) => {
                if !bytes_mode {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "Can't mix strings and bytes in path components",
                    );
                }
                let absolute = path.first() == Some(&separator);
                (path, absolute)
            }
        };
        if absolute {
            joined.clear();
            joined.extend_from_slice(&part);
        } else if joined.is_empty() {
            joined.extend_from_slice(&part);
        } else {
            if joined.last() != Some(&separator) {
                joined.push(separator);
            }
            joined.extend_from_slice(&part);
        }
    }
    os_path_bytes_result(bytes_mode, joined)
}

/// `os.path.basename`: the text after the last separator, preserving the
/// operand's `str`/`bytes` type.
fn os_path_basename(arg: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("basename", arg) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => value::str_alloc(path_basename(&path)),
        OsPathOperand::Bytes(path) => value::bytes_new(path_basename_bytes(&path)),
    }
}

/// `os.path.dirname`: the path up to the last separator, preserving the
/// operand's `str`/`bytes` type.
fn os_path_dirname(arg: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("dirname", arg) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => value::str_alloc(path_dirname(&path)),
        OsPathOperand::Bytes(path) => value::bytes_new(path_dirname_bytes(&path)),
    }
}

fn os_path_predicate(function: &str, value: i64, accept: fn(&std::fs::Metadata) -> bool) -> i64 {
    let Some(path) = os_path_pathbuf(function, value) else {
        return NONE;
    };
    match std::fs::metadata(path) {
        Ok(metadata) if accept(&metadata) => TRUE,
        Ok(_) => FALSE,
        Err(_) => FALSE,
    }
}

/// A path operand as an OS `PathBuf`, preserving raw `bytes` (never decoded).
fn os_path_pathbuf(function: &str, arg: i64) -> Option<PathBuf> {
    let operand = os_path_operand_compat(function, arg)?;
    Some(match operand {
        OsPathOperand::Text(path) => PathBuf::from(path.as_ref()),
        OsPathOperand::Bytes(path) => PathBuf::from(os_string_from_bytes(&path)),
    })
}

/// `os.path.getsize(filename)`: `os.stat(filename).st_size` as an integer.
fn os_path_getsize(value: i64) -> i64 {
    let Some(path) = os_path_pathbuf("getsize", value) else {
        return NONE;
    };
    match std::fs::metadata(&path) {
        Ok(metadata) => stat_int(i128::from(metadata.len())),
        Err(error) => os_stat_error(error, &path.to_string_lossy()),
    }
}

/// `os.path.getmtime`/`getatime`/`getctime`: the matching `os.stat` timestamp
/// as seconds since the Unix epoch. The platform accessor decides which field
/// is read; a metadata error raises the same OSError as `os.stat`.
fn os_path_gettime(
    function: &str,
    value: i64,
    field: fn(&std::fs::Metadata) -> std::io::Result<SystemTime>,
) -> i64 {
    let Some(path) = os_path_pathbuf(function, value) else {
        return NONE;
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => return os_stat_error(error, &path.to_string_lossy()),
    };
    let time = match field(&metadata) {
        Ok(time) => time,
        Err(error) => return os_stat_error(error, &path.to_string_lossy()),
    };
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        // A timestamp before the epoch is negative; `Duration` cannot carry
        // the sign, so subtract it explicitly.
        Err(error) => -error.duration().as_secs_f64(),
    };
    value::float_new(seconds)
}

/// `os.path.isabs(path)`: whether the path is absolute under POSIX rules
/// (a leading separator). A `TypeError` is pending for non-path arguments.
fn os_path_isabs(value: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("isabs", value) else {
        return NONE;
    };
    let absolute = match operand {
        OsPathOperand::Text(path) => std::path::Path::new(path.as_ref()).is_absolute(),
        OsPathOperand::Bytes(path) => path.first() == Some(&(std::path::MAIN_SEPARATOR as u8)),
    };
    if absolute {
        TRUE
    } else {
        FALSE
    }
}

/// `os.path.abspath(path)`: the absolute spelling, resolved against the
/// current directory. Also reached by `site.makepath`, which normalizes site
/// paths through the `os.path` helpers.
pub(crate) fn os_path_abspath(value: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("abspath", value) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => {
            let path = std::path::Path::new(path.as_ref());
            let absolute = if path.is_absolute() {
                path.to_path_buf()
            } else {
                match std::env::current_dir() {
                    Ok(cwd) if path.as_os_str().is_empty() => cwd,
                    Ok(cwd) => cwd.join(path),
                    Err(error) => return os_syscall_error("abspath", error, None),
                }
            };
            value::str_alloc(normalize_path(&absolute).to_string_lossy().into_owned())
        }
        OsPathOperand::Bytes(path) => value::bytes_new(posix_abspath_bytes(&path)),
    }
}

/// `posixpath.abspath` for a raw-path-bytes operand: join with the current
/// directory when relative, then normalize lexically. The result keeps the
/// operand's `bytes` flavour.
fn posix_abspath_bytes(path: &[u8]) -> Vec<u8> {
    let mut absolute = path.to_vec();
    if path.first() != Some(&b'/') {
        let Ok(cwd) = std::env::current_dir() else {
            return posix_normpath_bytes(path);
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut joined = cwd.as_os_str().as_bytes().to_vec();
            if !absolute.is_empty() {
                if joined.last() != Some(&b'/') {
                    joined.push(b'/');
                }
                joined.extend_from_slice(&absolute);
            }
            absolute = joined;
        }
        #[cfg(not(unix))]
        {
            let mut joined = cwd.to_string_lossy().into_owned().into_bytes();
            if !absolute.is_empty() {
                if joined.last() != Some(&b'/') {
                    joined.push(b'/');
                }
                joined.extend_from_slice(&absolute);
            }
            absolute = joined;
        }
    }
    posix_normpath_bytes(&absolute)
}

fn os_path_split_pair(value: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("split", value) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => value::tuple_new(vec![
            value::str_alloc(path_dirname(&path)),
            value::str_alloc(path_basename(&path)),
        ]),
        OsPathOperand::Bytes(path) => value::tuple_new(vec![
            value::bytes_new(path_dirname_bytes(&path)),
            value::bytes_new(path_basename_bytes(&path)),
        ]),
    }
}

fn os_path_splitext_pair(value: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("splitext", value) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => {
            let (root, extension) = path_splitext(&path);
            value::tuple_new(vec![value::str_alloc(root), value::str_alloc(extension)])
        }
        OsPathOperand::Bytes(path) => {
            let (root, extension) = path_splitext_bytes(&path);
            value::tuple_new(vec![value::bytes_new(root), value::bytes_new(extension)])
        }
    }
}

/// `os.path.normcase(path)`: on POSIX this is the identity (CPython's
/// `posixpath.normcase` returns the path unchanged). `site.makepath` reports
/// the normalized spelling as the second element of its 2-tuple.
pub(crate) fn os_path_normcase(value: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("normcase", value) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => value::str_alloc(path.to_string()),
        OsPathOperand::Bytes(path) => value::bytes_new(path),
    }
}

/// Borrows a path operand for the `os.path` functions that follow CPython's
/// `str`/`bytes` split: `bytes` stays raw, everything path-like is text.
enum OsPathOperand {
    Text(Cow<'static, str>),
    Bytes(Vec<u8>),
}

/// The cached `os.PathLike` class.
///
/// `isinstance(obj, os.PathLike)` must hold for any class defining
/// `__fspath__` (CPython's `PathLike.__subclasshook__`), so the class value has
/// to be stable across reads for [`is_pathlike_class`] to recognise it.
pub(crate) fn pathlike_class() -> i64 {
    const KEY: &str = "os.PathLike.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__class_getitem__".to_string(),
            value::function_new(
                pathlike_class_getitem_entry as *const () as usize,
                2,
                "__class_getitem__".to_string(),
            ),
            hydro_ir::MethodKind::Classmethod,
        ),
        // `os.PathLike.register(PurePath)`: membership is structural (any
        // class with `__fspath__` is a PathLike), so the ABC registration is a
        // no-op that only needs to exist.
        (
            "register".to_string(),
            value::function_new(
                pathlike_register_entry as *const () as usize,
                2,
                "register".to_string(),
            ),
            hydro_ir::MethodKind::Classmethod,
        ),
    ];
    let class = value::class_new_full("PathLike".to_string(), NONE, methods, Vec::new());
    globals::registry_set(KEY, class);
    class
}

/// Whether `class` is the cached `os.PathLike` value.
pub(crate) fn is_pathlike_class(class: i64) -> bool {
    class == pathlike_class()
}

/// Whether `class` (or an ancestor) defines `__fspath__`, the structural part
/// of CPython's `os.PathLike.__subclasshook__`.
pub(crate) fn class_has_fspath(class: i64) -> bool {
    value::class_lookup(class, "__fspath__").is_some()
}

/// `os.PathLike.__class_getitem__`: the annotation-only parameterization is
/// erased, so the owner class is returned like Hydro's `collections.abc` ABCs.
extern "C" fn pathlike_class_getitem_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return NONE;
    }
    // SAFETY: the class hook is invoked with its checked arity (owner, index).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    args[0]
}

/// `os.PathLike.register(subclass)`: returns the registered class, like
/// `ABCMeta.register` (membership is structural through `__fspath__`).
extern "C" fn pathlike_register_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return NONE;
    }
    // SAFETY: the class hook is invoked with its checked arity (owner, class).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    args[1]
}

/// Shared implementation of the two operand helpers. `full_message` selects
/// CPython's `os.PathLike` wording; the compatibility spelling is used by the
/// functions that historically reported `"<name>() argument must be a path
/// string, not <type>"`.
fn os_path_operand_impl(function: &str, arg: i64, full_message: bool) -> Option<OsPathOperand> {
    if let Some(text) = value::as_str(arg) {
        return Some(OsPathOperand::Text(Cow::Borrowed(text)));
    }
    // `os.fspath` rejects `bytearray`, so a path operand is either a pure
    // `bytes` object or a path-like value.
    if let Some(bytes) = os_bytes_operand(arg) {
        return Some(OsPathOperand::Bytes(bytes));
    }
    if let Some(path) = value::as_path(arg) {
        return Some(OsPathOperand::Text(Cow::Borrowed(path.path())));
    }
    match os_instance_fspath(arg) {
        Some(FspathPayload::Text(text)) => return Some(OsPathOperand::Text(Cow::Owned(text))),
        Some(FspathPayload::Bytes(bytes)) => return Some(OsPathOperand::Bytes(bytes)),
        None if exc::pending() => return None,
        None => {}
    }
    let message = if full_message {
        format!(
            "{}() argument must be str, bytes or os.PathLike object, not {}",
            function,
            value::type_name(arg)
        )
    } else {
        format!(
            "{}() argument must be a path string, not {}",
            function,
            value::type_name(arg)
        )
    };
    exc::raise_with_message(TYPE_ERROR, &message);
    None
}

/// Converts an `os.path` argument into the operand flavour CPython preserves.
///
/// On failure a `TypeError` is pending and `None` is returned.
fn os_path_operand(function: &str, arg: i64) -> Option<OsPathOperand> {
    os_path_operand_impl(function, arg, true)
}

/// [`os_path_operand`] for the functions that historically reported
/// `"<name>() argument must be a path string, not <type>"`; the wording is
/// preserved while `bytes` and path-like operands are now accepted.
fn os_path_operand_compat(function: &str, arg: i64) -> Option<OsPathOperand> {
    os_path_operand_impl(function, arg, false)
}

/// `posixpath.normpath` for raw path bytes: purely lexical, so it never
/// touches the filesystem.
///
/// Every separator run collapses to one, `.` components disappear and `..`
/// removes the preceding component when there is one to remove. A leading
/// `//` is preserved (POSIX leaves exactly-two-slash paths
/// implementation-defined), while `///` and longer runs collapse to `/`.
fn posix_normpath_bytes(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return b".".to_vec();
    }
    let (slashes, rest) = if path.starts_with(b"//") && path.get(2) != Some(&b'/') {
        (2usize, &path[2..])
    } else if path.starts_with(b"/") {
        (1usize, &path[1..])
    } else {
        (0usize, path)
    };
    let mut components: Vec<&[u8]> = Vec::new();
    for component in rest.split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            // A leading `..` in a relative path and a `..` after another `..`
            // are kept; an absolute path absorbs any excess `..` at its root.
            if (slashes == 0 && components.is_empty())
                || components.last().is_some_and(|last| *last == b"..")
            {
                components.push(component);
            } else if !components.is_empty() {
                components.pop();
            }
            continue;
        }
        components.push(component);
    }
    let mut normalized = Vec::with_capacity(path.len());
    normalized.extend(std::iter::repeat_n(b'/', slashes));
    for (index, component) in components.iter().enumerate() {
        if index > 0 {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(component);
    }
    if normalized.is_empty() {
        normalized.push(b'.');
    }
    normalized
}

/// `os.path.normpath(path)`: lexical POSIX normalisation, returning `bytes`
/// for a `bytes` operand and `str` otherwise.
fn os_path_normpath(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("normpath", arg) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => {
            let normalized = posix_normpath_bytes(path.as_bytes());
            // Normalisation only inserts/removes ASCII separators and dots,
            // so a valid UTF-8 operand stays valid.
            match String::from_utf8(normalized) {
                Ok(text) => value::str_alloc(text),
                Err(error) => {
                    value::str_alloc(String::from_utf8_lossy(error.as_bytes()).into_owned())
                }
            }
        }
        OsPathOperand::Bytes(path) => value::bytes_new(posix_normpath_bytes(&path)),
    }
}

/// `os.path.splitdrive(path)`: POSIX has no drive concept, so the drive is
/// always empty and the path is returned unchanged in the operand's flavour.
fn os_path_splitdrive(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("splitdrive", arg) else {
        return NONE;
    };
    let (drive, path) = match operand {
        OsPathOperand::Text(path) => (
            value::str_alloc(String::new()),
            value::str_alloc(path.to_string()),
        ),
        OsPathOperand::Bytes(path) => (value::bytes_new(Vec::new()), value::bytes_new(path)),
    };
    value::tuple_new(vec![drive, path])
}

/// Byte offsets of a `(drive, root, tail)` split into the original operand.
#[derive(Clone, Copy)]
struct SplitRoot {
    /// End of the drive part: `path[..drive_end]`.
    drive_end: usize,
    /// End of the root part: `path[drive_end..root_end]`.
    root_end: usize,
    /// Start of the tail part: `path[tail_start..]`.
    tail_start: usize,
}

impl SplitRoot {
    /// Everything is tail: a relative path with no drive and no root.
    const EMPTY: Self = Self {
        drive_end: 0,
        root_end: 0,
        tail_start: 0,
    };
}

/// `posixpath.splitroot` boundaries.
///
/// A leading `/` is the root, `///` and longer runs collapse to the same
/// single-root split, and a path with exactly two leading slashes keeps both
/// (POSIX leaves that spelling implementation-defined).
fn posix_splitroot(path: &[u8]) -> SplitRoot {
    if path.first() != Some(&b'/') {
        return SplitRoot::EMPTY;
    }
    if path.get(1) != Some(&b'/') || path.get(2) == Some(&b'/') {
        return SplitRoot {
            drive_end: 0,
            root_end: 1,
            tail_start: 1,
        };
    }
    SplitRoot {
        drive_end: 0,
        root_end: 2,
        tail_start: 2,
    }
}

fn nt_is_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

/// `ntpath.splitroot` boundaries over the Windows path grammar.
///
/// The drive is a `X:` letter prefix or the `\\server\share` UNC prefix
/// (including the `\\?\UNC\` long-path spelling), the root is the separator
/// that follows it, and the tail is everything after that separator. Device
/// paths (`\\.\device`) use the same UNC-shaped split without the `UNC`
/// prefix.
fn nt_splitroot(path: &[u8]) -> SplitRoot {
    // Slashes and backslashes are interchangeable separators.
    let normalized = |index: usize| {
        path.get(index)
            .map(|byte| if *byte == b'/' { b'\\' } else { *byte })
    };
    match normalized(0) {
        Some(b'\\') => {
            if normalized(1) != Some(b'\\') {
                // Rooted path without a drive, e.g. `\Windows`.
                return SplitRoot {
                    drive_end: 0,
                    root_end: 1,
                    tail_start: 1,
                };
            }
            // UNC (`\\server\share`, `\\?\UNC\server\share`) and device
            // (`\\.\device`, `\\?\device`) paths.
            let start = if path.len() >= 8 && path[..8].eq_ignore_ascii_case(b"\\\\?\\UNC\\") {
                8
            } else {
                2
            };
            let Some(index) = (start..path.len()).find(|&index| nt_is_separator(path[index]))
            else {
                // An incomplete sharepoint: the whole path is the drive.
                return SplitRoot {
                    drive_end: path.len(),
                    root_end: path.len(),
                    tail_start: path.len(),
                };
            };
            let Some(index2) = (index + 1..path.len()).find(|&index| nt_is_separator(path[index]))
            else {
                return SplitRoot {
                    drive_end: path.len(),
                    root_end: path.len(),
                    tail_start: path.len(),
                };
            };
            SplitRoot {
                drive_end: index2,
                root_end: index2 + 1,
                tail_start: index2 + 1,
            }
        }
        _ => {
            if normalized(1) != Some(b':') {
                // Relative path, e.g. `Windows`.
                return SplitRoot::EMPTY;
            }
            if normalized(2) == Some(b'\\') {
                // Absolute drive path, e.g. `C:\Windows`.
                SplitRoot {
                    drive_end: 2,
                    root_end: 3,
                    tail_start: 3,
                }
            } else {
                // Drive-relative path, e.g. `C:Windows`.
                SplitRoot {
                    drive_end: 2,
                    root_end: 2,
                    tail_start: 2,
                }
            }
        }
    }
}

/// Builds the `(drive, root, tail)` tuple, preserving the operand flavour
/// (str in, str out; bytes in, bytes out).
fn splitroot_result(operand: OsPathOperand, split: SplitRoot) -> i64 {
    match operand {
        OsPathOperand::Text(path) => {
            let path = path.as_ref();
            value::tuple_new(vec![
                value::str_alloc(path[..split.drive_end].to_string()),
                value::str_alloc(path[split.drive_end..split.root_end].to_string()),
                value::str_alloc(path[split.tail_start..].to_string()),
            ])
        }
        OsPathOperand::Bytes(path) => value::tuple_new(vec![
            value::bytes_new(path[..split.drive_end].to_vec()),
            value::bytes_new(path[split.drive_end..split.root_end].to_vec()),
            value::bytes_new(path[split.tail_start..].to_vec()),
        ]),
    }
}

/// `posixpath.splitroot(path)` on the running platform: `('/')`-rooted
/// absolute paths split as `('', '/', tail)`.
fn os_path_splitroot(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("splitroot", arg) else {
        return NONE;
    };
    let split = match &operand {
        OsPathOperand::Text(path) => posix_splitroot(path.as_bytes()),
        OsPathOperand::Bytes(path) => posix_splitroot(path),
    };
    splitroot_result(operand, split)
}

/// `ntpath.splitroot(path)`: the Windows split, independent of the host.
pub(crate) fn ntpath_splitroot(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let Some(operand) = os_path_operand("splitroot", argument) else {
        return NONE;
    };
    let split = match &operand {
        OsPathOperand::Text(path) => nt_splitroot(path.as_bytes()),
        OsPathOperand::Bytes(path) => nt_splitroot(path),
    };
    splitroot_result(operand, split)
}

/// One component while resolving symlinks.
enum RealpathStep {
    Root,
    Parent,
    Normal(std::ffi::OsString),
}

/// Resolves `path` component by component, following symlinks. Returns the
/// resolved path plus whether a symlink loop (or over-deep expansion) was
/// detected; the non-strict caller keeps the partial result in that case.
fn resolve_symlinks(path: &Path) -> (PathBuf, bool) {
    let mut resolved = PathBuf::new();
    let mut steps: VecDeque<RealpathStep> = VecDeque::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                steps.push_back(RealpathStep::Normal(prefix.as_os_str().to_owned()))
            }
            std::path::Component::RootDir => steps.push_back(RealpathStep::Root),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => steps.push_back(RealpathStep::Parent),
            std::path::Component::Normal(part) => {
                steps.push_back(RealpathStep::Normal(part.to_owned()))
            }
        }
    }
    let mut hops = 0usize;
    while let Some(step) = steps.pop_front() {
        match step {
            RealpathStep::Root => {
                resolved.clear();
                resolved.push(std::path::MAIN_SEPARATOR.to_string());
            }
            RealpathStep::Parent => {
                resolved.pop();
            }
            RealpathStep::Normal(name) => {
                let candidate = resolved.join(&name);
                match std::fs::read_link(&candidate) {
                    Ok(target) => {
                        hops += 1;
                        if hops > 40 {
                            // Non-strict callers keep the resolved prefix;
                            // adding the loop component keeps the spelling
                            // deterministic.
                            resolved.push(name);
                            return (resolved, true);
                        }
                        let mut substituted: VecDeque<RealpathStep> = VecDeque::new();
                        if target.is_absolute() {
                            resolved.clear();
                            resolved.push(std::path::MAIN_SEPARATOR.to_string());
                        }
                        for component in target.components() {
                            match component {
                                std::path::Component::Prefix(prefix) => substituted
                                    .push_back(RealpathStep::Normal(prefix.as_os_str().to_owned())),
                                std::path::Component::RootDir => {
                                    substituted.push_back(RealpathStep::Root)
                                }
                                std::path::Component::CurDir => {}
                                std::path::Component::ParentDir => {
                                    substituted.push_back(RealpathStep::Parent)
                                }
                                std::path::Component::Normal(part) => {
                                    substituted.push_back(RealpathStep::Normal(part.to_owned()))
                                }
                            }
                        }
                        while let Some(step) = steps.pop_front() {
                            substituted.push_back(step);
                        }
                        steps = substituted;
                    }
                    Err(_) => resolved.push(name),
                }
            }
        }
    }
    (resolved, false)
}

/// `os.path.realpath(filename, *, strict=False)`: resolves symlinks and
/// normalises the result. A missing path is returned as an absolute path when
/// `strict` is false, and raises `OSError` when it is true, like CPython.
fn os_path_realpath(value: i64, strict: bool) -> i64 {
    let Some(path) = os_path_arg("realpath", value) else {
        return NONE;
    };
    let path = Path::new(path.as_ref());
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) if path.as_os_str().is_empty() => cwd,
            Ok(cwd) => cwd.join(path),
            Err(error) => return os_syscall_error("realpath", error, None),
        }
    };
    let (resolved, looped) = resolve_symlinks(&absolute);
    let resolved = normalize_path(&resolved);
    if strict {
        if looped {
            return exc::raise_with_message(
                OS_ERROR,
                "realpath: too many levels of symbolic links",
            );
        }
        if !resolved.exists() {
            return exc::raise_with_message(
                OS_ERROR,
                &format!(
                    "realpath: no such file or directory: {}",
                    resolved.to_string_lossy()
                ),
            );
        }
    }
    value::str_alloc(resolved.to_string_lossy().into_owned())
}

/// Keyword-aware `os.path` dispatch: `realpath` binds `strict`.
fn os_path_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function != "realpath" {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("os.path.{function}() does not accept keyword arguments"),
        );
    }
    let mut filename = args.first().copied();
    let mut strict = false;
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "realpath() takes at most 2 arguments ({} given)",
                args.len()
            ),
        );
    }
    for (name, item) in keywords {
        match name.as_str() {
            "filename" => {
                if filename.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "realpath() got multiple values for argument 'filename'",
                    );
                }
                filename = Some(*item);
            }
            "strict" => strict = value::truthy(*item),
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("realpath() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    match filename {
        Some(value_arg) => os_path_realpath(value_arg, strict),
        None => exc::raise_with_message(
            TYPE_ERROR,
            "realpath() missing required argument 'filename'",
        ),
    }
}

/// `os.path`: pure string manipulation plus filesystem predicates.
fn os_path_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "join" => os_path_join(args),
        "basename" => os_path_basename(args[0]),
        "dirname" => os_path_dirname(args[0]),
        "exists" => os_path_predicate("exists", args[0], |_| true),
        "isfile" => os_path_predicate("isfile", args[0], |metadata| metadata.is_file()),
        "isdir" => os_path_predicate("isdir", args[0], |metadata| metadata.is_dir()),
        "getsize" => os_path_getsize(args[0]),
        "getmtime" => os_path_gettime("getmtime", args[0], |metadata| metadata.modified()),
        "getatime" => os_path_gettime("getatime", args[0], |metadata| metadata.accessed()),
        "getctime" => os_path_gettime("getctime", args[0], |metadata| metadata.created()),
        "isabs" => os_path_isabs(args[0]),
        "abspath" => os_path_abspath(args[0]),
        "splitext" => os_path_splitext_pair(args[0]),
        "split" => os_path_split_pair(args[0]),
        "normpath" => os_path_normpath(args[0]),
        "splitdrive" => os_path_splitdrive(args[0]),
        "splitroot" => os_path_splitroot(args[0]),
        "normcase" => os_path_normcase(args[0]),
        "realpath" => os_path_realpath(args[0], args.get(1).is_some_and(|v| value::truthy(*v))),
        "expanduser" => os_path_expanduser(args[0]),
        "islink" => os_path_islink(args[0]),
        // POSIX has no junction points.
        "isjunction" => FALSE,
        "lexists" => os_path_lexists(args[0]),
        "commonpath" => os_path_commonpath(args[0]),
        "commonprefix" => os_path_commonprefix(args[0]),
        "relpath" => os_path_relpath(args),
        "expandvars" => os_path_expandvars(args[0]),
        "samestat" => os_path_samestat(args),
        "samefile" => os_path_samefile(args),
        "sameopenfile" => os_path_sameopenfile(args),
        _ => missing_attribute("os.path", function),
    }
}

// os

/// A path operand as an OS string plus its lossy display form.
///
/// CPython accepts `str`, `bytes` and path-like objects for every filesystem
/// call. Hydro path values are `str`, so the extra case here is the raw-bytes
/// path: on Unix it is passed through unchanged instead of being decoded.
fn os_filesystem_operand(v: i64) -> Option<(std::ffi::OsString, String)> {
    if let Some(text) = value::as_str(v) {
        return Some((std::ffi::OsString::from(text), text.to_string()));
    }
    if let Some(bytes) = value::as_bytes(v) {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            return Some((
                std::ffi::OsString::from_vec(bytes.to_vec()),
                String::from_utf8_lossy(bytes).into_owned(),
            ));
        }
        #[cfg(not(unix))]
        {
            let text = String::from_utf8_lossy(bytes).into_owned();
            return Some((std::ffi::OsString::from(&text), text));
        }
    }
    if let Some(path) = value::as_path(v) {
        let text = path.path().to_string();
        return Some((std::ffi::OsString::from(&text), text));
    }
    match os_instance_fspath(v) {
        Some(FspathPayload::Text(text)) => {
            return Some((std::ffi::OsString::from(&text), text));
        }
        Some(FspathPayload::Bytes(bytes)) => {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                return Some((
                    std::ffi::OsString::from_vec(bytes.clone()),
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
            }
            #[cfg(not(unix))]
            {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                return Some((std::ffi::OsString::from(&text), text));
            }
        }
        None => {}
    }
    None
}

/// `os.stat(path, *, dir_fd=None, follow_symlinks=True)`: the metadata of
/// `path` as an `os.stat_result` struct sequence.
///
/// The frontend reorders keyword spellings into the positional slots (padding
/// omitted ones with `None`), so `args` may hold up to three entries. The
/// default follows symlinks (`std::fs::metadata`); `follow_symlinks` false
/// inspects the link itself. `dir_fd` has no runtime representation, so only
/// `None` is accepted. Failures raise the CPython OSError subclass matching the
/// `io::ErrorKind`, worded as `[Errno N] message: 'path'`.
fn os_stat(args: &[i64]) -> i64 {
    let Some(path_value) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "stat() missing required argument 'path' (pos 1)",
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.stat: dir_fd is not supported",
            );
        }
    }
    let follow_symlinks = match args.get(2).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let followed = follow_symlinks;
    // `os.stat(fd)` is `fstat(fd)`; CPython also accepts a bool as a
    // descriptor but warns about the suspicious spelling.
    if value::type_name(path_value) == "bool" {
        crate::modules::warnings::warn_category(
            "bool is used as a file descriptor",
            exc::RUNTIME_WARNING,
        );
    }
    if value::as_integer(path_value).is_some() && value::as_str(path_value).is_none() {
        return os_fstat(&[path_value]);
    }
    let Some((path_os, path)) = os_filesystem_operand(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "stat() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    // CPython rejects an embedded NUL before the syscall with `ValueError`
    // ("embedded null byte"), not the OS-level OSError that `std::fs` would
    // surface for the same path.
    if path.contains('\0') {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    }
    let result = if followed {
        std::fs::metadata(&path_os)
    } else {
        std::fs::symlink_metadata(&path_os)
    };
    match result {
        Ok(metadata) => stat_result(&metadata),
        Err(error) => os_stat_error(error, &path),
    }
}

/// `os.lstat(path, *, dir_fd=None)`: `os.stat` without following a final
/// symbolic link.
///
/// It reuses the `stat` machinery, so the `stat_result` shape and the OSError
/// subclass/wording are identical; only the lookup differs. `dir_fd` has no
/// runtime representation and, as with `os.stat`, only `None` is accepted.
fn os_lstat(args: &[i64]) -> i64 {
    let Some(path) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "lstat() missing required argument 'path' (pos 1)",
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.lstat: dir_fd is not supported",
            );
        }
    }
    os_stat(&[path, NONE, FALSE])
}

/// `os.statvfs(path)`: filesystem statistics as an `os.statvfs_result` value.
#[cfg(unix)]
fn os_statvfs(args: &[i64]) -> i64 {
    let Some(path_value) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "statvfs() missing required argument 'path' (pos 1)",
        );
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "statvfs() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let Ok(cpath) = std::ffi::CString::new(path) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `statvfs` fills the provided struct for a valid NUL-terminated
    // path.
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut stats) } != 0 {
        return os_error_from_io("statvfs", std::io::Error::last_os_error(), Some(path));
    }
    value::namespace_new(vec![
        ("f_bsize".to_string(), stat_int(i128::from(stats.f_bsize))),
        ("f_frsize".to_string(), stat_int(i128::from(stats.f_frsize))),
        ("f_blocks".to_string(), stat_int(i128::from(stats.f_blocks))),
        ("f_bfree".to_string(), stat_int(i128::from(stats.f_bfree))),
        ("f_bavail".to_string(), stat_int(i128::from(stats.f_bavail))),
        ("f_files".to_string(), stat_int(i128::from(stats.f_files))),
        ("f_ffree".to_string(), stat_int(i128::from(stats.f_ffree))),
        ("f_favail".to_string(), stat_int(i128::from(stats.f_favail))),
        ("f_flag".to_string(), stat_int(i128::from(stats.f_flag))),
        ("f_namemax".to_string(), stat_int(i128::from(stats.f_namemax))),
    ])
}

/// `os.statvfs` elsewhere: no portable filesystem-statistics call.
#[cfg(not(unix))]
fn os_statvfs(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.statvfs is not supported on this platform",
    )
}

/// Sequence-field labels plus the named extras of one CPython struct
/// sequence (`os.stat_result`, `os.struct_rusage`, `sys.int_info`).
/// Encodes a metadata integer, promoting past the tagged-integer range.
fn stat_int(number: i128) -> i64 {
    match i64::try_from(number) {
        Ok(small) => {
            value::encode_int(small).unwrap_or_else(|| value::bigint_new(BigInt::from(small)))
        }
        Err(_) => value::bigint_new(BigInt::from(number)),
    }
}

/// Builds `os.stat_result` from real file metadata.
///
/// The first ten slots are the sequence fields; the integer seconds at slots
/// 7-9 are named `st_atime`/`st_mtime`/`st_ctime` by `repr` but are not
/// attributes, exactly like CPython's unnamed fields.
#[cfg(unix)]
fn stat_result(metadata: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    let atime_ns = i128::from(metadata.atime()) * 1_000_000_000 + i128::from(metadata.atime_nsec());
    let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
    let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
    let seconds = |nanos: i128| value::float_new(nanos as f64 / 1_000_000_000.0);
    let whole = |nanos: i128| stat_int(nanos.div_euclid(1_000_000_000));
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            stat_int(i128::from(metadata.mode())),
            stat_int(i128::from(metadata.ino())),
            stat_int(i128::from(metadata.dev())),
            stat_int(i128::from(metadata.nlink())),
            stat_int(i128::from(metadata.uid())),
            stat_int(i128::from(metadata.gid())),
            stat_int(i128::from(metadata.size())),
            whole(atime_ns),
            whole(mtime_ns),
            whole(ctime_ns),
            seconds(atime_ns),
            seconds(mtime_ns),
            seconds(ctime_ns),
            stat_int(atime_ns),
            stat_int(mtime_ns),
            stat_int(ctime_ns),
            stat_int(i128::from(metadata.blksize())),
            stat_int(i128::from(metadata.blocks())),
            stat_int(i128::from(metadata.rdev())),
        ],
    )
}

/// Non-Unix `os.stat_result`: the portable metadata fields, with zero for the
/// POSIX-only identities.
#[cfg(not(unix))]
fn stat_result(metadata: &std::fs::Metadata) -> i64 {
    use std::time::UNIX_EPOCH;
    let seconds = |time: std::io::Result<SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |duration| duration.as_secs_f64())
    };
    let atime = seconds(metadata.accessed());
    let mtime = seconds(metadata.modified());
    let ctime = seconds(metadata.created());
    let mode = if metadata.is_dir() {
        0o040755
    } else {
        0o100644
    };
    let atime_ns = stat_int((atime * 1_000_000_000.0) as i128);
    let mtime_ns = stat_int((mtime * 1_000_000_000.0) as i128);
    let ctime_ns = stat_int((ctime * 1_000_000_000.0) as i128);
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            encode_int(mode),
            encode_int(0),
            encode_int(0),
            encode_int(1),
            encode_int(0),
            encode_int(0),
            stat_int(i128::from(metadata.len())),
            stat_int(atime as i128),
            stat_int(mtime as i128),
            stat_int(ctime as i128),
            value::float_new(atime),
            value::float_new(mtime),
            value::float_new(ctime),
            atime_ns,
            mtime_ns,
            ctime_ns,
            encode_int(4096),
            encode_int(0),
            encode_int(0),
        ],
    )
}

/// Raises the `OSError` subclass CPython's errno map selects for a failed
/// syscall, with the interpreter's `[Errno N] strerror[: 'path']` message and
/// the `errno`/`strerror`/`filename` members.
///
/// A synthetic error without an errno cannot be classified; it keeps the
/// message (including the path) and the base `OSError` class.
fn os_raise_io_error(error: std::io::Error, path: Option<&str>) -> i64 {
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    let Some(code) = error.raw_os_error() else {
        let suffix = match path {
            Some(path) => format!(": '{path}'"),
            None => String::new(),
        };
        return exc::raise_with_message(OS_ERROR, &format!("{detail}{suffix}"));
    };
    let errno = encode_int(i64::from(code));
    let strerror = value::str_alloc(detail.to_string());
    let mut values = vec![errno, strerror];
    if let Some(path) = path {
        values.push(value::str_alloc(path.to_string()));
    }
    let roots = heap::root_values(&values);
    let exception = exc::os_error_from_call(OS_ERROR, &values, &[]);
    if exception == NONE {
        heap::release_roots(roots);
        return NONE;
    }
    let exception_roots = heap::root_values(&[exception]);
    heap::release_roots(roots);
    let raised = exc::raise_value(exception);
    heap::release_roots(exception_roots);
    raised
}

/// `os` syscall failure: the errno-mapped subclass with CPython's payload.
/// A synthetic error without an errno keeps the previous
/// `function: message: 'path'` wording.
fn os_syscall_error(function: &str, error: std::io::Error, path: Option<&str>) -> i64 {
    if error.raw_os_error().is_some() {
        return os_raise_io_error(error, path);
    }
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    let suffix = match path {
        Some(path) => format!(": '{path}'"),
        None => String::new(),
    };
    exc::raise_with_message(OS_ERROR, &format!("{function}: {detail}{suffix}"))
}

/// Raises the OSError subclass matching `error` with CPython's
/// `[Errno N] message: 'path'` wording.
fn os_stat_error(error: std::io::Error, path: &str) -> i64 {
    if error.raw_os_error().is_some() {
        return os_raise_io_error(error, Some(path));
    }
    let tag = match error.kind() {
        std::io::ErrorKind::NotFound => exc::FILE_NOT_FOUND_ERROR,
        std::io::ErrorKind::PermissionDenied => exc::PERMISSION_ERROR,
        std::io::ErrorKind::AlreadyExists => exc::FILE_EXISTS_ERROR,
        std::io::ErrorKind::NotADirectory => exc::NOT_A_DIRECTORY_ERROR,
        _ => OS_ERROR,
    };
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    exc::raise_with_message(tag, &format!("{detail}: '{path}'"))
}

/// Raises the errno-mapped `OSError` for a process helper that only reports
/// `std::io::Error`'s rendered text (`concurrency::process`).
///
/// The helper's messages have the platform form `<strerror> (os error N)`;
/// when no errno is recoverable the failure is still an `OSError`, never a
/// `RuntimeError`.
fn os_raise_process_error(function: &str, message: &str) -> i64 {
    let errno = message
        .rsplit_once("(os error ")
        .and_then(|(_, tail)| tail.strip_suffix(')'))
        .and_then(|number| number.parse::<i32>().ok());
    match errno {
        Some(code) => os_raise_io_error(std::io::Error::from_raw_os_error(code), None),
        None => exc::raise_with_message(OS_ERROR, &format!("{function}: {message}")),
    }
}

/// `os.makedirs(name, mode=0o777, exist_ok=False)`: creates `name` and every
/// missing parent directory.
///
/// `exist_ok` tolerates only an existing directory; a pre-existing file (or
/// dangling symlink) still raises `FileExistsError`. `mode` applies to the
/// leaf, while missing parents are created with the default `0o777` (subject
/// to the process umask), like CPython's recursive wrapper. Path errors use
/// CPython's `[Errno N] message: 'path'` wording and the OSError subclass
/// matching the errno.
fn os_makedirs(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let path = match os_filesystem_operand(argument) {
        Some((path, _)) => path,
        None => {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "makedirs() argument must be a path string, not {}",
                    value::type_name(argument)
                ),
            );
        }
    };
    // The frontend pads omitted keyword arguments with `None`, so `None` in
    // either optional slot selects the default.
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o777,
        Some(argument) => match value::as_integer(argument) {
            Some(mode) => {
                // CPython converts the argument to a C `int` before calling
                // `mkdir`, so wider values overflow and negative values wrap
                // into the mode bits.
                match i32::try_from(mode) {
                    Ok(mode) => (mode as u32) & 0o7777,
                    Err(_) => {
                        return exc::raise_with_message(
                            OVERFLOW_ERROR,
                            "makedirs: mode is out of range for an int",
                        )
                    }
                }
            }
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "makedirs() mode must be an integer, not {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    let exist_ok = match args.get(2).copied() {
        None | Some(NONE) => false,
        Some(flag) => value::truthy(flag),
    };
    if os_str_bytes(path.as_os_str()).contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    }
    if path.is_empty() {
        // `mkdir("")` reports ENOENT; `create_dir_all("")` would silently
        // succeed.
        return os_stat_error(std::io::Error::from_raw_os_error(libc::ENOENT), "");
    }
    let path = PathBuf::from(path);
    let display = path.to_string_lossy().into_owned();
    // `os.makedirs` creates missing parents with the default 0o777 mode and
    // applies `mode` to the leaf only; an existing parent is left untouched
    // (even when it is a file, in which case `mkdir` below reports ENOTDIR).
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                // The recursive wrapper fails on the parent it was creating.
                let parent_display = parent.to_string_lossy().into_owned();
                return os_stat_error(error, &parent_display);
            }
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    match builder.create(&path) {
        Ok(()) => NONE,
        // `mkdir` reports EEXIST for an existing entry. With `exist_ok`, only
        // a directory is tolerated (`os.makedirs`' `path.isdir(name)` check);
        // a file or dangling symlink still raises `FileExistsError`.
        Err(error)
            if exist_ok && error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() =>
        {
            NONE
        }
        Err(error) => os_stat_error(error, &display),
    }
}

/// `os.WNOHANG`: the `waitpid(2)` non-blocking flag.
fn os_wnohang() -> i64 {
    #[cfg(unix)]
    {
        libc::WNOHANG as i64
    }
    #[cfg(not(unix))]
    {
        1
    }
}

/// Validates a `waitpid` status argument the way `waitstatus_to_exitcode`
/// does: an integer in `0..=INT_MAX`; anything else raises.
fn wait_status_argument(argument: i64) -> Result<i32, i64> {
    let Some(number) = value::to_bigint(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        ));
    };
    let Some(status) = number.to_i64() else {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    };
    if !(0..=i64::from(i32::MAX)).contains(&status) {
        return Err(exc::raise_with_message(VALUE_ERROR, "invalid wait status"));
    }
    Ok(status as i32)
}

/// `os.waitstatus_to_exitcode(status)`: the exit code encoded in a `waitpid`
/// status — the exit status for a normal exit, `-signum` for a signal death.
///
/// A status that reports neither a normal exit nor a terminating signal (a
/// stopped or continued child) raises `ValueError`, exactly as CPython's
/// `WIFEXITED`/`WIFSIGNALED` check does; a negative or out-of-range status is
/// rejected the same way.
fn os_waitstatus_to_exitcode(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let status = match wait_status_argument(argument) {
        Ok(status) => status,
        Err(raised) => return raised,
    };
    #[cfg(unix)]
    let exitcode = {
        if libc::WIFEXITED(status) {
            Some(i64::from(libc::WEXITSTATUS(status)))
        } else if libc::WIFSIGNALED(status) {
            Some(-i64::from(libc::WTERMSIG(status)))
        } else {
            None
        }
    };
    // The POSIX wait-status layout (low seven bits: terminating signal, next
    // byte: exit status) for targets without the `libc` macros.
    #[cfg(not(unix))]
    let exitcode = {
        let signal = status & 0x7f;
        if signal == 0 {
            Some(i64::from((status >> 8) & 0xff))
        } else if signal != 0x7f {
            Some(-i64::from(signal))
        } else {
            None
        }
    };
    match exitcode {
        Some(exitcode) => encode_int(exitcode),
        None => exc::raise_with_message(VALUE_ERROR, "invalid wait status"),
    }
}

/// `os.WIFSTOPPED(status)` / `WIFEXITED(status)` / `WIFSIGNALED(status)`.
fn os_wait_status_predicate(function: &str, args: &[i64]) -> i64 {
    let status = match wait_status_argument(args.first().copied().unwrap_or(NONE)) {
        Ok(status) => status,
        Err(raised) => return raised,
    };
    let predicate = wait_status_predicate(function, status);
    if predicate {
        value::TRUE
    } else {
        value::FALSE
    }
}

fn wait_status_predicate(function: &str, status: i32) -> bool {
    #[cfg(unix)]
    {
        match function {
            "WIFSTOPPED" => libc::WIFSTOPPED(status),
            "WIFEXITED" => libc::WIFEXITED(status),
            _ => libc::WIFSIGNALED(status),
        }
    }
    #[cfg(not(unix))]
    {
        let signal = status & 0x7f;
        match function {
            "WIFSTOPPED" => signal == 0x7f,
            "WIFEXITED" => signal == 0,
            _ => signal != 0 && signal != 0x7f,
        }
    }
}

/// `os.WSTOPSIG(status)` / `WEXITSTATUS(status)` / `WTERMSIG(status)`.
fn os_wait_status_value(function: &str, args: &[i64]) -> i64 {
    let status = match wait_status_argument(args.first().copied().unwrap_or(NONE)) {
        Ok(status) => status,
        Err(raised) => return raised,
    };
    #[cfg(unix)]
    let result = match function {
        "WSTOPSIG" => libc::WSTOPSIG(status),
        "WEXITSTATUS" => libc::WEXITSTATUS(status),
        _ => libc::WTERMSIG(status),
    };
    #[cfg(not(unix))]
    let result = match function {
        "WSTOPSIG" => (status >> 8) & 0xff,
        "WEXITSTATUS" => (status >> 8) & 0xff,
        _ => status & 0x7f,
    };
    encode_int(i64::from(result))
}

/// `os.get_exec_path(env=None)`: the directories searched for an executable.
///
/// `env` is the live process environment when omitted, or a mapping with a
/// `'PATH'` entry. A `b'PATH'` entry is accepted when no `str` key exists;
/// both together raise `ValueError`, like CPython's wrapper.
fn os_get_exec_path(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let mut path_text: Option<String> = None;
    if argument == NONE {
        if let Some(value) = std::env::var_os("PATH") {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                path_text = Some(crate::modules::codecs::fsdecode(value.as_bytes()));
            }
            #[cfg(not(unix))]
            {
                path_text = Some(value.to_string_lossy().into_owned());
            }
        }
    } else if let Some(pairs) = value::as_dict(argument) {
        let mut text_key: Option<i64> = None;
        let mut bytes_key: Option<i64> = None;
        for (key, item) in pairs {
            if value::as_str(*key) == Some("PATH") {
                text_key = Some(*item);
            } else if value::as_bytes(*key) == Some(b"PATH".as_slice()) {
                bytes_key = Some(*item);
            }
        }
        match (text_key, bytes_key) {
            (Some(_), Some(_)) => {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "env cannot contain 'PATH' and b'PATH' keys",
                )
            }
            (Some(item), None) => {
                if let Some(text) = value::as_str(item) {
                    path_text = Some(text.to_string());
                } else if let Some(bytes) = value::as_bytes(item) {
                    path_text = Some(crate::modules::codecs::fsdecode(bytes));
                }
            }
            (None, Some(item)) => {
                if let Some(bytes) = value::as_bytes(item) {
                    path_text = Some(crate::modules::codecs::fsdecode(bytes));
                } else if let Some(text) = value::as_str(item) {
                    path_text = Some(text.to_string());
                }
            }
            (None, None) => {}
        }
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "get_exec_path() env must be a mapping, not {}",
                value::type_name(argument)
            ),
        );
    }
    let defpath = if cfg!(windows) {
        ".;C:\\bin"
    } else {
        ":/bin:/usr/bin"
    };
    let path_text = match path_text {
        Some(text) if !text.is_empty() => text,
        _ => defpath.to_string(),
    };
    let separator = if cfg!(windows) { ';' } else { ':' };
    let list = value::list_new(Vec::new());
    for part in path_text.split(separator) {
        let item = value::str_alloc(part.to_string());
        container::list_append(list, item);
    }
    list
}

/// `os.confstr(name)`: a C library configuration string selected by name.
///
/// `'CS_PATH'` is the standard executable search path; glibc additionally
/// provides `'CS_GNU_LIBC_VERSION'` and `'CS_GNU_LIBPTHREAD_VERSION'`. Any
/// other name raises `ValueError`, a C library failure `OSError`.
fn os_confstr(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let Some(name) = value::as_str(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "confstr() argument must be str, not {}",
                value::type_name(argument)
            ),
        );
    };
    #[cfg(unix)]
    let number = {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            match name {
                // glibc's `_CS_PATH` (libc does not export the constant).
                "CS_PATH" => Some(0),
                "CS_GNU_LIBC_VERSION" => Some(libc::_CS_GNU_LIBC_VERSION),
                "CS_GNU_LIBPTHREAD_VERSION" => Some(libc::_CS_GNU_LIBPTHREAD_VERSION),
                _ => None,
            }
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        {
            match name {
                "CS_PATH" => Some(0),
                _ => None,
            }
        }
    };
    #[cfg(not(unix))]
    let number: Option<libc::c_int> = if name == "CS_PATH" { Some(0) } else { None };
    let Some(number) = number else {
        return exc::raise_with_message(VALUE_ERROR, "unrecognized configuration name");
    };
    #[cfg(unix)]
    {
        // SAFETY: a null buffer with length zero asks `confstr` for the
        // required size; it writes nothing.
        let needed = unsafe { libc::confstr(number, std::ptr::null_mut(), 0) };
        if needed == 0 {
            return os_error_from_io("confstr", std::io::Error::last_os_error(), None);
        }
        let mut buffer = vec![0u8; needed];
        // SAFETY: `buffer` is at least `needed` bytes, which `confstr`
        // reported as sufficient for the value including its NUL.
        let written = unsafe {
            libc::confstr(
                number,
                buffer.as_mut_ptr().cast::<libc::c_char>(),
                buffer.len(),
            )
        };
        if written == 0 {
            return os_error_from_io("confstr", std::io::Error::last_os_error(), None);
        }
        if written <= buffer.len() {
            value::str_from_bytes(&buffer[..written - 1])
        } else {
            exc::raise_with_message(OS_ERROR, "confstr: configuration value changed")
        }
    }
    #[cfg(not(unix))]
    {
        value::str_from_bytes(b":/bin:/usr/bin")
    }
}

/// `posix_spawn` file actions: `(tag, ...)` tuples applied in order.
#[cfg(unix)]
fn apply_file_actions(
    actions: &mut libc::posix_spawn_file_actions_t,
    file_actions: i64,
) -> Result<(), i64> {
    let int_arg = |argument: i64, label: &str| -> Result<libc::c_int, i64> {
        let Some(number) = value::as_integer(argument) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "posix_spawn: {label} must be an integer, not {}",
                    value::type_name(argument)
                ),
            ));
        };
        i32::try_from(number).map_err(|_| {
            exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
        })
    };
    let Some(items) = value::as_list(file_actions).or_else(|| value::as_tuple(file_actions)) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "file_actions must be a sequence or None",
        ));
    };
    for action in items {
        let Some(parts) = value::as_tuple(*action) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "Each file_actions element must be a non-empty tuple",
            ));
        };
        if parts.is_empty() {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "Each file_actions element must be a non-empty tuple",
            ));
        }
        let tag = int_arg(parts[0], "file action tag")?;
        let result = match tag {
            0 => {
                if parts.len() != 5 {
                    return Err(exc::raise_with_message(
                        TYPE_ERROR,
                        "A open file_action tuple must have 5 elements",
                    ));
                }
                let fd = int_arg(parts[1], "file action fd")?;
                let path = spawn_cstring(parts[2])?;
                let flags = int_arg(parts[3], "file action flags")?;
                let mode = int_arg(parts[4], "file action mode")?;
                // SAFETY: `actions` is initialised and `path` is
                // NUL-terminated; `addopen` copies the path immediately.
                unsafe {
                    libc::posix_spawn_file_actions_addopen(
                        actions,
                        fd,
                        path.as_ptr(),
                        flags,
                        mode as libc::mode_t,
                    )
                }
            }
            1 => {
                if parts.len() != 2 {
                    return Err(exc::raise_with_message(
                        TYPE_ERROR,
                        "A close file_action tuple must have 2 elements",
                    ));
                }
                let fd = int_arg(parts[1], "file action fd")?;
                // SAFETY: `actions` is initialised.
                unsafe { libc::posix_spawn_file_actions_addclose(actions, fd) }
            }
            2 => {
                if parts.len() != 3 {
                    return Err(exc::raise_with_message(
                        TYPE_ERROR,
                        "A dup2 file_action tuple must have 3 elements",
                    ));
                }
                let fd = int_arg(parts[1], "file action fd")?;
                let fd2 = int_arg(parts[2], "file action fd2")?;
                // SAFETY: `actions` is initialised.
                unsafe { libc::posix_spawn_file_actions_adddup2(actions, fd, fd2) }
            }
            3 => {
                if parts.len() != 2 {
                    return Err(exc::raise_with_message(
                        TYPE_ERROR,
                        "A closefrom file_action tuple must have 2 elements",
                    ));
                }
                let fd = int_arg(parts[1], "file action fd")?;
                closefrom_action(actions, fd)
            }
            _ => {
                return Err(exc::raise_with_message(
                    VALUE_ERROR,
                    "Unknown file_actions tag",
                ))
            }
        };
        if result != 0 {
            return Err(os_error_from_io(
                "posix_spawn",
                std::io::Error::from_raw_os_error(result),
                None,
            ));
        }
    }
    Ok(())
}

/// `POSIX_SPAWN_CLOSEFROM` support: glibc's `addclosefrom_np` only.
///
/// The function exists since glibc 2.34. It is looked up at run time so a
/// binary built against a newer glibc still starts on older systems (RHEL 8
/// ships 2.28); there the action reports `ENOSYS` like other platforms.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn closefrom_action(actions: &mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int {
    type AddCloseFrom =
        unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, libc::c_int) -> libc::c_int;
    // SAFETY: `dlsym` is given a NUL-terminated name; a non-null result is the
    // glibc function with exactly this signature.
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"posix_spawn_file_actions_addclosefrom_np".as_ptr(),
        )
    };
    if symbol.is_null() {
        return libc::ENOSYS;
    }
    // SAFETY: `actions` is initialised and `fd` is a plain integer.
    unsafe { std::mem::transmute::<*mut libc::c_void, AddCloseFrom>(symbol)(actions, fd) }
}

#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
fn closefrom_action(
    _actions: &mut libc::posix_spawn_file_actions_t,
    _fd: libc::c_int,
) -> libc::c_int {
    libc::ENOSYS
}

/// Reads a `str`/`bytes`/pathlike value into an owned `CString`.
#[cfg(unix)]
fn spawn_cstring(argument: i64) -> Result<CString, i64> {
    let path = os_fspath(argument);
    if failed() {
        return Err(NONE);
    }
    let bytes = if let Some(text) = value::as_str(path) {
        text.as_bytes().to_vec()
    } else if let Some(bytes) = value::as_bytes(path) {
        bytes.to_vec()
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            "posix_spawn: expected str, bytes or os.PathLike object",
        ));
    };
    CString::new(bytes).map_err(|_| exc::raise_with_message(VALUE_ERROR, "embedded null byte"))
}

/// Converts an iterable of signal numbers to `c_int`s.
#[cfg(unix)]
fn signal_set_values(argument: i64) -> Result<Vec<libc::c_int>, i64> {
    let items = value::as_list(argument)
        .or_else(|| value::as_tuple(argument))
        .or_else(|| value::as_set(argument))
        .ok_or_else(|| {
            exc::raise_with_message(
                TYPE_ERROR,
                "posix_spawn: signal set must be an iterable of integers",
            )
        })?;
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let Some(signal) = value::as_integer(*item) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "posix_spawn: signal numbers must be integers",
            ));
        };
        let Ok(signal) = i32::try_from(signal) else {
            return Err(exc::raise_with_message(
                OVERFLOW_ERROR,
                "Python int too large to convert to C int",
            ));
        };
        values.push(signal);
    }
    Ok(values)
}

/// `os.posix_spawn(path, argv, env, *, file_actions=None, setpgroup=None,
/// resetids=False, setsid=False, setsigmask=(), setsigdef=(), scheduler=None)`.
#[cfg(unix)]
fn os_posix_spawn(args: &[i64]) -> i64 {
    let argument = |index: usize| args.get(index).copied().unwrap_or(NONE);
    let path_c = match spawn_cstring(argument(0)) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let display = path_c.to_string_lossy().into_owned();
    let Some(argv_items) = value::as_list(argument(1)).or_else(|| value::as_tuple(argument(1)))
    else {
        return exc::raise_with_message(TYPE_ERROR, "posix_spawn: argv must be a tuple or list");
    };
    if argv_items.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "posix_spawn: argv must not be empty");
    }
    let mut argv_strings: Vec<CString> = Vec::with_capacity(argv_items.len());
    for (index, item) in argv_items.iter().enumerate() {
        let bytes = if let Some(text) = value::as_str(*item) {
            text.as_bytes().to_vec()
        } else if let Some(bytes) = value::as_bytes(*item) {
            bytes.to_vec()
        } else if let Some(path) = value::as_path(*item) {
            // `pathlib.Path` is a native path value; encode it like the path
            // argument itself.
            path.path().as_bytes().to_vec()
        } else if let Some(payload) = os_instance_fspath(*item) {
            // CPython accepts any `os.PathLike` argv item and encodes it with
            // `os.fsencode`, so a `pathlib.Path` is valid here.
            match payload {
                FspathPayload::Text(text) => text.into_bytes(),
                FspathPayload::Bytes(bytes) => bytes,
            }
        } else {
            if exc::pending() {
                return NONE;
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "posix_spawn: argv items must be str, bytes or os.PathLike, not {}",
                    value::type_name(*item)
                ),
            );
        };
        if index == 0 && bytes.is_empty() {
            return exc::raise_with_message(
                VALUE_ERROR,
                "posix_spawn: argv first element cannot be empty",
            );
        }
        let Ok(item) = CString::new(bytes) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        argv_strings.push(item);
    }
    // `os.posix_spawn` is subprocess.py's fast path when no fd shuffling is
    // needed. Re-executing the Hydro launcher there accepts the same CPython
    // interpreter options as the `fork_exec` path, so normalize the argv
    // before it is handed to the C library.
    if let Some(translated) = crate::modules::posixsubprocess::hydro_launcher_argv(
        std::slice::from_ref(&path_c),
        &argv_strings,
    ) {
        argv_strings = translated;
    }
    let mut argv_ptrs: Vec<*mut libc::c_char> = argv_strings
        .iter()
        .map(|item| item.as_ptr() as *mut libc::c_char)
        .collect();
    argv_ptrs.push(std::ptr::null_mut());

    let env_argument = argument(2);
    let mut env_strings: Vec<CString> = Vec::new();
    if env_argument == NONE {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            for (name, value) in std::env::vars_os() {
                let mut entry = name.as_bytes().to_vec();
                entry.push(b'=');
                entry.extend(value.as_bytes());
                let Ok(entry) = CString::new(entry) else {
                    continue;
                };
                env_strings.push(entry);
            }
        }
        #[cfg(not(unix))]
        {
            for (name, value) in std::env::vars() {
                let Ok(entry) = CString::new(format!("{name}={value}")) else {
                    continue;
                };
                env_strings.push(entry);
            }
        }
    } else if let Some(pairs) = value::as_dict(env_argument) {
        for (key, item) in pairs {
            let key_bytes = if let Some(text) = value::as_str(*key) {
                text.as_bytes().to_vec()
            } else if let Some(bytes) = value::as_bytes(*key) {
                bytes.to_vec()
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "posix_spawn: environment keys must be str or bytes",
                );
            };
            let value_bytes = if let Some(text) = value::as_str(*item) {
                text.as_bytes().to_vec()
            } else if let Some(bytes) = value::as_bytes(*item) {
                bytes.to_vec()
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "posix_spawn: environment values must be str or bytes",
                );
            };
            // `parse_envlist` rejects a name that itself contains `=`, which
            // would otherwise be appended verbatim and corrupt the entry.
            if key_bytes.contains(&b'=') {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "illegal environment variable name",
                );
            }
            let mut entry = key_bytes;
            entry.push(b'=');
            entry.extend(value_bytes);
            let Ok(entry) = CString::new(entry) else {
                return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
            };
            env_strings.push(entry);
        }
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "posix_spawn: env must be a mapping or None, not {}",
                value::type_name(env_argument)
            ),
        );
    }
    let mut env_ptrs: Vec<*mut libc::c_char> = env_strings
        .iter()
        .map(|item| item.as_ptr() as *mut libc::c_char)
        .collect();
    env_ptrs.push(std::ptr::null_mut());

    let mut actions: libc::posix_spawn_file_actions_t = unsafe { std::mem::zeroed() };
    let mut actions_ready = false;
    let file_actions = argument(3);
    if file_actions != NONE {
        // SAFETY: `actions` is valid storage for the initialiser.
        let result = unsafe { libc::posix_spawn_file_actions_init(&mut actions) };
        if result != 0 {
            return os_error_from_io(
                "posix_spawn",
                std::io::Error::from_raw_os_error(result),
                Some(display.as_str()),
            );
        }
        actions_ready = true;
        if let Err(raised) = apply_file_actions(&mut actions, file_actions) {
            // SAFETY: `actions` was initialised above.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
            return raised;
        }
    }

    if let Some(scheduler) = args.get(9).copied() {
        if scheduler != NONE {
            if actions_ready {
                // SAFETY: `actions` was initialised above.
                unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
            }
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "The scheduler option is not supported in this system.",
            );
        }
    }

    let has_attr_options = args
        .get(4)
        .copied()
        .is_some_and(|value| value != NONE)
        || args.get(5).copied().is_some_and(value::truthy)
        || args.get(6).copied().is_some_and(value::truthy)
        || args.get(7).copied().is_some_and(|value| value != NONE)
        || args.get(8).copied().is_some_and(|value| value != NONE);
    let mut attrs: libc::posix_spawnattr_t = unsafe { std::mem::zeroed() };
    let mut attrs_ready = false;
    if has_attr_options {
        // SAFETY: `attrs` is valid storage for the initialiser.
        let result = unsafe { libc::posix_spawnattr_init(&mut attrs) };
        if result != 0 {
            if actions_ready {
                // SAFETY: `actions` was initialised above.
                unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
            }
            return os_error_from_io(
                "posix_spawn",
                std::io::Error::from_raw_os_error(result),
                Some(display.as_str()),
            );
        }
        attrs_ready = true;
        let mut flags: libc::c_short = 0;
        if let Err(raised) = apply_spawn_attrs(args, &mut attrs, &mut flags) {
            // SAFETY: `attrs` was initialised above.
            unsafe { libc::posix_spawnattr_destroy(&mut attrs) };
            if actions_ready {
                // SAFETY: `actions` was initialised above.
                unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
            }
            return raised;
        }
        if flags != 0 {
            // SAFETY: `attrs` was initialised above.
            let result = unsafe { libc::posix_spawnattr_setflags(&mut attrs, flags) };
            if result != 0 {
                // SAFETY: `attrs` was initialised above.
                unsafe { libc::posix_spawnattr_destroy(&mut attrs) };
                if actions_ready {
                    // SAFETY: `actions` was initialised above.
                    unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
                }
                return os_error_from_io(
                    "posix_spawn",
                    std::io::Error::from_raw_os_error(result),
                    Some(display.as_str()),
                );
            }
        }
    }

    let mut pid: libc::pid_t = 0;
    let actions_ptr = if actions_ready {
        &actions as *const libc::posix_spawn_file_actions_t
    } else {
        std::ptr::null()
    };
    let attrs_ptr = if attrs_ready {
        &attrs as *const libc::posix_spawnattr_t
    } else {
        std::ptr::null()
    };
    // SAFETY: path, argv and env are NUL-terminated vectors whose pointers
    // stay valid until `posix_spawn` returns; `actions`/`attrs` are
    // initialised when their pointers are non-null.
    let result = unsafe {
        libc::posix_spawn(
            &mut pid,
            path_c.as_ptr(),
            actions_ptr,
            attrs_ptr,
            argv_ptrs.as_ptr(),
            env_ptrs.as_ptr(),
        )
    };
    if actions_ready {
        // SAFETY: `actions` was initialised above.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
    }
    if attrs_ready {
        // SAFETY: `attrs` was initialised above.
        unsafe { libc::posix_spawnattr_destroy(&mut attrs) };
    }
    if result != 0 {
        let detail = std::io::Error::from_raw_os_error(result).to_string();
        let detail = detail.split(" (os error").next().unwrap_or(&detail);
        return exc::raise_with_message(
            OS_ERROR,
            &format!("[Errno {result}] {detail}: '{display}'"),
        );
    }
    encode_int(i64::from(pid))
}

/// Applies the `posix_spawn` attribute options to an initialised `attr`.
#[cfg(unix)]
fn apply_spawn_attrs(
    args: &[i64],
    attrs: &mut libc::posix_spawnattr_t,
    flags: &mut libc::c_short,
) -> Result<(), i64> {
    if let Some(pgroup) = args.get(4).copied() {
        if pgroup != NONE {
            let Some(pgroup) = value::as_integer(pgroup) else {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    "posix_spawn: setpgroup must be an integer",
                ));
            };
            let Ok(pgroup) = i32::try_from(pgroup) else {
                return Err(exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "Python int too large to convert to C int",
                ));
            };
            // SAFETY: `attrs` is initialised.
            let result = unsafe { libc::posix_spawnattr_setpgroup(attrs, pgroup) };
            if result != 0 {
                return Err(os_error_from_io(
                    "posix_spawn",
                    std::io::Error::from_raw_os_error(result),
                    None,
                ));
            }
            *flags |= libc::POSIX_SPAWN_SETPGROUP as libc::c_short;
        }
    }
    if let Some(resetids) = args.get(5).copied() {
        if value::truthy(resetids) {
            *flags |= libc::POSIX_SPAWN_RESETIDS as libc::c_short;
        }
    }
    if let Some(setsid) = args.get(6).copied() {
        if value::truthy(setsid) {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                *flags |= libc::POSIX_SPAWN_SETSID as libc::c_short;
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            {
                return Err(exc::raise_with_message(
                    exc::NOT_IMPLEMENTED_ERROR,
                    "The setsid option is not supported in this system.",
                ));
            }
        }
    }
    if let Some(mask) = args.get(7).copied() {
        if mask != NONE {
            let values = signal_set_values(mask)?;
            let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
            // SAFETY: `set` is valid storage for `sigset_t`.
            unsafe { libc::sigemptyset(&mut set) };
            for signal in values {
                // SAFETY: `set` was initialised with `sigemptyset`.
                unsafe { libc::sigaddset(&mut set, signal) };
            }
            // SAFETY: `attrs` and `set` are initialised.
            let result = unsafe { libc::posix_spawnattr_setsigmask(attrs, &set) };
            if result != 0 {
                return Err(os_error_from_io(
                    "posix_spawn",
                    std::io::Error::from_raw_os_error(result),
                    None,
                ));
            }
            *flags |= libc::POSIX_SPAWN_SETSIGMASK as libc::c_short;
        }
    }
    if let Some(default) = args.get(8).copied() {
        if default != NONE {
            let values = signal_set_values(default)?;
            let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
            // SAFETY: `set` is valid storage for `sigset_t`.
            unsafe { libc::sigemptyset(&mut set) };
            for signal in values {
                // SAFETY: `set` was initialised with `sigemptyset`.
                unsafe { libc::sigaddset(&mut set, signal) };
            }
            // SAFETY: `attrs` and `set` are initialised.
            let result = unsafe { libc::posix_spawnattr_setsigdefault(attrs, &set) };
            if result != 0 {
                return Err(os_error_from_io(
                    "posix_spawn",
                    std::io::Error::from_raw_os_error(result),
                    None,
                ));
            }
            *flags |= libc::POSIX_SPAWN_SETSIGDEF as libc::c_short;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn os_posix_spawn(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        exc::NOT_IMPLEMENTED_ERROR,
        "os.posix_spawn is not supported on this platform",
    )
}

/// `os.system(command)`: runs the command through the C library shell and
/// returns the raw `system(3)` wait status (CPython returns the same value).
///
/// The operand goes through `os.fspath`, so `str`, `bytes` and path objects are
/// accepted and a NUL raises `ValueError`.
fn os_system(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    let command = if let Some(text) = value::as_str(path) {
        text.as_bytes().to_vec()
    } else if let Some(bytes) = value::as_bytes(path) {
        bytes.to_vec()
    } else {
        return exc::raise_with_message(TYPE_ERROR, "system() argument must be a path string");
    };
    let Ok(command) = CString::new(command) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    #[cfg(unix)]
    {
        // SAFETY: `command` is NUL-terminated and `system(3)` copies nothing
        // from it after it returns.
        let status = unsafe { libc::system(command.as_ptr()) };
        encode_int(i64::from(status))
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.system is not supported on this platform",
        )
    }
}

/// Encodes a filename as the filesystem representation (`os.fsencode`).
///
/// Hydro's filesystem encoding is UTF-8 and every runtime string is a valid
/// Unicode scalar sequence, so the encoding is the plain UTF-8 form. The
/// `surrogateescape` half is unreachable because the runtime string type
/// cannot hold lone surrogates (documented limit: an undecodable byte sequence
/// cannot be represented after a decode).
fn os_fsencode(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    if let Some(bytes) = value::as_bytes(path) {
        return value::bytes_new(bytes.to_vec());
    }
    if let Some(text) = value::as_str(path) {
        return value::bytes_new(crate::modules::codecs::fsencode(text));
    }
    exc::raise_with_message(TYPE_ERROR, "fsencode() argument must be a path string")
}

/// Decodes a filename from the filesystem representation (`os.fsdecode`).
///
/// `str` operands pass through unchanged, exactly like CPython. Because the
/// runtime string type cannot hold the lone surrogates `surrogateescape`
/// would produce, an invalid UTF-8 operand raises `UnicodeDecodeError`
/// instead of silently substituting replacement characters.
fn os_fsdecode(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    if let Some(text) = value::as_str(path) {
        return value::str_alloc(text.to_string());
    }
    let Some(bytes) = value::as_bytes(path) else {
        return exc::raise_with_message(TYPE_ERROR, "fsdecode() argument must be a path string");
    };
    value::str_alloc(crate::modules::codecs::fsdecode(bytes))
}

/// `os.getuid`/`geteuid`/`getgid`/`getegid`: the process credentials.
fn os_credential(function: &str) -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: these libc calls take no arguments and cannot fail.
        let id = unsafe {
            match function {
                "getuid" => libc::getuid(),
                "geteuid" => libc::geteuid(),
                "getgid" => libc::getgid(),
                _ => libc::getegid(),
            }
        };
        encode_int(i64::from(id))
    }
    #[cfg(not(unix))]
    {
        let _ = function;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "process credentials are not available on this platform",
        )
    }
}

/// `os.abort()`: terminates the process immediately with a core dump where
/// the platform produces one. The call does not return.
fn os_abort() -> i64 {
    // SAFETY: `abort` has no preconditions; it terminates the process.
    unsafe { libc::abort() }
}

/// `os.getenvb(name, default=None)`: a raw-bytes environment lookup. Like
/// CPython's bytes environ, a non-`bytes` name raises `TypeError`.
fn os_getenvb(args: &[i64]) -> i64 {
    let default = args.get(1).copied().unwrap_or(NONE);
    let Some(argument) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "getenvb() missing required argument 'name'");
    };
    let Some(name) = os_bytes_operand(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("bytes expected, not {}", value::type_name(argument)),
        );
    };
    match os_env_var_bytes(&name) {
        Some(contents) => value::bytes_new(contents),
        None => default,
    }
}

/// Decodes a file-descriptor argument, matching CPython's conversion errors.
fn os_fd_argument(argument: i64) -> Result<libc::c_int, i64> {
    let Some(fd) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        ));
    };
    i32::try_from(fd).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// `os.fsync(fd)` / `os.fdatasync(fd)`.
fn os_sync(args: &[i64], sync: unsafe extern "C" fn(libc::c_int) -> libc::c_int) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: the kernel validates the descriptor and reports EBADF.
    if unsafe { sync(fd) } != 0 {
        return os_syscall_error("fsync", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.close(fd)`: closes the descriptor; an invalid descriptor raises
/// `OSError(EBADF)`.
fn os_close(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: the kernel validates the descriptor and reports EBADF.
        if unsafe { libc::close(fd) } != 0 {
            return os_syscall_error("close", std::io::Error::last_os_error(), None);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.close is not supported on this platform",
        )
    }
}

/// `os.closerange(fd_low, fd_high)`: closes every descriptor in
/// `[fd_low, fd_high)`, ignoring errors from already-closed or invalid
/// descriptors (`EBADF`), exactly like CPython's C loop. Negative bounds
/// simply select an empty or clamped range.
fn os_closerange(args: &[i64]) -> i64 {
    let low = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let high = match os_fd_argument(args[1]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        for fd in low.max(0)..high {
            // SAFETY: the kernel validates the descriptor; a closed or
            // invalid one reports `EBADF`, which CPython ignores here.
            unsafe { libc::close(fd) };
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (low, high);
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.closerange is not supported on this platform",
        )
    }
}

/// `os.fstat(fd)`: metadata of an open descriptor, shaped exactly like
/// `os.stat`'s `stat_result`.
fn os_fstat(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `stat` is a plain C struct; `fstat` fills it in and the
        // kernel validates `fd`.
        let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut metadata) } != 0 {
            return os_syscall_error("fstat", std::io::Error::last_os_error(), None);
        }
        stat_result_from_libc(&metadata)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.fstat is not supported on this platform",
        )
    }
}

/// `os.isatty(fd)`: whether the descriptor refers to a terminal.
fn os_isatty(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `isatty` only inspects the descriptor; an invalid one yields
        // 0 and sets errno, exactly like CPython's "not a tty" result.
        value::bool_value(unsafe { libc::isatty(fd) } == 1)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        FALSE
    }
}

/// `os.getcwdb()`: the current working directory as `bytes`.
fn os_getcwdb() -> i64 {
    let path = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => return os_syscall_error("getcwdb", error, None),
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        value::bytes_new(path.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        value::bytes_new(path.to_string_lossy().as_bytes().to_vec())
    }
}

/// `os.read(fd, n)`: up to `n` bytes from the descriptor. A short result is
/// normal; end of file is `b""`.
fn os_read(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(length) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[1])
            ),
        );
    };
    if length < 0 {
        return os_syscall_error(
            "read",
            std::io::Error::from_raw_os_error(libc::EINVAL),
            None,
        );
    }
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length == 0 {
        return value::bytes_new(Vec::new());
    }
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(length).is_err() {
        return exc::raise_with_message(exc::MEMORY_ERROR, "os.read: out of memory");
    }
    buffer.resize(length, 0);
    #[cfg(unix)]
    {
        loop {
            // Park the thread for the collector: a blocking `read` can wait
            // indefinitely, and a collection that starts meanwhile must treat
            // this thread as stopped instead of waiting on it.
            crate::heap::blocking_enter();
            // SAFETY: the buffer is allocated for `length` bytes and `fd` is
            // validated by the kernel.
            let read = unsafe {
                libc::read(
                    fd,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    length as libc::size_t,
                )
            };
            crate::heap::blocking_leave();
            if read < 0 {
                let error = std::io::Error::last_os_error();
                // PEP 475: run any Python signal handler, then retry a signal
                // that arrived before any data was transferred. A handler that
                // raised keeps its exception pending instead of retrying.
                if error.raw_os_error() == Some(libc::EINTR) {
                    crate::modules::signal_mod::dispatch_pending();
                    if exc::pending() {
                        return NONE;
                    }
                    continue;
                }
                return os_syscall_error("read", error, None);
            }
            buffer.truncate(read as usize);
            return value::bytes_new(buffer);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.read is not supported on this platform",
        )
    }
}

/// `os.write(fd, data)`: writes the bytes-like payload and returns the number
/// of bytes written.
fn os_write(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    // `subprocess._communicate` passes a `memoryview` slice to `os.write`;
    // materialise it in view order and accept every other bytes-like exporter.
    let data = match value::as_bytes(args[1]) {
        Some(data) => std::borrow::Cow::Borrowed(data),
        None => match value::as_memoryview(args[1]) {
            Some(view) => match value::memoryview_bytes(view) {
                Ok(data) => std::borrow::Cow::Owned(data),
                Err(message) => {
                    return exc::raise_with_message(VALUE_ERROR, message);
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "a bytes-like object is required, not '{}'",
                        value::type_name(args[1])
                    ),
                );
            }
        },
    };
    if data.is_empty() {
        return encode_int(0);
    }
    #[cfg(unix)]
    {
        loop {
            // Park the thread for the collector while the descriptor may
            // block (a full pipe or a suspended pty can stall a write).
            crate::heap::blocking_enter();
            // SAFETY: the slice is valid for `data.len()` bytes and `fd` is
            // validated by the kernel.
            let written = unsafe {
                libc::write(
                    fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len() as libc::size_t,
                )
            };
            crate::heap::blocking_leave();
            if written < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    crate::modules::signal_mod::dispatch_pending();
                    if exc::pending() {
                        return NONE;
                    }
                    continue;
                }
                return os_syscall_error("write", error, None);
            }
            return encode_int(written as i64);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.write is not supported on this platform",
        )
    }
}

/// `os.fdopen(fd, mode="r", buffering=-1)`: wraps an existing descriptor in
/// the runtime's file object.
///
/// The stream owns the descriptor, matching CPython's default `closefd=True`:
/// closing it closes `fd`. Every mode wraps the descriptor lazily, so opening
/// the read end of a live pipe returns immediately and reads block until the
/// writer produces data; text reads decode the requested encoding on demand.
fn os_fdopen(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let mode_text = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "fdopen() argument 'mode' must be str, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    let mode = match parse_mode(&mode_text) {
        Ok(mode) => mode,
        Err(message) => return exc::raise_with_message(VALUE_ERROR, &message),
    };
    // Slot 2 is `buffering`; an integer (or `None`, the runtime's default
    // buffering) is accepted. `0` selects a raw binary stream, matching
    // `io.open` and `io.FileIO`.
    let mut buffering = -1i64;
    if let Some(argument) = args.get(2).copied() {
        if argument != NONE {
            match value::as_integer(argument) {
                Some(size) => buffering = size,
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "fdopen() argument 'buffering' must be an integer, not {}",
                            value::type_name(argument)
                        ),
                    )
                }
            }
        }
    }
    // Slot 3 is `encoding`. The type and binary-mode checks run before the
    // descriptor is validated, but the codec is resolved only once the fd is
    // known good, so an unknown name never takes ownership of it.
    let mut encoding = value::FileEncoding::Utf8;
    let mut encoding_name = None;
    if let Some(argument) = args.get(3).copied() {
        if argument != NONE {
            if mode.binary {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "binary mode doesn't take an encoding argument",
                );
            }
            match value::as_str(argument) {
                Some(name) => encoding_name = Some(name),
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "fdopen() argument 'encoding' must be str or None, not {}",
                            value::type_name(argument)
                        ),
                    )
                }
            }
        }
    }
    #[cfg(unix)]
    {
        // Validate before taking ownership: a closed or invalid descriptor
        // must report EBADF and must not be wrapped in an owned handle.
        // SAFETY: `F_GETFD` only inspects the descriptor.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
            return os_error_from_io("fdopen", std::io::Error::last_os_error(), None);
        }
        let encoding_display = encoding_name.map(str::to_string);
        if let Some(encoding_name) = encoding_name {
            match value::FileEncoding::from_name(encoding_name) {
                Some(found) => encoding = found,
                None => {
                    return exc::raise_with_message(
                        LOOKUP_ERROR,
                        &format!("unknown encoding: {encoding_name}"),
                    )
                }
            }
        }
        let name = format!("<fd {fd}>");
        let buffered = !(mode.binary && buffering == 0);
        let opened = match (mode.base, mode.plus) {
            ('r', false) => {
                value::file_new_fd_read(name, fd, mode.base, mode.binary, encoding, buffered)
            }
            (_, true) => {
                value::file_new_fd_read_write(name, fd, mode.base, mode.binary, encoding)
            }
            _ => value::file_new_fd_write(name, fd, mode.base, mode.binary, encoding),
        };
        value::file_set_path_display(opened, value::PathDisplay::Fd(fd));
        value::file_set_encoding_display(opened, encoding_display);
        opened
    }
    #[cfg(not(unix))]
    {
        let _ = (fd, mode, encoding, encoding_name, buffering);
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.fdopen is not supported on this platform",
        )
    }
}

/// `os.readlink(path, *, dir_fd=None)`: the target of a symbolic link.
fn os_readlink(args: &[i64]) -> i64 {
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "readlink() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.readlink: dir_fd is not supported",
            );
        }
    }
    match std::fs::read_link(path) {
        Ok(target) => value::str_alloc(target.to_string_lossy().into_owned()),
        Err(error) => os_syscall_error("readlink", error, Some(path)),
    }
}

/// `os.strerror(code)`: the system message for an errno value.
fn os_strerror(args: &[i64]) -> i64 {
    let Some(code) = value::as_integer(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[0])
            ),
        );
    };
    let Ok(code) = i32::try_from(code) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int");
    };
    // `std` renders the platform message with a trailing `" (os error N)"`
    // suffix; CPython's `strerror` returns only the message.
    let text = std::io::Error::from_raw_os_error(code).to_string();
    let message = text
        .split_once(" (os error")
        .map(|(message, _)| message)
        .unwrap_or(text.as_str());
    value::str_alloc(message.to_string())
}

/// Builds the `os.stat_result` struct sequence from a raw `struct stat`. The
/// slot vector matches [`stat_result`], so `os.stat`, `os.lstat` and
/// `os.fstat` return the same type with the same field order.
#[cfg(unix)]
fn stat_result_from_libc(metadata: &libc::stat) -> i64 {
    let seconds_from_nanos = |nanos: i128| value::float_new(nanos as f64 / 1_000_000_000.0);
    let whole_seconds = |nanos: i128| stat_int(nanos.div_euclid(1_000_000_000));
    let (atime_ns, mtime_ns, ctime_ns) = stat_nanoseconds(metadata);
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            stat_int(i128::from(metadata.st_mode)),
            stat_int(i128::from(metadata.st_ino)),
            stat_int(i128::from(metadata.st_dev)),
            stat_int(i128::from(metadata.st_nlink)),
            stat_int(i128::from(metadata.st_uid)),
            stat_int(i128::from(metadata.st_gid)),
            stat_int(i128::from(metadata.st_size)),
            whole_seconds(atime_ns),
            whole_seconds(mtime_ns),
            whole_seconds(ctime_ns),
            seconds_from_nanos(atime_ns),
            seconds_from_nanos(mtime_ns),
            seconds_from_nanos(ctime_ns),
            stat_int(atime_ns),
            stat_int(mtime_ns),
            stat_int(ctime_ns),
            stat_int(i128::from(metadata.st_blksize)),
            stat_int(i128::from(metadata.st_blocks)),
            stat_int(i128::from(metadata.st_rdev)),
        ],
    )
}

/// Seconds and nanosecond aliases of a raw `struct stat`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn stat_nanoseconds(metadata: &libc::stat) -> (i128, i128, i128) {
    let atime = i128::from(metadata.st_atime) * 1_000_000_000 + i128::from(metadata.st_atime_nsec);
    let mtime = i128::from(metadata.st_mtime) * 1_000_000_000 + i128::from(metadata.st_mtime_nsec);
    let ctime = i128::from(metadata.st_ctime) * 1_000_000_000 + i128::from(metadata.st_ctime_nsec);
    (atime, mtime, ctime)
}

/// Seconds and nanosecond aliases for Unix platforms whose `struct stat`
/// exposes the second fields but not the `*_nsec` aliases.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn stat_nanoseconds(metadata: &libc::stat) -> (i128, i128, i128) {
    (
        i128::from(metadata.st_atime) * 1_000_000_000,
        i128::from(metadata.st_mtime) * 1_000_000_000,
        i128::from(metadata.st_ctime) * 1_000_000_000,
    )
}

/// `posixpath.expandvars(path)`: replaces `$name` and `${name}` references
/// with environment values.
///
/// A name must start with a letter or `_` and continue with alphanumerics or
/// `_`; an undefined reference (and any `$` not forming one) is left
/// unchanged, exactly like CPython's `posixpath._varprog`. `bytes` operands
/// produce `bytes`, using the raw environment bytes on Unix.
fn os_path_expandvars(arg: i64) -> i64 {
    if let Some(text) = value::as_str(arg) {
        return value::str_alloc(expand_vars_str(text));
    }
    if let Some(bytes) = value::as_bytes(arg) {
        return value::bytes_new(expand_vars_bytes(bytes));
    }
    os_path_arg("expandvars", arg);
    NONE
}

fn expand_vars_str(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        if index + 1 < chars.len() && chars[index + 1] == '{' {
            if let Some(close) = chars[index + 2..].iter().position(|ch| *ch == '}') {
                let name: String = chars[index + 2..index + 2 + close].iter().collect();
                if let Ok(expanded) = std::env::var(&name) {
                    out.push_str(&expanded);
                    index += close + 3;
                    continue;
                }
            }
            out.push('$');
            index += 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < chars.len()
            && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
            && !(end == start && chars[end].is_ascii_digit())
        {
            end += 1;
        }
        if end == start {
            out.push('$');
            index += 1;
            continue;
        }
        let name: String = chars[start..end].iter().collect();
        if let Ok(expanded) = std::env::var(&name) {
            out.push_str(&expanded);
        } else {
            for ch in &chars[index..end] {
                out.push(*ch);
            }
        }
        index = end;
    }
    out
}

fn expand_vars_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        if index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            if let Some(close) = bytes[index + 2..].iter().position(|byte| *byte == b'}') {
                let name = &bytes[index + 2..index + 2 + close];
                if let Some(expanded) = env_bytes_value(name) {
                    out.extend_from_slice(&expanded);
                    index += close + 3;
                    continue;
                }
            }
            out.push(b'$');
            index += 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            && !(end == start && bytes[end].is_ascii_digit())
        {
            end += 1;
        }
        if end == start {
            out.push(b'$');
            index += 1;
            continue;
        }
        match env_bytes_value(&bytes[start..end]) {
            Some(expanded) => out.extend_from_slice(&expanded),
            None => out.extend_from_slice(&bytes[index..end]),
        }
        index = end;
    }
    out
}

/// Environment value for a raw byte name, if present.
#[cfg(unix)]
fn env_bytes_value(name: &[u8]) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let os_name = std::ffi::OsStr::from_bytes(name);
    std::env::var_os(os_name).map(|value| value.as_bytes().to_vec())
}

#[cfg(not(unix))]
fn env_bytes_value(name: &[u8]) -> Option<Vec<u8>> {
    let name = std::str::from_utf8(name).ok()?;
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned().into_bytes())
}

/// `os.path.expanduser(path)`: expands a leading `~` or `~user`.
///
/// `~` uses `$HOME`, falling back to the password database; `~user` always
/// uses the password database. An unknown user, a missing home directory or a
/// path that does not start with `~` is returned unchanged, like
/// `posixpath.expanduser`.
fn os_path_expanduser(arg: i64) -> i64 {
    let Some(operand) = os_path_operand_compat("expanduser", arg) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => {
            let separator = std::path::MAIN_SEPARATOR;
            let (prefix, rest) = match path.find(separator) {
                Some(index) => (&path[..index], &path[index..]),
                None => (path.as_ref(), ""),
            };
            if !prefix.starts_with('~') {
                return value::str_alloc(path.to_string());
            }
            let home = if prefix == "~" {
                home_directory()
            } else {
                user_home_directory(&prefix[1..])
            };
            match home {
                Some(home) => {
                    let mut expanded = home;
                    expanded.push_str(rest);
                    value::str_alloc(expanded)
                }
                None => value::str_alloc(path.to_string()),
            }
        }
        OsPathOperand::Bytes(path) => value::bytes_new(posix_expanduser_bytes(&path)),
    }
}

/// `posixpath.expanduser` for a raw-path-bytes operand: expand a leading `~`
/// or `~user` and return the result in the operand's `bytes` flavour.
fn posix_expanduser_bytes(path: &[u8]) -> Vec<u8> {
    if path.first() != Some(&b'~') {
        return path.to_vec();
    }
    let (prefix, rest) = match path.iter().position(|byte| *byte == b'/') {
        Some(index) => (&path[..index], &path[index..]),
        None => (path, &path[path.len()..]),
    };
    let home = if prefix == b"~" {
        home_directory()
    } else {
        std::str::from_utf8(&prefix[1..])
            .ok()
            .and_then(user_home_directory)
    };
    match home {
        Some(home) => {
            let mut expanded = home.into_bytes();
            expanded.extend_from_slice(rest);
            expanded
        }
        None => path.to_vec(),
    }
}

/// Home directory of the current user: `$HOME` when set (even empty), else
/// the password database entry for `getuid()`.
fn home_directory() -> Option<String> {
    if let Some(found) = environ_mapping_get("HOME") {
        return found.and_then(|item| value::as_str(item).map(str::to_string));
    }
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.to_string_lossy().into_owned());
    }
    #[cfg(unix)]
    {
        // SAFETY: `getpwuid` returns a pointer into static storage that stays
        // valid until the next passwd call; it is read immediately.
        let entry = unsafe { libc::getpwuid(libc::getuid()) };
        if entry.is_null() {
            return None;
        }
        // SAFETY: `entry` is non-null and `pw_dir` is either NUL or a
        // NUL-terminated string owned by the passwd entry.
        let directory = unsafe { (*entry).pw_dir };
        if directory.is_null() {
            return None;
        }
        // SAFETY: `directory` is a valid NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(directory) }
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Home directory of `user`, or `None` when the account does not exist.
fn user_home_directory(user: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let name = CString::new(user).ok()?;
        // SAFETY: `getpwnam` returns a pointer into static storage that stays
        // valid until the next passwd call; it is read immediately.
        let entry = unsafe { libc::getpwnam(name.as_ptr()) };
        if entry.is_null() {
            return None;
        }
        // SAFETY: `entry` is non-null and `pw_dir` is either NUL or a
        // NUL-terminated string owned by the passwd entry.
        let directory = unsafe { (*entry).pw_dir };
        if directory.is_null() {
            return None;
        }
        // SAFETY: `directory` is a valid NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(directory) }
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = user;
        None
    }
}

/// `os.path.islink(path)`: whether the final component is a symbolic link.
/// Missing paths and inaccessible parents report `False`, never an exception.
fn os_path_islink(arg: i64) -> i64 {
    let Some(path) = os_path_pathbuf("islink", arg) else {
        return NONE;
    };
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => value::bool_value(metadata.file_type().is_symlink()),
        Err(_) => FALSE,
    }
}

/// `os.path.lexists(path)`: whether the path exists, without following a final
/// symbolic link (a dangling link still exists).
fn os_path_lexists(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("lexists", arg) else {
        return NONE;
    };
    let path = match operand {
        OsPathOperand::Text(path) => PathBuf::from(path.as_ref()),
        OsPathOperand::Bytes(path) => PathBuf::from(os_string_from_bytes(&path)),
    };
    value::bool_value(std::fs::symlink_metadata(path).is_ok())
}

/// The path operands of a `commonpath`/`commonprefix` argument.
///
/// CPython materialises the operand with `tuple(map(...))`, so any iterable is
/// accepted; lists and tuples are read without going through the iterator
/// protocol.
fn os_path_sequence(_function: &str, arg: i64) -> Option<Vec<i64>> {
    if let Some(items) = value::as_list(arg) {
        return Some(items.to_vec());
    }
    if let Some(items) = value::as_tuple(arg) {
        return Some(items.to_vec());
    }
    // CPython's `commonpath`/`commonprefix` materialise their operand with
    // `tuple(map(...))`, so any iterable is accepted (and a non-iterable
    // raises the iterator protocol's TypeError).
    let list = crate::builtins::list_from(arg);
    if exc::pending() {
        return None;
    }
    Some(
        value::as_list(list)
            .map(|items| items.to_vec())
            .unwrap_or_default(),
    )
}

/// Converts every element of a path sequence to its raw bytes plus whether the
/// sequence is the `bytes` flavour. Mixed flavours report CPython's TypeError.
fn os_path_sequence_bytes(function: &str, items: &[i64]) -> Option<(Vec<Vec<u8>>, bool)> {
    let mut paths = Vec::with_capacity(items.len());
    let mut bytes_mode: Option<bool> = None;
    for &item in items {
        let operand = os_path_operand(function, item)?;
        let (raw, is_bytes) = match operand {
            OsPathOperand::Text(path) => (path.as_bytes().to_vec(), false),
            OsPathOperand::Bytes(path) => (path, true),
        };
        if let Some(mode) = bytes_mode {
            if mode != is_bytes {
                exc::raise_with_message(
                    TYPE_ERROR,
                    "Can't mix strings and bytes in path components",
                );
                return None;
            }
        } else {
            bytes_mode = Some(is_bytes);
        }
        paths.push(raw);
    }
    Some((paths, bytes_mode.unwrap_or(false)))
}

/// `os.path.commonprefix(paths)`: the character-wise common leading substring,
/// not a path-component prefix.
///
/// An empty sequence returns the empty string, as CPython's wrapper does. The
/// result keeps the operand flavour (`bytes` in, `bytes` out).
fn os_path_commonprefix(arg: i64) -> i64 {
    let Some(items) = os_path_sequence("commonprefix", arg) else {
        return NONE;
    };
    if items.is_empty() {
        return value::str_alloc(String::new());
    }
    let Some((paths, bytes_mode)) = os_path_sequence_bytes("commonprefix", &items) else {
        return NONE;
    };
    if bytes_mode {
        let mut prefix = paths[0].clone();
        for path in &paths[1..] {
            let length = prefix
                .iter()
                .zip(path)
                .take_while(|(left, right)| left == right)
                .count();
            prefix.truncate(length);
        }
        value::bytes_new(prefix)
    } else {
        let mut prefix = String::from_utf8_lossy(&paths[0]).into_owned();
        for path in &paths[1..] {
            let other = String::from_utf8_lossy(path);
            let length = prefix
                .chars()
                .zip(other.chars())
                .take_while(|(left, right)| left == right)
                .count();
            let cut = prefix
                .char_indices()
                .nth(length)
                .map_or(prefix.len(), |(index, _)| index);
            prefix.truncate(cut);
        }
        value::str_alloc(prefix)
    }
}

/// Non-empty path components of an already-normalised POSIX path.
fn posix_components(path: &[u8]) -> Vec<&[u8]> {
    path.split(|byte| *byte == b'/')
        .filter(|component| !component.is_empty())
        .collect()
}

/// `os.path.commonpath(paths)`: the longest common path-component prefix.
///
/// Empty input is a `ValueError`, and absolute and relative spellings cannot
/// be mixed, exactly like CPython's `posixpath.commonpath`.
fn os_path_commonpath(arg: i64) -> i64 {
    let Some(items) = os_path_sequence("commonpath", arg) else {
        return NONE;
    };
    if items.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "commonpath() arg is an empty sequence");
    }
    let Some((paths, bytes_mode)) = os_path_sequence_bytes("commonpath", &items) else {
        return NONE;
    };
    if paths.len() == 1 {
        return if bytes_mode {
            value::bytes_new(paths[0].clone())
        } else {
            value::str_alloc(String::from_utf8_lossy(&paths[0]).into_owned())
        };
    }
    let absolute = paths[0].first() == Some(&b'/');
    if paths
        .iter()
        .any(|path| (path.first() == Some(&b'/')) != absolute)
    {
        return exc::raise_with_message(VALUE_ERROR, "Can't mix absolute and relative paths");
    }
    let normalized: Vec<Vec<u8>> = paths
        .iter()
        .map(|path| posix_normpath_bytes(path))
        .collect();
    let split: Vec<Vec<&[u8]>> = normalized
        .iter()
        .map(|path| posix_components(path))
        .collect();
    let mut prefix_len = 0usize;
    'outer: for index in 0..split[0].len() {
        let component = split[0][index];
        for components in &split[1..] {
            if components.get(index).copied() != Some(component) {
                break 'outer;
            }
        }
        prefix_len += 1;
    }
    let mut result: Vec<u8> = Vec::new();
    if absolute {
        result.push(b'/');
    }
    for (index, component) in split[0][..prefix_len].iter().enumerate() {
        if index > 0 {
            result.push(b'/');
        }
        result.extend_from_slice(component);
    }
    if bytes_mode {
        value::bytes_new(result)
    } else {
        value::str_alloc(String::from_utf8_lossy(&result).into_owned())
    }
}

/// Absolute, lexically normalised POSIX path bytes (`posixpath.abspath`).
fn os_path_absolute_bytes(path: &[u8]) -> Option<Vec<u8>> {
    if path.first() == Some(&b'/') {
        return Some(posix_normpath_bytes(path));
    }
    let cwd = std::env::current_dir().ok()?;
    let mut joined = os_str_bytes(cwd.as_os_str());
    if !path.is_empty() {
        joined.push(b'/');
        joined.extend_from_slice(path);
    }
    Some(posix_normpath_bytes(&joined))
}

/// `os.path.relpath(path, start=os.curdir)`: the relative path from `start`.
///
/// Both operands are made absolute lexically (no symlink resolution), then the
/// common directory components are dropped and the remaining `start`
/// components become `..`, matching `posixpath.relpath`. The result keeps the
/// `path` operand's flavour.
fn os_path_relpath(args: &[i64]) -> i64 {
    let path_arg = args[0];
    let Some(operand) = os_path_operand("relpath", path_arg) else {
        return NONE;
    };
    let (path, bytes_mode) = match operand {
        OsPathOperand::Text(path) => (path.as_bytes().to_vec(), false),
        OsPathOperand::Bytes(path) => (path, true),
    };
    let start_arg = args.get(1).copied().unwrap_or(NONE);
    let start = if start_arg == NONE {
        b".".to_vec()
    } else {
        let Some(start_operand) = os_path_operand("relpath", start_arg) else {
            return NONE;
        };
        match start_operand {
            OsPathOperand::Text(text) if !bytes_mode => text.as_bytes().to_vec(),
            OsPathOperand::Bytes(bytes) if bytes_mode => bytes,
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "Can't mix strings and bytes in path components",
                )
            }
        }
    };
    let (Some(path_abs), Some(start_abs)) = (
        os_path_absolute_bytes(&path),
        os_path_absolute_bytes(&start),
    ) else {
        return exc::raise_with_message(OS_ERROR, "relpath: cannot read the current directory");
    };
    let path_parts = posix_components(&path_abs);
    let start_parts = posix_components(&start_abs);
    let mut common = 0usize;
    while common < path_parts.len()
        && common < start_parts.len()
        && path_parts[common] == start_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for _ in common..start_parts.len() {
        parts.push(b"..".to_vec());
    }
    for part in &path_parts[common..] {
        parts.push(part.to_vec());
    }
    let result = if parts.is_empty() {
        b".".to_vec()
    } else {
        let mut joined = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                joined.push(b'/');
            }
            joined.extend_from_slice(part);
        }
        joined
    };
    if bytes_mode {
        value::bytes_new(result)
    } else {
        value::str_alloc(String::from_utf8_lossy(&result).into_owned())
    }
}

/// The callback lists of `os.register_at_fork`.
#[derive(Clone, Copy)]
pub(crate) enum AtFork {
    Before,
    AfterInChild,
    AfterInParent,
}

impl AtFork {
    fn key(self) -> &'static str {
        match self {
            AtFork::Before => "os.at_fork.before",
            AtFork::AfterInChild => "os.at_fork.after_in_child",
            AtFork::AfterInParent => "os.at_fork.after_in_parent",
        }
    }

    fn register(self, callback: i64) {
        let list = crate::core::globals::registry_get(self.key()).unwrap_or_else(|| {
            let list = value::list_new(Vec::new());
            crate::core::globals::registry_set(self.key(), list);
            list
        });
        crate::container::list_append(list, callback);
    }

    /// Runs the callbacks in registration order, the `before` ones reversed.
    /// Like CPython an exception is reported and does not stop the fork.
    pub(crate) fn run(self) {
        let Some(mut callbacks) = crate::core::globals::registry_get(self.key())
            .and_then(value::as_list)
            .map(|items| items.to_vec())
        else {
            return;
        };
        if matches!(self, AtFork::Before) {
            callbacks.reverse();
        }
        let roots = crate::heap::root_values(&callbacks);
        for callback in callbacks {
            crate::builtins::call(callback, 0, std::ptr::null());
            if exc::pending() {
                exc::report_unraisable(exc::pending_value(), callback, "");
            }
        }
        crate::heap::release_roots(roots);
    }
}

/// Keyword-aware `os` dispatch. Only `os.listdir` declares dynamic keywords;
/// its single `path` parameter has already been moved into the positional
/// slot by the binder, so any remaining name is unknown.
fn os_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    if function == "structseq.__replace__" {
        return times_result_replace(args, &keywords);
    }
    if function == "dup2" {
        let mut inheritable = true;
        if let Some(slot) = args.get(2).copied() {
            inheritable = slot == NONE || value::truthy(slot);
        }
        for (name, item) in keywords {
            match name.as_str() {
                "inheritable" => {
                    if args.len() > 2 {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "dup2() got multiple values for argument 'inheritable'",
                        );
                    }
                    inheritable = item == NONE || value::truthy(item);
                }
                other => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("dup2() got an unexpected keyword argument '{other}'"),
                    )
                }
            }
        }
        return os_dup2(args, inheritable);
    }
    if function == "register_at_fork" {
        if !args.is_empty() || keywords.is_empty() {
            return exc::raise_with_message(
                TYPE_ERROR,
                "At least one argument is required and all must be passed by keyword.",
            );
        }
        let mut hooks = Vec::with_capacity(keywords.len());
        for (name, callback) in keywords {
            let hook = match name.as_str() {
                "before" => AtFork::Before,
                "after_in_child" => AtFork::AfterInChild,
                "after_in_parent" => AtFork::AfterInParent,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "os.register_at_fork() got an unexpected keyword argument '{name}'"
                        ),
                    )
                }
            };
            if !value::truthy(crate::builtins::callable(callback)) {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{name}' must be callable, not {}",
                        value::type_name(callback)
                    ),
                );
            }
            hooks.push((hook, callback));
        }
        for (hook, callback) in hooks {
            hook.register(callback);
        }
        return NONE;
    }
    if function == "get_exec_path" {
        let mut env = args.first().copied().unwrap_or(NONE);
        for (name, value) in keywords {
            match name.as_str() {
                "env" => env = value,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "os.get_exec_path() got an unexpected keyword argument '{name}'"
                        ),
                    )
                }
            }
        }
        return os_get_exec_path(&[env]);
    }
    if function == "posix_spawn" {
        let mut bound = args.to_vec();
        for (name, value) in keywords {
            let slot = match name.as_str() {
                "file_actions" => 3,
                "setpgroup" => 4,
                "resetids" => 5,
                "setsid" => 6,
                "setsigmask" => 7,
                "setsigdef" => 8,
                "scheduler" => 9,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("os.posix_spawn() got an unexpected keyword argument '{name}'"),
                    )
                }
            };
            while bound.len() <= slot {
                bound.push(NONE);
            }
            if bound[slot] != NONE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("os.posix_spawn() got multiple values for argument '{name}'"),
                );
            }
            bound[slot] = value;
        }
        return os_posix_spawn(&bound);
    }
    // `os.lstat(path, *, dir_fd=None)` is the only os function whose spec
    // currently declares a keyword. The runtime accepts `dir_fd=None` (there
    // is no descriptor-relative lookup yet) and rejects unknown or non-None
    // values with the same errors as the positional path.
    if function == "lstat" {
        let path = args.first().copied().unwrap_or(NONE);
        let mut dir_fd = args.get(1).copied().unwrap_or(NONE);
        for (name, value) in keywords {
            match name.as_str() {
                "dir_fd" => dir_fd = value,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("os.lstat() got an unexpected keyword argument '{name}'"),
                    )
                }
            }
        }
        return os_lstat(&[path, dir_fd]);
    }
    if function == "chmod" || function == "mknod" {
        // `chmod(path, mode, *, dir_fd=None, follow_symlinks=True)` and
        // `mknod(path, mode=0o600, device=0, *, dir_fd=None)`. A spec may
        // declare the keyword-only names as leading parameters (the binder
        // then places them positionally); anything still in `keywords` is
        // one of these slots and must fill it exactly once.
        let mut bound = args.to_vec();
        for (name, value) in keywords {
            let slot = match (function, name.as_str()) {
                ("chmod", "dir_fd") => 2,
                ("chmod", "follow_symlinks") => 3,
                ("mknod", "dir_fd") => 3,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("os.{function}() got an unexpected keyword argument '{name}'"),
                    )
                }
            };
            while bound.len() <= slot {
                bound.push(NONE);
            }
            if bound[slot] != NONE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("os.{function}() got multiple values for argument '{name}'"),
                );
            }
            bound[slot] = value;
        }
        return if function == "chmod" {
            os_chmod(&bound)
        } else {
            os_mknod(&bound)
        };
    }
    if let Some((name, _)) = keywords.into_iter().next() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("os.{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    os_call(function, args)
}

/// `os.mkdir(path, mode=0o777, *, dir_fd=None)`: creates one directory with
/// the requested permission bits (subject to the process umask), through
/// `mkdir(2)` so `mode` is honoured instead of using `std::fs` defaults.
fn os_mkdir(args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(2) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mkdir: dir_fd is not supported",
            );
        }
    }
    let Some((path_os, path)) = os_filesystem_operand(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mkdir() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o777,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mkdir() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path_os.as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a valid NUL-terminated path for this call.
        let result = unsafe { libc::mkdir(c_path.as_ptr(), mode as libc::mode_t) };
        if result != 0 {
            return os_syscall_error("mkdir", std::io::Error::last_os_error(), Some(&path));
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        match std::fs::create_dir(&path_os) {
            Ok(()) => NONE,
            Err(error) => os_syscall_error("mkdir", error, Some(&path)),
        }
    }
}

/// `os.chown(path, uid, gid, *, dir_fd=None, follow_symlinks=True)`.
fn os_chown(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(uid) = args.get(1).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "chown() uid must be an integer");
    };
    let Some(gid) = args.get(2).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "chown() gid must be an integer");
    };
    if args.get(3).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.chown: dir_fd is not supported");
    }
    let follow_symlinks = match args.get(4).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some((path_os, path)) = os_filesystem_operand(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chown() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path_os.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is NUL-terminated and the ids are plain integers.
        let result = unsafe {
            if follow_symlinks {
                libc::chown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t)
            } else {
                libc::fchownat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    uid as libc::uid_t,
                    gid as libc::gid_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            }
        };
        if result != 0 {
            return os_stat_error(std::io::Error::last_os_error(), &path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "chown: ownership is unavailable on this platform",
        )
    }
}

/// `os.utime(path, times=None, *, ns=None, dir_fd=None,
/// follow_symlinks=True)`.
///
/// `times` is a `(atime, mtime)` pair in seconds (floats are accepted), `ns`
/// is the same pair in nanoseconds, and neither means "now".
fn os_utime(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    if args.get(3).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.utime: dir_fd is not supported");
    }
    let follow_symlinks = match args.get(4).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some((path_os, path)) = os_filesystem_operand(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "utime() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let times_arg = args.get(1).copied().unwrap_or(NONE);
    let ns_arg = args.get(2).copied().unwrap_or(NONE);
    if times_arg != NONE && ns_arg != NONE {
        return exc::raise_with_message(
            VALUE_ERROR,
            "utime: you may specify either 'times' or 'ns' but not both",
        );
    }
    let pair = |value: i64| -> Option<(i64, i64)> {
        let items = value::as_tuple(value)
            .map(|items| items.to_vec())
            .or_else(|| value::as_list(value).map(|items| items.to_vec()))?;
        if items.len() != 2 {
            return None;
        }
        Some((items[0], items[1]))
    };
    let timespec = |seconds: f64| libc::timespec {
        tv_sec: seconds.floor() as libc::time_t,
        tv_nsec: ((seconds.fract()) * 1_000_000_000.0).round() as libc::c_long,
    };
    let mut stamp = [libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_NOW,
    }; 2];
    if ns_arg != NONE {
        let Some((atime, mtime)) = pair(ns_arg) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns must be a pair of integers");
        };
        let Some(atime) = value::as_integer(atime) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns values must be integers");
        };
        let Some(mtime) = value::as_integer(mtime) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns values must be integers");
        };
        stamp[0] = libc::timespec {
            tv_sec: (atime / 1_000_000_000) as libc::time_t,
            tv_nsec: (atime % 1_000_000_000) as libc::c_long,
        };
        stamp[1] = libc::timespec {
            tv_sec: (mtime / 1_000_000_000) as libc::time_t,
            tv_nsec: (mtime % 1_000_000_000) as libc::c_long,
        };
    } else if times_arg != NONE {
        let Some((atime, mtime)) = pair(times_arg) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "utime: times must be a (atime, mtime) pair",
            );
        };
        let (Some(atime), Some(mtime)) = (value::as_float(atime), value::as_float(mtime)) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: times values must be numbers");
        };
        stamp = [timespec(atime), timespec(mtime)];
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path_os.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        let flags = if follow_symlinks {
            0
        } else {
            libc::AT_SYMLINK_NOFOLLOW
        };
        // SAFETY: `c_path` is NUL-terminated and `stamp` holds two valid
        // `timespec` values.
        let result =
            unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), stamp.as_ptr(), flags) };
        if result != 0 {
            return os_stat_error(std::io::Error::last_os_error(), &path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (stamp, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "utime: timestamps are unavailable on this platform",
        )
    }
}

/// `os.chmod(path, mode, *, dir_fd=None, follow_symlinks=True)`.
///
/// The permission bits go straight to `chmod(2)` (or `fchmodat(2)` with
/// `AT_SYMLINK_NOFOLLOW` when links must not be followed) so every mode bit
/// reaches the filesystem, including the setuid/setgid/sticky bits that
/// `std::fs::set_permissions` would round-trip through a lossier
/// representation. Platforms whose `fchmodat` cannot avoid following a link
/// report CPython's `NotImplementedError`, and a non-`None` `dir_fd` is
/// rejected like the other descriptor-relative `os` entry points.
fn os_chmod(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(mode) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "chmod() missing required argument 'mode' (pos 2)",
        );
    };
    let Some(mode) = value::as_integer(mode) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chmod() mode must be an integer, not {}",
                value::type_name(mode)
            ),
        );
    };
    if let Some(dir_fd) = args.get(2).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.chmod: dir_fd is not supported",
            );
        }
    }
    let follow_symlinks = match args.get(3).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some((path_os, path)) = os_filesystem_operand(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chmod() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path_os.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a NUL-terminated path and the mode is a plain
        // bitfield; both calls only read their arguments.
        let result = unsafe {
            if follow_symlinks {
                libc::chmod(c_path.as_ptr(), mode as libc::mode_t)
            } else {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    mode as libc::mode_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            }
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if !follow_symlinks
                && matches!(
                    error.raw_os_error(),
                    Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP
                )
            {
                return exc::raise_with_message(
                    NOT_IMPLEMENTED_ERROR,
                    "chmod: follow_symlinks unavailable on this platform",
                );
            }
            return os_stat_error(error, &path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "chmod: mode bits are unavailable on this platform",
        )
    }
}

/// `os.mknod(path, mode=0o600, device=0, *, dir_fd=None)`.
///
/// This is the real `mknod(2)`: a regular file, FIFO, socket or (where the
/// process holds `CAP_MKNOD`) device node is created according to the file
/// type bits in `mode`. The kernel's verdict is authoritative, so an
/// unprivileged device-node request surfaces its `OSError`/`EPERM` unchanged
/// instead of being special-cased.
fn os_mknod(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    if let Some(dir_fd) = args.get(3).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mknod: dir_fd is not supported",
            );
        }
    }
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o600,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mknod() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    let device = match args.get(2).copied() {
        None | Some(NONE) => 0,
        Some(device) => match value::as_integer(device) {
            Some(device) => device,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mknod() device must be an integer, not {}",
                        value::type_name(device)
                    ),
                )
            }
        },
    };
    let Some((path_os, _)) = os_filesystem_operand(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mknod() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path_os.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a NUL-terminated path; `mknod` only reads the
        // pointed-to string and the scalar mode/device arguments.
        let result =
            unsafe { libc::mknod(c_path.as_ptr(), mode as libc::mode_t, device as libc::dev_t) };
        if result != 0 {
            // CPython's `mknod` reports the bare errno (no filename), keeping
            // the OSError subtype implied by the code.
            return os_syscall_error("mknod", std::io::Error::last_os_error(), None);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, device);
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "mknod unavailable on this platform")
    }
}

/// `os.getpgrp()`: the process group of the calling process.
fn os_getpgrp(_args: &[i64]) -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: `getpgrp` has no preconditions and cannot fail.
        encode_int(i64::from(unsafe { libc::getpgrp() }))
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getpgrp unavailable")
    }
}

/// `os.getpgid(pid)`: the process group of `pid`.
fn os_getpgid(args: &[i64]) -> i64 {
    let Some(pid) = args.first().copied().and_then(value::as_integer) else {
        let argument = args.first().copied().unwrap_or(NONE);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "getpgid() argument must be an integer, not {}",
                value::type_name(argument)
            ),
        );
    };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "getpgid(): pid is out of range");
    };
    #[cfg(unix)]
    {
        // SAFETY: `getpgid` accepts any pid value; the kernel reports errors.
        let result = unsafe { libc::getpgid(pid) };
        if result == -1 {
            return os_syscall_error("getpgid", std::io::Error::last_os_error(), None);
        }
        encode_int(i64::from(result))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getpgid unavailable")
    }
}

/// `os.getsid(pid)`: the session id of `pid` (`0` means the caller).
fn os_getsid(args: &[i64]) -> i64 {
    let Some(pid) = args.first().copied().and_then(value::as_integer) else {
        let argument = args.first().copied().unwrap_or(NONE);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "getsid() argument must be an integer, not {}",
                value::type_name(argument)
            ),
        );
    };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "getsid(): pid is out of range");
    };
    #[cfg(unix)]
    {
        // SAFETY: `getsid` accepts any pid value; the kernel reports errors.
        let result = unsafe { libc::getsid(pid) };
        if result == -1 {
            return os_error_from_io("getsid", std::io::Error::last_os_error(), None);
        }
        encode_int(i64::from(result))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getsid unavailable")
    }
}

/// `os.getgroups()`: the supplementary group ids of the process.
fn os_getgroups() -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: querying with a null buffer returns the required count.
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count < 0 {
            return os_error_from_io("getgroups", std::io::Error::last_os_error(), None);
        }
        let mut groups: Vec<libc::gid_t> = vec![0; count as usize];
        // SAFETY: `groups` has room for exactly `count` entries.
        let result = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        if result < 0 {
            return os_error_from_io("getgroups", std::io::Error::last_os_error(), None);
        }
        groups.truncate(result as usize);
        value::list_new(
            groups
                .into_iter()
                .map(|group| {
                    let group = i64::from(group);
                    value::encode_int(group)
                        .unwrap_or_else(|| value::bigint_new(BigInt::from(group)))
                })
                .collect(),
        )
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getgroups unavailable")
    }
}

/// `os.mkfifo(path, mode=0o666, *, dir_fd=None)`: creates a FIFO.
fn os_mkfifo(args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(2) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mkfifo: dir_fd is not supported",
            );
        }
    }
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(path) = os_path_os_string(path_value) else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mkfifo() argument must be a path, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o666,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => match libc::mode_t::try_from(mode & 0o7777) {
                Ok(mode) => mode,
                Err(_) => {
                    return exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "mkfifo(): mode is out of range",
                    )
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mkfifo() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a valid NUL-terminated path.
        let result = unsafe { libc::mkfifo(c_path.as_ptr(), mode) };
        if result != 0 {
            let shown = path.to_string_lossy().into_owned();
            return os_syscall_error("mkfifo", std::io::Error::last_os_error(), Some(&shown));
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.mkfifo unavailable")
    }
}

/// Builds `os.struct_rusage` from a `libc::rusage`.
#[cfg(unix)]
fn os_rusage_value(usage: &libc::rusage) -> i64 {
    let timeval = |time: libc::timeval| {
        value::float_new(time.tv_sec as f64 + time.tv_usec as f64 / 1_000_000.0)
    };
    structseq_new(
        &RUSAGE_LAYOUT,
        vec![
            timeval(usage.ru_utime),
            timeval(usage.ru_stime),
            stat_int(i128::from(usage.ru_maxrss)),
            stat_int(i128::from(usage.ru_ixrss)),
            stat_int(i128::from(usage.ru_idrss)),
            stat_int(i128::from(usage.ru_isrss)),
            stat_int(i128::from(usage.ru_minflt)),
            stat_int(i128::from(usage.ru_majflt)),
            stat_int(i128::from(usage.ru_nswap)),
            stat_int(i128::from(usage.ru_inblock)),
            stat_int(i128::from(usage.ru_oublock)),
            stat_int(i128::from(usage.ru_msgsnd)),
            stat_int(i128::from(usage.ru_msgrcv)),
            stat_int(i128::from(usage.ru_nsignals)),
            stat_int(i128::from(usage.ru_nvcsw)),
            stat_int(i128::from(usage.ru_nivcsw)),
        ],
    )
}

/// `os.times_result`: the five `times(2)` counters, all exposed as `float`.
static TIMES_RESULT_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "os.times_result",
    module: "os",
    type_name: "times_result",
    sequence: &[
        "user",
        "system",
        "children_user",
        "children_system",
        "elapsed",
    ],
    unnamed: 0,
    extras: &[],
};

/// Cached `os.times_result` class. The class owns its `__init__` binding so
/// the five values can be passed positionally, and carries the `_fields`
/// tuple plus the `__replace__` hook `copy.replace` looks up on the class.
fn times_result_class() -> i64 {
    const KEY: &str = "os.times_result.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = [
        ("__init__", "times_result.__init__"),
        ("__len__", "structseq.__len__"),
        ("__getitem__", "structseq.__getitem__"),
        ("__iter__", "structseq.__iter__"),
        ("__repr__", "structseq.__repr__"),
        ("__eq__", "structseq.__eq__"),
        ("__replace__", "structseq.__replace__"),
    ];
    let mut entries = Vec::with_capacity(methods.len());
    let mut values = Vec::with_capacity(methods.len());
    for (attribute, method) in methods {
        let function = value::native_function_new("os", method, 2);
        values.push(function);
        entries.push((attribute.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new("times_result".to_string(), NONE, entries);
    let class_roots = heap::root_values(&[class]);
    value::class_set_attr(
        class,
        "n_fields".to_string(),
        encode_int(TIMES_RESULT_LAYOUT.n_fields() as i64),
    );
    value::class_set_attr(
        class,
        "n_sequence_fields".to_string(),
        encode_int(TIMES_RESULT_LAYOUT.n_sequence() as i64),
    );
    value::class_set_attr(
        class,
        "n_unnamed_fields".to_string(),
        encode_int(TIMES_RESULT_LAYOUT.unnamed as i64),
    );
    let names: Vec<i64> = TIMES_RESULT_LAYOUT
        .sequence
        .iter()
        .map(|name| value::str_from_bytes(name.as_bytes()))
        .collect();
    let fields = value::tuple_new(names);
    let field_roots = heap::root_values(&[fields]);
    value::class_set_attr(class, "__match_args__".to_string(), fields);
    value::class_set_attr(class, "_fields".to_string(), fields);
    globals::registry_set(KEY, class);
    heap::release_roots(field_roots);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// `os.times()`: process, children and elapsed times in clock ticks.
#[cfg(unix)]
fn os_times() -> i64 {
    let mut usage: libc::tms = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` points at a writable `struct tms`.
    let elapsed = unsafe { libc::times(&mut usage) };
    if elapsed == -1 {
        return os_error_from_io("times", std::io::Error::last_os_error(), None);
    }
    let ticks = clock_ticks();
    let seconds = |clock: libc::clock_t| value::float_new(clock as f64 / ticks);
    times_result_new(vec![
        seconds(usage.tms_utime),
        seconds(usage.tms_stime),
        seconds(usage.tms_cutime),
        seconds(usage.tms_cstime),
        value::float_new(elapsed as f64 / ticks),
    ])
}

/// Clock ticks per second (`sysconf(_SC_CLK_TCK)`, falling back to 100).
#[cfg(unix)]
fn clock_ticks() -> f64 {
    // SAFETY: `sysconf` only reads the process configuration.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as f64
    } else {
        100.0
    }
}

/// Non-Unix `os.times()`: the platform has no `times(2)`, so the counters are
/// zero and only the shape matches CPython.
#[cfg(not(unix))]
fn os_times() -> i64 {
    times_result_new(vec![value::float_new(0.0); 5])
}

/// Matches an instance of the `times_result` layout. The shared struct-sequence
/// engine only resolves the layouts it declares, so its methods need this
/// fallback for `times_result`.
fn times_result_layout_for(instance: i64) -> Option<&'static StructSeqLayout> {
    let class = value::instance_class_value(instance)?;
    let name = value::class_display_name(class)?;
    (name == TIMES_RESULT_LAYOUT.type_name).then_some(&TIMES_RESULT_LAYOUT)
}

/// Builds a `times_result` instance from the full five-slot vector.
fn times_result_new(values: Vec<i64>) -> i64 {
    let instance = value::instance_new(times_result_class());
    let roots = heap::root_values(&[instance]);
    let _ = store_times_result(instance, values);
    heap::release_roots(roots);
    instance
}

/// `times_result.__init__`: accepts the CPython sequence form and the
/// five-value positional form.
fn times_result_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "times_result() missing self");
    };
    if args.len() == TIMES_RESULT_LAYOUT.n_sequence() + 1 {
        store_times_result(instance, args[1..].to_vec())
    } else {
        structseq_init(&TIMES_RESULT_LAYOUT, args)
    }
}

/// Publishes a full `times_result` slot vector on an instance.
fn store_times_result(instance: i64, values: Vec<i64>) -> i64 {
    let roots = heap::root_values(&[instance]);
    let value_roots = heap::root_values(&values);
    let tuple = value::tuple_new(values.clone());
    let tuple_roots = heap::root_values(&[tuple]);
    value::instance_setattr(instance, STRUCTSEQ_VALUES.to_string(), tuple);
    for (index, name) in TIMES_RESULT_LAYOUT.named_slots() {
        value::instance_setattr(instance, name.to_string(), values[index]);
    }
    heap::release_roots(tuple_roots);
    heap::release_roots(value_roots);
    heap::release_roots(roots);
    NONE
}

/// Method dispatch for the `times_result` layout (shared `structseq.*` set).
fn times_result_method_call(function: &str, args: &[i64]) -> Option<i64> {
    let method = function.strip_prefix("structseq.")?;
    let instance = args.first().copied()?;
    let layout = times_result_layout_for(instance)?;
    Some(match method {
        "__len__" => encode_int(layout.n_sequence() as i64),
        "__getitem__" => {
            let Some(values) = structseq_values(instance) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__getitem__' requires a struct sequence",
                ));
            };
            let Some(&key) = args.get(1) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "__getitem__() missing key",
                ));
            };
            let sequence = value::tuple_new(values[..layout.n_sequence()].to_vec());
            // Python slices arrive as `slice` instances; the direct container
            // path has no object protocol, so honour the bounds here.
            if value::instance_class_value(key) == Some(crate::builtins::slice_class()) {
                let start = value::instance_attr(key, "start").unwrap_or(NONE);
                let stop = value::instance_attr(key, "stop").unwrap_or(NONE);
                let step = value::instance_attr(key, "step").unwrap_or(NONE);
                let roots = heap::root_values(&[sequence, start, stop, step]);
                let sliced = container::slice(sequence, start, stop, step);
                heap::release_roots(roots);
                return Some(sliced);
            }
            container::subscript(sequence, key)
        }
        "__iter__" => {
            let Some(values) = structseq_values(instance) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__iter__' requires a struct sequence",
                ));
            };
            let sequence = value::tuple_new(values[..layout.n_sequence()].to_vec());
            iter::iter_of(sequence)
        }
        "__repr__" => {
            let Some(values) = structseq_values(instance) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__repr__' requires a struct sequence",
                ));
            };
            let mut text = format!("{}(", layout.name);
            for (index, name) in layout.sequence.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                text.push_str(name);
                text.push('=');
                text.push_str(&value::to_string(values[index]));
            }
            text.push(')');
            value::str_alloc(text)
        }
        "__eq__" => {
            let Some(left) = args.first().copied().and_then(structseq_values) else {
                return Some(value::NOT_IMPLEMENTED);
            };
            let other = args.get(1).copied().unwrap_or(NONE);
            let right = if let Some(right) = structseq_values(other) {
                right
            } else if let Some(items) = value::as_tuple(other) {
                items.to_vec()
            } else if let Some(items) = value::as_list(other) {
                items.to_vec()
            } else {
                return Some(value::NOT_IMPLEMENTED);
            };
            if right.len() != layout.n_sequence() {
                return Some(FALSE);
            }
            for index in 0..layout.n_sequence() {
                let equal = ops::binop(ops::OP_EQ, left[index], right[index]);
                if exc::pending() {
                    return Some(NONE);
                }
                if !value::truthy(equal) {
                    return Some(FALSE);
                }
            }
            TRUE
        }
        _ => return None,
    })
}

/// `structseq.__replace__`: rebuilds the value with named fields replaced.
fn times_result_replace(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "__replace__() missing self");
    };
    let Some(layout) = times_result_layout_for(instance) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "__replace__() is not supported for this struct sequence",
        );
    };
    let Some(mut values) = structseq_values(instance) else {
        return exc::raise_with_message(TYPE_ERROR, "__replace__() requires a struct sequence");
    };
    let mut unknown = Vec::new();
    for (name, replacement) in keywords {
        match layout.slot_for(name) {
            Some(slot) => values[slot] = *replacement,
            None => unknown.push(name.as_str()),
        }
    }
    if !unknown.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("Got unexpected field name(s): {unknown:?}"),
        );
    }
    times_result_new(values)
}

/// Shared body of `os.wait3(options)` and `os.wait4(pid, options)`.
///
/// Both return CPython's `(pid, status, rusage)` triple; a `WNOHANG` call
/// that has no child to report yields `(0, 0, zeroed rusage)`.
#[cfg(unix)]
fn os_wait_rusage(pid: Option<i64>, options: i64) -> i64 {
    let Ok(options) = libc::c_int::try_from(options) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "wait: options is out of range");
    };
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut status: libc::c_int = 0;
    // SAFETY: `usage` and `status` are valid writable buffers.
    let reaped = unsafe {
        match pid {
            Some(pid) => {
                let Ok(pid) = libc::pid_t::try_from(pid) else {
                    return exc::raise_with_message(OVERFLOW_ERROR, "wait4(): pid is out of range");
                };
                libc::wait4(pid, &mut status, options, &mut usage)
            }
            None => libc::wait4(-1, &mut status, options, &mut usage),
        }
    };
    if reaped == -1 {
        return os_syscall_error("wait", std::io::Error::last_os_error(), None);
    }
    let reaped = encode_int(i64::from(reaped));
    let status = encode_int(i64::from(status));
    let usage = os_rusage_value(&usage);
    let roots = heap::root_values(&[reaped, status, usage]);
    let triple = value::tuple_new(vec![reaped, status, usage]);
    heap::release_roots(roots);
    triple
}

#[cfg(unix)]
fn os_wait3(args: &[i64]) -> i64 {
    let options = match args.first().copied() {
        None | Some(NONE) => 0,
        Some(options) => match value::as_integer(options) {
            Some(options) => options,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "wait3() argument must be an integer, not {}",
                        value::type_name(options)
                    ),
                )
            }
        },
    };
    os_wait_rusage(None, options)
}

#[cfg(not(unix))]
fn os_wait3(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.wait3 unavailable")
}

#[cfg(unix)]
fn os_wait4(args: &[i64]) -> i64 {
    let pid = args.first().copied().unwrap_or(NONE);
    let options = args.get(1).copied().unwrap_or(NONE);
    let (Some(pid), Some(options)) = (value::as_integer(pid), value::as_integer(options)) else {
        return exc::raise_with_message(TYPE_ERROR, "wait4() arguments must be integers");
    };
    os_wait_rusage(Some(pid), options)
}

#[cfg(not(unix))]
fn os_wait4(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.wait4 unavailable")
}

/// Bytes of an extended-attribute name: `str` is UTF-8 encoded, `bytes` is
/// used verbatim.
fn os_xattr_name(argument: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(argument) {
        return Some(text.as_bytes().to_vec());
    }
    os_bytes_operand(argument)
}

/// Path/name/argument triple shared by the extended-attribute calls.
fn os_xattr_targets(
    args: &[i64],
    attribute_slot: Option<usize>,
) -> Option<(CString, Option<CString>)> {
    let path_value = args.first().copied().unwrap_or(NONE);
    let path = os_path_os_string(path_value)?;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let name = match attribute_slot {
        Some(slot) => {
            let argument = args.get(slot).copied().unwrap_or(NONE);
            let bytes = os_xattr_name(argument)?;
            Some(CString::new(bytes).ok()?)
        }
        None => None,
    };
    Some((path, name))
}

/// `os.getxattr(path, attribute, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_getxattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "getxattr() arguments must be str or bytes");
    };
    let follow = args.get(2).copied().is_none_or(value::truthy);
    let call = |buffer: *mut libc::c_void, size: usize| -> isize {
        // SAFETY: the caller supplies a buffer of `size` bytes (or NULL/0).
        unsafe {
            if follow {
                libc::getxattr(path.as_ptr(), name.as_ptr(), buffer, size)
            } else {
                libc::lgetxattr(path.as_ptr(), name.as_ptr(), buffer, size)
            }
        }
    };
    let size = call(std::ptr::null_mut(), 0);
    if size < 0 {
        return os_syscall_error("getxattr", std::io::Error::last_os_error(), None);
    }
    let mut buffer = vec![0u8; size as usize];
    if size > 0 {
        let read = call(buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if read < 0 {
            return os_syscall_error("getxattr", std::io::Error::last_os_error(), None);
        }
        buffer.truncate(read as usize);
    }
    value::bytes_new(buffer)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_getxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getxattr unavailable")
}

/// `os.setxattr(path, attribute, value, flags=0, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_setxattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "setxattr() arguments must be str or bytes");
    };
    let Some(data) = args.get(2).copied().and_then(value::as_bytes) else {
        return exc::raise_with_message(TYPE_ERROR, "setxattr() value must be bytes");
    };
    let flags = args
        .get(3)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0);
    let Ok(flags) = libc::c_int::try_from(flags) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "setxattr(): flags is out of range");
    };
    let follow = args.get(4).copied().is_none_or(value::truthy);
    // SAFETY: `data` lives for the call and `path`/`name` are NUL-terminated.
    let result = unsafe {
        if follow {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                flags,
            )
        } else {
            libc::lsetxattr(
                path.as_ptr(),
                name.as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                flags,
            )
        }
    };
    if result != 0 {
        return os_syscall_error("setxattr", std::io::Error::last_os_error(), None);
    }
    NONE
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_setxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.setxattr unavailable")
}

/// `os.listxattr(path, *, follow_symlinks=True)`: the attribute names.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_listxattr(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(path) = os_path_os_string(path_value) else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(TYPE_ERROR, "listxattr() argument must be a path");
    };
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    let follow = args.get(1).copied().is_none_or(value::truthy);
    let call = |buffer: *mut libc::c_char, size: usize| -> isize {
        // SAFETY: the caller supplies a buffer of `size` bytes (or NULL/0).
        unsafe {
            if follow {
                libc::listxattr(path.as_ptr(), buffer, size)
            } else {
                libc::llistxattr(path.as_ptr(), buffer, size)
            }
        }
    };
    let size = call(std::ptr::null_mut(), 0);
    if size < 0 {
        return os_syscall_error("listxattr", std::io::Error::last_os_error(), None);
    }
    let mut buffer = vec![0u8; size as usize];
    if size > 0 {
        let read = call(buffer.as_mut_ptr() as *mut libc::c_char, buffer.len());
        if read < 0 {
            return os_syscall_error("listxattr", std::io::Error::last_os_error(), None);
        }
        buffer.truncate(read as usize);
    }
    let as_bytes = value::as_bytes(path_value).is_some();
    let mut items = Vec::new();
    let mut roots = Vec::new();
    for name in buffer
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let item = if as_bytes {
            value::bytes_new(name.to_vec())
        } else {
            value::str_from_bytes(name)
        };
        roots.push(heap::root_values(&[item]));
        items.push(item);
    }
    let list = value::list_new(items);
    for root in roots.into_iter().rev() {
        heap::release_roots(root);
    }
    list
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_listxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.listxattr unavailable")
}

/// `os.removexattr(path, attribute, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_removexattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "removexattr() arguments must be str or bytes");
    };
    let follow = args.get(2).copied().is_none_or(value::truthy);
    // SAFETY: `path` and `name` are NUL-terminated C strings.
    let result = unsafe {
        if follow {
            libc::removexattr(path.as_ptr(), name.as_ptr())
        } else {
            libc::lremovexattr(path.as_ptr(), name.as_ptr())
        }
    };
    if result != 0 {
        return os_syscall_error("removexattr", std::io::Error::last_os_error(), None);
    }
    NONE
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_removexattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.removexattr unavailable")
}

// `os.popen` (CPython's `_wrap_close` semantics)
//
// The child is a real POSIX shell process. Its stream is read/written through
// the runtime's own buffered handles; `close` waits for the process and
// returns `None` for a zero exit status or the wait status (`code << 8`) for a
// non-zero one, exactly like `Lib/os.py`'s `popen`.

struct PopenState {
    child: Option<std::process::Child>,
    reader: Option<std::io::BufReader<std::process::ChildStdout>>,
    writer: Option<std::process::ChildStdin>,
    binary: bool,
}

static POPENS: LazyLock<Mutex<HashMap<u64, PopenState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static POPEN_IDS: AtomicU64 = AtomicU64::new(1);

fn popen_registry() -> MutexGuard<'static, HashMap<u64, PopenState>> {
    POPENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const POPEN_ID: &str = "_hydro_popen_id";

/// Cached class of the object `os.popen` returns.
fn popen_class() -> i64 {
    const KEY: &str = "os.popen.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = [
        ("read", "popen.read"),
        ("readline", "popen.readline"),
        ("readlines", "popen.readlines"),
        ("write", "popen.write"),
        ("writelines", "popen.writelines"),
        ("close", "popen.close"),
        ("flush", "popen.flush"),
        ("__enter__", "popen.__enter__"),
        ("__exit__", "popen.__exit__"),
        ("__iter__", "popen.__iter__"),
        ("__next__", "popen.__next__"),
    ];
    let mut entries = Vec::with_capacity(methods.len() + 1);
    let mut values = Vec::with_capacity(methods.len() + 1);
    for (method, function_name) in methods {
        let function = value::native_function_new("os", function_name, 2);
        values.push(function);
        entries.push((method.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new("popen".to_string(), NONE, entries);
    let class_roots = heap::root_values(&[class]);
    // `closed` is a real instance attribute the close path updates.
    value::class_set_attr(class, "closed".to_string(), FALSE);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

fn popen_id(instance: i64) -> Option<u64> {
    value::instance_attr(instance, POPEN_ID)
        .and_then(value::as_integer)
        .and_then(|id| u64::try_from(id).ok())
}

fn popen_is_closed(instance: i64) -> bool {
    value::instance_attr(instance, "closed").is_some_and(value::truthy)
}

fn popen_set_closed(instance: i64) {
    value::instance_setattr(instance, "closed".to_string(), TRUE);
}

/// `os.popen(cmd, mode='r', buffering=-1)`: the CPython `_wrap_close` object.
fn os_popen(args: &[i64]) -> i64 {
    let command_value = args.first().copied().unwrap_or(NONE);
    let Some(command) = value::as_str(command_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "invalid cmd type ({}, expected string)",
                value::type_name(command_value)
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("invalid mode type ({})", value::type_name(mode)),
                )
            }
        },
    };
    if mode != "r" && mode != "w" && mode != "rb" && mode != "wb" {
        return exc::raise_with_message(VALUE_ERROR, &format!("invalid mode '{mode}'"));
    }
    if let Some(buffering) = args.get(2).copied() {
        if buffering == NONE || value::as_integer(buffering) == Some(0) {
            return exc::raise_with_message(
                VALUE_ERROR,
                "popen() does not support unbuffered streams",
            );
        }
    }
    const SHELLS: [&str; 2] = ["/bin/sh", "/usr/bin/sh"];
    let Some(shell) = SHELLS
        .iter()
        .find(|shell| std::path::Path::new(shell).exists())
    else {
        return os_syscall_error(
            "popen",
            std::io::Error::new(std::io::ErrorKind::NotFound, "no shell found"),
            None,
        );
    };
    let mut command_builder = std::process::Command::new(shell);
    command_builder.arg("-c").arg(command);
    let binary = mode.ends_with('b');
    if mode.starts_with('r') {
        command_builder.stdout(std::process::Stdio::piped());
    } else {
        command_builder.stdin(std::process::Stdio::piped());
    }
    let mut child = match command_builder.spawn() {
        Ok(child) => child,
        Err(error) => return os_syscall_error("popen", error, None),
    };
    let reader = child.stdout.take().map(std::io::BufReader::new);
    let writer = child.stdin.take();
    let id = POPEN_IDS.fetch_add(1, Ordering::Relaxed);
    popen_registry().insert(
        id,
        PopenState {
            child: Some(child),
            reader,
            writer,
            binary,
        },
    );
    let instance = value::instance_new(popen_class());
    let roots = heap::root_values(&[instance]);
    value::instance_setattr(instance, POPEN_ID.to_string(), encode_int(id as i64));
    value::instance_setattr(instance, "closed".to_string(), FALSE);
    heap::release_roots(roots);
    instance
}

fn popen_io_closed_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.")
}

fn popen_read_bytes(instance: i64, size: Option<i64>) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let id = popen_id(instance)?;
    let mut state = popen_registry();
    let entry = state.get_mut(&id)?;
    let mut reader = entry.reader.take()?;
    let mut data = Vec::new();
    let result = match size {
        Some(limit) if limit >= 0 => reader
            .by_ref()
            .take(limit as u64)
            .read_to_end(&mut data)
            .map(|_| ()),
        _ => reader.read_to_end(&mut data).map(|_| ()),
    };
    entry.reader = Some(reader);
    match result {
        Ok(()) => Some(data),
        Err(error) => {
            os_syscall_error("popen", error, None);
            None
        }
    }
}

fn popen_readline_bytes(instance: i64, size: Option<i64>) -> Option<Vec<u8>> {
    use std::io::BufRead as _;
    use std::io::Read as _;
    let id = popen_id(instance)?;
    let mut state = popen_registry();
    let entry = state.get_mut(&id)?;
    let mut reader = entry.reader.take()?;
    let mut data = Vec::new();
    let limit = size.filter(|limit| *limit > 0).map(|limit| limit as u64);
    let result = match limit {
        Some(limit) => reader
            .by_ref()
            .take(limit)
            .read_until(b'\n', &mut data)
            .map(|_| ()),
        None => reader.read_until(b'\n', &mut data).map(|_| ()),
    };
    entry.reader = Some(reader);
    match result {
        Ok(()) => Some(data),
        Err(error) => {
            os_syscall_error("popen", error, None);
            None
        }
    }
}

fn popen_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, &format!("popen.{method}() missing self"));
    };
    match method {
        "__enter__" => instance,
        "__exit__" => {
            popen_close(instance);
            FALSE
        }
        "__iter__" => instance,
        "__next__" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(line) = popen_readline_bytes(instance, None) else {
                return NONE;
            };
            if line.is_empty() {
                return exc::raise_with_message(exc::STOP_ITERATION, "");
            }
            popen_text_value(instance, line)
        }
        "read" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let size = match args.get(1).copied() {
                None | Some(NONE) => None,
                Some(size) => match value::as_integer(size) {
                    Some(size) => Some(size),
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "read() argument must be an integer, not {}",
                                value::type_name(size)
                            ),
                        )
                    }
                },
            };
            let Some(data) = popen_read_bytes(instance, size) else {
                return NONE;
            };
            popen_text_value(instance, data)
        }
        "readline" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let size = match args.get(1).copied() {
                None | Some(NONE) => None,
                Some(size) => match value::as_integer(size) {
                    Some(size) => Some(size),
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "readline() argument must be an integer",
                        )
                    }
                },
            };
            let Some(data) = popen_readline_bytes(instance, size) else {
                return NONE;
            };
            popen_text_value(instance, data)
        }
        "readlines" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(data) = popen_read_bytes(instance, None) else {
                return NONE;
            };
            let mut items = Vec::new();
            let mut roots = Vec::new();
            let mut start = 0;
            while start < data.len() {
                let end = data[start..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(data.len(), |offset| start + offset + 1);
                let item = popen_text_value(instance, data[start..end].to_vec());
                roots.push(heap::root_values(&[item]));
                items.push(item);
                start = end;
            }
            let list = value::list_new(items);
            for root in roots.into_iter().rev() {
                heap::release_roots(root);
            }
            list
        }
        "write" | "writelines" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(id) = popen_id(instance) else {
                return popen_io_closed_error();
            };
            let entries: Vec<Vec<u8>> = if method == "write" {
                let Some(text) = args.get(1).copied().and_then(value::as_str) else {
                    return exc::raise_with_message(TYPE_ERROR, "write() argument must be str");
                };
                vec![text.as_bytes().to_vec()]
            } else {
                let iterable = args.get(1).copied().unwrap_or(NONE);
                let mut collected = Vec::new();
                let iterator = iter::iter_new(iterable);
                if exc::pending() {
                    return NONE;
                }
                loop {
                    let mut item = NONE;
                    if iter::iter_next(iterator, &mut item) == 0 || exc::pending() {
                        break;
                    }
                    let Some(text) = value::as_str(item) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "writelines() argument must be an iterable of str",
                        );
                    };
                    collected.push(text.as_bytes().to_vec());
                }
                if exc::pending() {
                    return NONE;
                }
                collected
            };
            use std::io::Write as _;
            let mut state = popen_registry();
            let Some(entry) = state.get_mut(&id) else {
                return popen_io_closed_error();
            };
            let Some(writer) = entry.writer.as_mut() else {
                return exc::raise_with_message(OS_ERROR, "popen: stream is not writable");
            };
            let mut written = 0;
            for chunk in entries {
                match writer.write_all(&chunk) {
                    Ok(()) => written += chunk.len(),
                    Err(error) => return os_syscall_error("popen", error, None),
                }
            }
            match writer.flush() {
                Ok(()) => {
                    if method == "writelines" {
                        NONE
                    } else {
                        encode_int(written as i64)
                    }
                }
                Err(error) => os_syscall_error("popen", error, None),
            }
        }
        "flush" => {
            use std::io::Write as _;
            let Some(id) = popen_id(instance) else {
                return popen_io_closed_error();
            };
            let mut state = popen_registry();
            let Some(entry) = state.get_mut(&id) else {
                return popen_io_closed_error();
            };
            match entry.writer.as_mut() {
                Some(writer) => match writer.flush() {
                    Ok(()) => NONE,
                    Err(error) => os_syscall_error("popen", error, None),
                },
                None => NONE,
            }
        }
        "close" => popen_close(instance),
        _ => missing_attribute("os", method),
    }
}

/// Converts a slice of the child's output into the stream's text or bytes.
fn popen_text_value(instance: i64, data: Vec<u8>) -> i64 {
    let binary = popen_id(instance)
        .is_some_and(|id| popen_registry().get(&id).is_some_and(|state| state.binary));
    if binary {
        value::bytes_new(data)
    } else {
        value::str_alloc(String::from_utf8_lossy(&data).into_owned())
    }
}

/// `close()`: drops the stream, waits for the child and reports the wait
/// status like `Lib/os.py`'s `_wrap_close`.
fn popen_close(instance: i64) -> i64 {
    let Some(id) = popen_id(instance) else {
        popen_set_closed(instance);
        return NONE;
    };
    let state = popen_registry().remove(&id);
    popen_set_closed(instance);
    let Some(mut state) = state else {
        return NONE;
    };
    state.reader = None;
    state.writer = None;
    let Some(mut child) = state.child.take() else {
        return NONE;
    };
    match child.wait() {
        Ok(status) if status.code() == Some(0) => NONE,
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            encode_int(i64::from(code) << 8)
        }
        Err(error) => os_syscall_error("popen", error, None),
    }
}

/// One operand of [`os_rename_path`]: the path plus its display spelling.
///
/// CPython's C implementation names the failing operand (`src`/`dst`) in the
/// `TypeError` it raises for a non-path argument.
fn os_rename_operand(
    function: &str,
    role: &str,
    argument: i64,
) -> Result<(std::ffi::OsString, String), i64> {
    if let Some(bytes) = os_bytes_operand(argument) {
        let display = String::from_utf8_lossy(&bytes).into_owned();
        return Ok((os_string_from_bytes(&bytes), display));
    }
    match value::as_path_like(argument) {
        Some(path) => Ok((std::ffi::OsString::from(path), path.to_string())),
        None => match os_instance_fspath(argument) {
            Some(FspathPayload::Text(text)) => Ok((std::ffi::OsString::from(&text), text)),
            Some(FspathPayload::Bytes(bytes)) => Ok((
                os_string_from_bytes(&bytes),
                String::from_utf8_lossy(&bytes).into_owned(),
            )),
            None if exc::pending() => Err(NONE),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}: {role} should be string, bytes or os.PathLike, not {}",
                    value::type_name(argument)
                ),
            )),
        },
    }
}

/// `os.rename(src, dst)` and `os.replace(src, dst)`.
///
/// Both call `rename(2)`, which moves `src` onto `dst` and replaces an
/// existing destination atomically (CPython's documentation describes
/// `os.replace` as the cross-platform spellings of exactly this call). The
/// `errno` is preserved on the raised `OSError` subclass, with `src` as the
/// exception's `filename`, and the message keeps the name the caller used.
fn os_rename_path(function: &str, args: &[i64]) -> i64 {
    let (from, from_display) = match os_rename_operand(function, "src", args[0]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    let (to, _) = match os_rename_operand(function, "dst", args[1]) {
        Ok(path) => path,
        Err(raised) => return raised,
    };
    match std::fs::rename(&from, &to) {
        Ok(()) => NONE,
        Err(error) => os_error_from_io(function, error, Some(&from_display)),
    }
}

/// `os.remove(path, *, dir_fd=None)` / `os.unlink(path, *, dir_fd=None)`:
/// removes one file. `dir_fd` is accepted only as `None`; descriptor-relative
/// lookup has no runtime representation, matching `os.stat`/`os.lstat`.
/// A failed removal raises the errno-mapped `OSError` subclass
/// (`FileNotFoundError`/`NotADirectoryError`/...).
fn os_remove_path(function: &str, args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(1) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!("os.{function}: dir_fd is not supported"),
            );
        }
    }
    let Some(operand) = os_path_operand(function, args[0]) else {
        return NONE;
    };
    let (path_os, path) = match operand {
        OsPathOperand::Text(text) => (std::ffi::OsString::from(text.as_ref()), text.into_owned()),
        OsPathOperand::Bytes(bytes) => {
            let display = String::from_utf8_lossy(&bytes).into_owned();
            (os_string_from_bytes(&bytes), display)
        }
    };
    match std::fs::remove_file(&path_os) {
        Ok(()) => NONE,
        Err(error) => os_syscall_error(function, error, Some(&path)),
    }
}

/// `os.rmdir(path, *, dir_fd=None)`: remove one empty directory. `dir_fd` is
/// accepted only as `None`; descriptor-relative lookup has no runtime
/// representation, matching `os.remove`/`os.unlink`.
fn os_rmdir(args: &[i64]) -> i64 {
    if args.get(1).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.rmdir: dir_fd is not supported");
    }
    let Some(operand) = os_path_operand("rmdir", args[0]) else {
        return NONE;
    };
    let (path_os, path) = match operand {
        OsPathOperand::Text(text) => (std::ffi::OsString::from(text.as_ref()), text.into_owned()),
        OsPathOperand::Bytes(bytes) => {
            let display = String::from_utf8_lossy(&bytes).into_owned();
            (os_string_from_bytes(&bytes), display)
        }
    };
    match std::fs::remove_dir(&path_os) {
        Ok(()) => NONE,
        Err(error) => os_syscall_error("rmdir", error, Some(&path)),
    }
}

fn os_call(function: &str, args: &[i64]) -> i64 {
    if let Some(result) = structseq_method_call("os", function, args) {
        return result;
    }
    if let Some(result) = times_result_method_call(function, args) {
        return result;
    }
    if function == "times_result.__init__" {
        return times_result_init(args);
    }
    if function == "structseq.__replace__" {
        return times_result_replace(args, &[]);
    }
    if let Some(method) = function.strip_prefix("popen.") {
        return popen_method(method, args);
    }
    match function {
        "get_exec_path" => os_get_exec_path(args),
        "confstr" => os_confstr(args),
        "WIFSTOPPED" | "WIFEXITED" | "WIFSIGNALED" => os_wait_status_predicate(function, args),
        "WSTOPSIG" | "WEXITSTATUS" | "WTERMSIG" => os_wait_status_value(function, args),
        "posix_spawn" => os_posix_spawn(args),
        "getpgrp" => os_getpgrp(args),
        "getpgid" => os_getpgid(args),
        "getsid" => os_getsid(args),
        "getgroups" => os_getgroups(),
        // `os.listdrives()`: POSIX has no drive letters.
        "listdrives" => value::list_new(Vec::new()),
        "mkfifo" => os_mkfifo(args),
        "wait3" => os_wait3(args),
        "wait4" => os_wait4(args),
        "popen" => os_popen(args),
        "getxattr" => os_getxattr(args),
        "setxattr" => os_setxattr(args),
        "listxattr" => os_listxattr(args),
        "removexattr" => os_removexattr(args),
        "getpid" => encode_int(i64::from(std::process::id())),
        "getppid" => encode_int(parent_pid()),
        "cpu_count" => encode_int(cpu_count()),
        "process_cpu_count" => encode_int(process_cpu_count()),
        "times" => os_times(),
        "umask" => os_umask(args),
        "getcwd" => match std::env::current_dir() {
            Ok(path) => value::str_alloc(path.to_string_lossy().into_owned()),
            Err(error) => os_syscall_error("getcwd", error, None),
        },
        "chdir" => {
            let (path, _display) = if let Some(text) = value::as_str(args[0]) {
                (std::path::PathBuf::from(text), text.to_string())
            } else if let Some(bytes) = value::as_bytes(args[0]) {
                use std::os::unix::ffi::OsStringExt;
                (
                    std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())),
                    String::from_utf8_lossy(bytes).into_owned(),
                )
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "chdir() argument must be a path, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            let display = path.to_string_lossy().into_owned();
            match std::env::set_current_dir(path) {
                Ok(()) => NONE,
                Err(err) => os_error_from_io("chdir", err, Some(&display)),
            }
        }
        "makedev" | "major" | "minor" => {
            let number = |index: usize| {
                value::as_integer(args[index]).ok_or_else(|| {
                    format!(
                        "{function}() argument {} must be an integer, not {}",
                        index + 1,
                        value::type_name(args[index])
                    )
                })
            };
            let result = (|| -> Result<i64, String> {
                if function == "makedev" {
                    let major = number(0)?;
                    let minor = number(1)?;
                    Ok(((major & 0xfff) << 8)
                        | (minor & 0xff)
                        | ((minor & !0xff) << 12)
                        | ((major & !0xfff) << 32))
                } else {
                    let device = number(0)?;
                    Ok(if function == "major" {
                        ((device >> 8) & 0xfff) | ((device >> 32) & !0xfff)
                    } else {
                        (device & 0xff) | ((device >> 12) & !0xff)
                    })
                }
            })();
            match result {
                Ok(device) => encode_int(device),
                Err(message) => exc::raise_with_message(TYPE_ERROR, &message),
            }
        }
        "getenv" => getenv(args),
        "fork" => match process::fork() {
            Ok(pid) => encode_int(pid),
            Err(message) => os_raise_process_error("fork", &message),
        },
        "waitpid" => {
            let Some(pid) = value::as_integer(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("pid must be an integer, not {}", value::type_name(args[0])),
                );
            };
            let Some(options) = value::as_integer(args[1]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "options must be an integer, not {}",
                        value::type_name(args[1])
                    ),
                );
            };
            match process::os_waitpid(pid, options) {
                Ok((reaped, status)) => {
                    let reaped = encode_int(reaped);
                    let status = encode_int(status);
                    if failed() {
                        return NONE;
                    }
                    value::tuple_new(vec![reaped, status])
                }
                Err(error) => {
                    let code = error.raw_os_error();
                    let detail = error.to_string();
                    let detail = detail.split(" (os error").next().unwrap_or(&detail);
                    match code {
                        Some(libc::ECHILD) => exc::raise_with_message(
                            crate::exc::CHILD_PROCESS_ERROR,
                            &format!("[Errno {}] {detail}", libc::ECHILD),
                        ),
                        Some(code) => exc::raise_with_message(
                            OS_ERROR,
                            &format!("[Errno {code}] {detail}"),
                        ),
                        None => exc::raise_with_message(OS_ERROR, &format!("waitpid: {detail}")),
                    }
                }
            }
        }
        // `os.kill(pid, sig)`: both parameters are positional-only integers.
        "kill" => os_kill(args),
        // `os.waitstatus_to_exitcode(status)`: decode a `waitpid` status.
        "waitstatus_to_exitcode" => os_waitstatus_to_exitcode(args),
        "_exit" => {
            let Some(code) = value::as_integer(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "_exit() argument must be an integer, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            process::exit_now(code as i32)
        }
        "mkdir" => os_mkdir(args),
        "chmod" => os_chmod(args),
        "mknod" => os_mknod(args),
        // `os.remove` and `os.unlink` are the same operation in CPython; the
        // reported error keeps the spelling the caller used.
        "remove" => os_remove_path("remove", args),
        "unlink" => os_remove_path("unlink", args),
        "rmdir" => os_rmdir(args),
        // `os.rename` and `os.replace` are the same atomic `rename(2)`; the
        // reported error keeps the spelling the caller used.
        "rename" => os_rename_path("rename", args),
        "replace" => os_rename_path("replace", args),
        "symlink" | "link" => os_link_path(function, args),
        "chown" => os_chown(args),
        "utime" => os_utime(args),
        "fsync" => os_sync(args, libc::fsync),
        "fdatasync" => os_sync(args, libc::fdatasync),
        "sched_getaffinity" => {
            let cpus = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1);
            let items = (0..cpus)
                .filter_map(|cpu| value::encode_int(cpu as i64))
                .collect();
            value::set_new(items)
        }
        "lseek" => os_lseek(args),
        "openpty" => os_openpty(),
        "forkpty" => os_forkpty(),
        "setsid" => os_setsid(),
        "login_tty" => os_login_tty(args),
        "get_blocking" => os_get_blocking(args),
        "set_blocking" => os_set_blocking(args),
        "readinto" => os_readinto(args),
        "ftruncate" => os_ftruncate(args),
        "device_encoding" => os_device_encoding(args),
        "execlp" => os_execlp(args),
        "spawnl" => os_spawnl(args),
        "pathconf" => os_pathconf(args),
        "sendfile" => os_sendfile(args),
        "lchmod" => exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.lchmod is not supported on this platform",
        ),
        "walk" => os_walk(args),
        "access" => os_access(args),
        "urandom" => os_urandom(args),
        "fspath" => os_fspath(args[0]),
        "stat" => os_stat(args),
        "lstat" => os_lstat(args),
        "statvfs" => os_statvfs(args),
        "sysconf" => os_sysconf(args),
        "getloadavg" => os_getloadavg(),
        "uname" => os_uname(),
        "open" => os_open(args),
        "dup" => os_dup(args),
        "dup2" => os_dup2(
            args,
            args.get(2)
                .copied()
                .is_none_or(|slot| slot == NONE || value::truthy(slot)),
        ),
        "pipe" => os_pipe(),
        "register_at_fork" => os_call_kw("register_at_fork", args, Vec::new()),
        "get_terminal_size" => os_get_terminal_size(args),
        "putenv" => os_putenv(args),
        "unsetenv" => os_unsetenv(args),
        "listdir" => os_listdir(args),
        "scandir" => os_scandir(args),
        // `os.DirEntry` method bodies. The receiver is `args[0]`.
        "DirEntry.is_dir" => os_dir_entry_is_dir(args[0], args),
        "DirEntry.is_file" => os_dir_entry_is_file(args[0], args),
        "DirEntry.is_symlink" => os_dir_entry_is_symlink(args[0]),
        "DirEntry.inode" => os_dir_entry_inode(args[0]),
        "DirEntry.stat" => os_dir_entry_stat(args[0], args),
        "DirEntry.__fspath__" => value::instance_attr(args[0], "path")
            .unwrap_or_else(|| exc::raise_with_message(ATTRIBUTE_ERROR, "'DirEntry' has no path")),
        // `os.scandir` iterator protocol. The directory is read eagerly, so
        // `close`/`__exit__` have nothing to release but keep the CPython
        // contract and return values.
        "ScandirIterator.__enter__" | "ScandirIterator.__iter__" => args[0],
        "ScandirIterator.__exit__" => FALSE,
        "ScandirIterator.close" => NONE,
        "ScandirIterator.__next__" => os_scandir_next(args[0]),
        "WalkIterator.__iter__" => args[0],
        "WalkIterator.__next__" => os_walk_next(args[0]),
        "set_inheritable" => os_set_inheritable(args),
        "get_inheritable" => os_get_inheritable(args),
        "makedirs" => os_makedirs(args),
        "system" => os_system(args),
        "fsencode" => os_fsencode(args),
        "fsdecode" => os_fsdecode(args),
        "getuid" => os_credential("getuid"),
        "geteuid" => os_credential("geteuid"),
        "getgid" => os_credential("getgid"),
        "getegid" => os_credential("getegid"),
        "abort" => os_abort(),
        "getenvb" => os_getenvb(args),
        "close" => os_close(args),
        "closerange" => os_closerange(args),
        "fstat" => os_fstat(args),
        "isatty" => os_isatty(args),
        "getcwdb" => os_getcwdb(),
        "read" => os_read(args),
        "write" => os_write(args),
        "fdopen" => os_fdopen(args),
        "readlink" => os_readlink(args),
        "strerror" => os_strerror(args),
        _ => missing_attribute("os", function),
    }
}

/// Copies a pure `bytes` operand. `bytearray` is deliberately rejected:
/// CPython's `unicode_fs_encoded`/`path_t` converters accept str and bytes,
/// not general bytes-like objects.
fn os_bytes_operand(argument: i64) -> Option<Vec<u8>> {
    if value::as_bytearray(argument).is_some() {
        return None;
    }
    value::as_bytes(argument).map(|bytes| bytes.to_vec())
}

/// Converts a str/bytes environment operand to its raw bytes. `os.putenv`
/// and `os.unsetenv` accept exactly those two types.
fn os_env_bytes(argument: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(argument) {
        return Some(text.as_bytes().to_vec());
    }
    os_bytes_operand(argument)
}

/// Builds an `OsString` from raw bytes. On Unix, environment names and
/// values are arbitrary byte strings; other targets fall back to a lossy
/// UTF-8 mapping.
#[cfg(unix)]
fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Reads an environment variable by raw bytes name, returning its raw bytes
/// value. The process environment on Unix may hold arbitrary non-UTF-8 bytes.
fn os_env_var_bytes(name: &[u8]) -> Option<Vec<u8>> {
    let contents = std::env::var_os(os_string_from_bytes(name))?;
    Some(os_os_str_bytes(&contents))
}

/// Resolves a path argument through `os.fspath` semantics to an `OsString`.
///
/// `str`, `bytes` and native path values are answered directly; any other
/// object is asked for `__fspath__` (and a wrong result raises the same
/// `TypeError` as `os.fspath`). `None` means the value is not path-like and
/// no exception was raised; a pending exception means `__fspath__` failed.
pub(crate) fn os_path_os_string(argument: i64) -> Option<std::ffi::OsString> {
    if let Some(text) = value::as_str(argument) {
        return Some(std::ffi::OsString::from(text));
    }
    if let Some(bytes) = os_bytes_operand(argument) {
        return Some(os_string_from_bytes(&bytes));
    }
    if let Some(state) = value::as_path(argument) {
        return Some(std::ffi::OsString::from(state.path()));
    }
    if value::as_instance(argument).is_some() {
        let resolved = os_fspath(argument);
        if exc::pending() {
            return None;
        }
        if let Some(text) = value::as_str(resolved) {
            return Some(std::ffi::OsString::from(text));
        }
        if let Some(bytes) = value::as_bytes(resolved) {
            return Some(os_string_from_bytes(bytes));
        }
    }
    None
}

/// Raw bytes of an `OsStr` name, for a bytes-mode `os.listdir`.
#[cfg(unix)]
fn os_str_bytes(name: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_str_bytes(name: &OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}

/// Shared validation for `os.putenv`/`os.unsetenv` names. Returns `None`
/// after raising the exception CPython reports for an illegal name.
fn os_env_name(argument: i64, function: &str) -> Option<Vec<u8>> {
    let Some(name) = os_env_bytes(argument) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 1 must be str or bytes, not {}",
                value::type_name(argument)
            ),
        );
        return None;
    };
    if name.contains(&0) {
        exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        return None;
    }
    if name.is_empty() {
        // `setenv("")` fails with EINVAL; report the same OSError as CPython
        // instead of letting `std::env` panic on the empty key.
        os_syscall_error(
            function,
            std::io::Error::from_raw_os_error(libc::EINVAL),
            None,
        );
        return None;
    }
    Some(name)
}

/// `os.putenv(name, value, /)`: stores both operands in the process
/// environment. `os.environ` reads `std::env`, so the change is visible to a
/// later `os.environ`/`os.getenv` call.
fn os_putenv(args: &[i64]) -> i64 {
    let Some(name) = os_env_name(args[0], "putenv") else {
        return NONE;
    };
    // `setenv(3)` would reject this with EINVAL; CPython reports the clearer
    // ValueError before calling it.
    if name.contains(&b'=') {
        return exc::raise_with_message(VALUE_ERROR, "illegal environment variable name");
    }
    let Some(contents) = os_env_bytes(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "putenv() argument 2 must be str or bytes, not {}",
                value::type_name(args[1])
            ),
        );
    };
    if contents.contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    }
    std::env::set_var(os_string_from_bytes(&name), os_string_from_bytes(&contents));
    // Keep the Python-visible `os.environ` mapping (when it exists) in sync,
    // so `os.putenv` is observable through `os.environ`/`os.getenv`.
    let name_text = String::from_utf8_lossy(&name).into_owned();
    let value_text = String::from_utf8_lossy(&contents).into_owned();
    environ_cached_set(&name_text, Some(value::str_alloc(value_text)));
    NONE
}

/// `os.unsetenv(name, /)`: removes a variable from the process environment.
/// Removing a missing name is not an error, matching CPython.
fn os_unsetenv(args: &[i64]) -> i64 {
    let Some(name) = os_env_name(args[0], "unsetenv") else {
        return NONE;
    };
    if name.contains(&b'=') {
        // `unsetenv(3)` reports EINVAL rather than ValueError.
        return os_syscall_error(
            "unsetenv",
            std::io::Error::from_raw_os_error(libc::EINVAL),
            None,
        );
    }
    std::env::remove_var(os_string_from_bytes(&name));
    let name_text = String::from_utf8_lossy(&name).into_owned();
    environ_cached_set(&name_text, None);
    NONE
}

/// `os.urandom(n)`: `n` bytes from the operating system's entropy source.
fn os_urandom(args: &[i64]) -> i64 {
    let argument = args[0];
    let Some(size) = value::as_integer(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        );
    };
    if size < 0 {
        return exc::raise_with_message(VALUE_ERROR, "negative argument not allowed");
    }
    let size = match usize::try_from(size) {
        Ok(size) => size,
        Err(_) => {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "os.urandom() size exceeds the platform limit",
            )
        }
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return exc::raise_with_message(exc::MEMORY_ERROR, "unable to allocate urandom buffer");
    }
    bytes.resize(size, 0u8);
    match value::fill_entropy(&mut bytes) {
        Ok(()) => value::bytes_new(bytes),
        Err(error) => os_syscall_error("urandom", error, None),
    }
}

/// `os.listdir(path=None)`: the real directory entries in arbitrary order.
/// A str/path-like path yields str names; a bytes path yields bytes names.
/// `None` and a missing argument mean the current directory.
fn os_listdir(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let (path, bytes_names) = if argument == NONE {
        (PathBuf::from("."), false)
    } else if let Some(text) = value::as_str(argument) {
        (PathBuf::from(text), false)
    } else if let Some(bytes) = os_bytes_operand(argument) {
        (PathBuf::from(os_string_from_bytes(&bytes)), true)
    } else if let Some(path) = value::as_path(argument) {
        (PathBuf::from(path.path()), false)
    } else if value::as_integer(argument).is_some() {
        return exc::raise_with_message(
            crate::exc::NOT_IMPLEMENTED_ERROR,
            "os.listdir() does not support file descriptors",
        );
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "listdir: path should be string, bytes, os.PathLike, integer or None, not {}",
                value::type_name(argument)
            ),
        );
    };
    if os_str_bytes(path.as_os_str()).contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "listdir: embedded null character in path");
    }
    let directory = path.to_string_lossy().into_owned();
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return os_syscall_error("listdir", error, Some(&directory)),
    };
    // Read the whole stream first: errors must surface before any Hydro value
    // exists, and the names are plain Rust data the collector need not see.
    let mut names = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => names.push(entry.file_name()),
            Err(error) => return os_syscall_error("listdir", error, Some(&directory)),
        }
    }
    let list = value::list_new(Vec::with_capacity(names.len()));
    let roots = crate::heap::root_values(&[list]);
    for name in names {
        let item = if bytes_names {
            value::bytes_new(os_str_bytes(&name))
        } else {
            value::str_alloc(name.to_string_lossy().into_owned())
        };
        container::list_append(list, item);
    }
    crate::heap::release_roots(roots);
    list
}

/// Cached `os.DirEntry` class value.
///
/// A directory entry carries `name`, `path` and the metadata probes as
/// methods; Hydro has no dedicated object kind for it, so it is a native class
/// instance. The class is cached because `type(entry)` and method binding must
/// observe one class object.
fn os_dir_entry_class() -> i64 {
    const KEY: &str = "os.DirEntry.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "is_dir".to_string(),
            value::native_function_new("os", "DirEntry.is_dir", 2),
        ),
        (
            "is_file".to_string(),
            value::native_function_new("os", "DirEntry.is_file", 2),
        ),
        (
            "is_symlink".to_string(),
            value::native_function_new("os", "DirEntry.is_symlink", 1),
        ),
        (
            "inode".to_string(),
            value::native_function_new("os", "DirEntry.inode", 1),
        ),
        (
            "stat".to_string(),
            value::native_function_new("os", "DirEntry.stat", 2),
        ),
        (
            "__fspath__".to_string(),
            value::native_function_new("os", "DirEntry.__fspath__", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("DirEntry".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Cached `os.scandir` iterator class. It is a real iterator (`__iter__` /
/// `__next__`) and a context manager (`__enter__` / `__exit__` / `close`).
fn os_scandir_class() -> i64 {
    const KEY: &str = "os.ScandirIterator.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__enter__".to_string(),
            value::native_function_new("os", "ScandirIterator.__enter__", 1),
        ),
        (
            "__exit__".to_string(),
            value::native_function_new("os", "ScandirIterator.__exit__", 4),
        ),
        (
            "__iter__".to_string(),
            value::native_function_new("os", "ScandirIterator.__iter__", 1),
        ),
        (
            "__next__".to_string(),
            value::native_function_new("os", "ScandirIterator.__next__", 1),
        ),
        (
            "close".to_string(),
            value::native_function_new("os", "ScandirIterator.close", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("ScandirIterator".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Directory argument of `os.scandir`, preserving the `str`/`bytes` flavour.
fn os_scandir_path(argument: i64) -> Option<(PathBuf, bool)> {
    if argument == NONE {
        return Some((PathBuf::from("."), false));
    }
    if let Some(text) = value::as_str(argument) {
        return Some((PathBuf::from(text), false));
    }
    if let Some(bytes) = os_bytes_operand(argument) {
        return Some((PathBuf::from(os_string_from_bytes(&bytes)), true));
    }
    if let Some(path) = value::as_path(argument) {
        return Some((PathBuf::from(path.path()), false));
    }
    None
}

/// `os.scandir(path='.')`: read the directory and return an iterator over real
/// `DirEntry` values.
///
/// The directory is read eagerly, so an unreadable path raises `OSError` from
/// the `scandir` call itself (CPython opens the directory there too). Each
/// entry exposes `name`, `path` and the `is_dir`/`is_file`/`is_symlink`/
/// `inode`/`stat` surface; `bytes` paths keep bytes names and paths.
fn os_scandir(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    if value::as_integer(argument).is_some() {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "os.scandir() does not support file descriptors",
        );
    }
    let Some((path, bytes_names)) = os_scandir_path(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "scandir: path should be string, bytes, os.PathLike or integer, not {}",
                value::type_name(argument)
            ),
        );
    };
    let directory = path.to_string_lossy().into_owned();
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return os_stat_error(error, &directory),
    };
    // Collect first: `pathlib.Path.iterdir` (pure Python over `os.scandir`)
    // needs a stable order for reproducible output, and CPython defines the
    // scandir order as arbitrary.
    let entries = {
        let mut gathered = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => gathered.push(entry),
                Err(error) => return os_stat_error(error, &directory),
            }
        }
        gathered.sort_by_key(|entry| entry.file_name());
        gathered
    };
    let entries_list = value::list_new(Vec::new());
    let roots = heap::root_values(&[entries_list]);
    let class = os_dir_entry_class();
    for entry in entries {
        let name_os = entry.file_name();
        let name = if bytes_names {
            value::bytes_new(os_str_bytes(&name_os))
        } else {
            value::str_alloc(name_os.to_string_lossy().into_owned())
        };
        let entry_path = path.join(&name_os);
        let path_value = if bytes_names {
            value::bytes_new(os_str_bytes(entry_path.as_os_str()))
        } else {
            value::str_alloc(entry_path.to_string_lossy().into_owned())
        };
        let instance = value::instance_new(class);
        let item_roots = heap::root_values(&[instance, name, path_value]);
        value::instance_setattr(instance, "name".to_string(), name);
        value::instance_setattr(instance, "path".to_string(), path_value);
        container::list_append(entries_list, instance);
        heap::release_roots(item_roots);
    }
    let iterator = value::instance_new(os_scandir_class());
    let iterator_roots = heap::root_values(&[iterator]);
    value::instance_setattr(iterator, "_entries".to_string(), entries_list);
    value::instance_setattr(iterator, "_index".to_string(), encode_int(0));
    value::instance_setattr(iterator, "_closed".to_string(), FALSE);
    heap::release_roots(iterator_roots);
    heap::release_roots(roots);
    iterator
}

/// `DirEntry`/`ScandirIterator` path operand: the stored `path` attribute as a
/// filesystem path. `None` means the attribute is missing (a fabricated
/// instance), which callers report as an `AttributeError`.
fn os_dir_entry_path(entry: i64) -> Option<PathBuf> {
    let path = value::instance_attr(entry, "path")?;
    if let Some(text) = value::as_str(path) {
        return Some(PathBuf::from(text));
    }
    if let Some(bytes) = value::as_bytes(path) {
        return Some(PathBuf::from(os_string_from_bytes(bytes)));
    }
    None
}

/// Reads `follow_symlinks` from a `DirEntry` method call (`args[1]` after the
/// receiver), defaulting to `True`.
fn os_dir_entry_follow(args: &[i64]) -> bool {
    match args.get(1).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    }
}

/// `DirEntry.is_dir(*, follow_symlinks=True)`: `False` when the entry vanished
/// or the lookup fails, like CPython's cached `d_type` fallback.
fn os_dir_entry_is_dir(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    let metadata = if os_dir_entry_follow(args) {
        std::fs::metadata(&path)
    } else {
        std::fs::symlink_metadata(&path)
    };
    match metadata {
        Ok(metadata) if metadata.is_dir() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.is_file(*, follow_symlinks=True)`.
fn os_dir_entry_is_file(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    let metadata = if os_dir_entry_follow(args) {
        std::fs::metadata(&path)
    } else {
        std::fs::symlink_metadata(&path)
    };
    match metadata {
        Ok(metadata) if metadata.is_file() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.is_symlink()`: whether the entry itself is a symbolic link.
fn os_dir_entry_is_symlink(entry: i64) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.inode()`: the entry's inode number (`stat(follow_symlinks=True)`).
fn os_dir_entry_inode(entry: i64) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(path) = os_dir_entry_path(entry) else {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                "'DirEntry' object has no attribute 'path'",
            );
        };
        match std::fs::metadata(&path) {
            Ok(metadata) => stat_int(i128::from(metadata.ino())),
            Err(error) => os_stat_error(error, &path.to_string_lossy()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = entry;
        encode_int(0)
    }
}

/// `DirEntry.stat(*, follow_symlinks=True)`: the `os.stat_result` value.
fn os_dir_entry_stat(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'DirEntry' object has no attribute 'path'",
        );
    };
    let path_value = value::str_alloc(path.to_string_lossy().into_owned());
    let follow = if os_dir_entry_follow(args) {
        TRUE
    } else {
        FALSE
    };
    os_stat(&[path_value, NONE, follow])
}

/// `ScandirIterator.__next__`: yields the next `DirEntry` or raises
/// `StopIteration` after the last one.
fn os_scandir_next(iterator: i64) -> i64 {
    let Some(entries) = value::instance_attr(iterator, "_entries") else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "invalid scandir iterator");
    };
    let index = value::instance_attr(iterator, "_index")
        .and_then(value::as_integer)
        .unwrap_or(0);
    let Some(items) = value::as_list(entries) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "invalid scandir iterator");
    };
    let Some(item) = items.get(index as usize).copied() else {
        return exc::raise_with_message(STOP_ITERATION, "");
    };
    let roots = heap::root_values(&[iterator, item]);
    value::instance_setattr(iterator, "_index".to_string(), encode_int(index + 1));
    heap::release_roots(roots);
    item
}

/// `os.get_inheritable(fd)`: whether `FD_CLOEXEC` is clear.
#[cfg(unix)]
fn os_get_inheritable(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    // SAFETY: `fd` is an integer descriptor; `fcntl` only reads its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return os_fcntl_error();
    }
    if flags & libc::FD_CLOEXEC == 0 {
        TRUE
    } else {
        FALSE
    }
}

#[cfg(not(unix))]
fn os_get_inheritable(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "os.get_inheritable() is only implemented on POSIX",
    )
}

/// `os.set_inheritable(fd, inheritable)`: sets or clears `FD_CLOEXEC`.
#[cfg(unix)]
fn os_set_inheritable(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let inheritable = value::truthy(args[1]);
    // SAFETY: `fd` is an integer descriptor; `fcntl` only reads its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return os_fcntl_error();
    }
    let flags = if inheritable {
        flags & !libc::FD_CLOEXEC
    } else {
        flags | libc::FD_CLOEXEC
    };
    // SAFETY: `fd` is an integer descriptor and `flags` is its current
    // descriptor-flag set with only `FD_CLOEXEC` changed.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } < 0 {
        return os_fcntl_error();
    }
    NONE
}

#[cfg(not(unix))]
fn os_set_inheritable(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "os.set_inheritable() is only implemented on POSIX",
    )
}

/// Reports the pending `fcntl` failure as CPython's `OSError`.
#[cfg(unix)]
fn os_fcntl_error() -> i64 {
    os_syscall_error("fcntl", std::io::Error::last_os_error(), None)
}

/// Configuration names accepted by `os.sysconf`. `None` means the name is
/// unknown to this runtime.
#[cfg(target_os = "linux")]
fn sysconf_number(name: &str) -> Option<i64> {
    let number = match name {
        "SC_PAGE_SIZE" | "SC_PAGESIZE" => libc::_SC_PAGESIZE,
        "SC_PHYS_PAGES" => libc::_SC_PHYS_PAGES,
        "SC_AVPHYS_PAGES" => libc::_SC_AVPHYS_PAGES,
        "SC_NPROCESSORS_ONLN" => libc::_SC_NPROCESSORS_ONLN,
        "SC_NPROCESSORS_CONF" => libc::_SC_NPROCESSORS_CONF,
        "SC_CLK_TCK" => libc::_SC_CLK_TCK,
        "SC_ARG_MAX" => libc::_SC_ARG_MAX,
        "SC_OPEN_MAX" => libc::_SC_OPEN_MAX,
        _ => return None,
    };
    Some(i64::from(number))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn sysconf_number(name: &str) -> Option<i64> {
    match name {
        "SC_PAGE_SIZE" | "SC_PAGESIZE" => Some(i64::from(libc::_SC_PAGESIZE)),
        _ => None,
    }
}

/// `os.sysconf(name)`: accepts an integer configuration number (like CPython)
/// or one of the common `SC_*` names.
#[cfg(unix)]
fn os_sysconf(args: &[i64]) -> i64 {
    let argument = args[0];
    let number = match value::as_integer(argument) {
        Some(number) => number,
        None => match value::as_str(argument) {
            Some(name) => match sysconf_number(name) {
                Some(number) => number,
                None => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("unrecognized configuration name: {name}"),
                    )
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    // SAFETY: `sysconf` only reads the configuration number; every value is
    // valid input and an invalid one reports -1 with `errno`.
    let result = unsafe { libc::sysconf(number as libc::c_int) };
    if result < 0 {
        return exc::raise_with_message(OS_ERROR, "invalid configuration name");
    }
    encode_int(result as i64)
}

#[cfg(not(unix))]
fn os_sysconf(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.sysconf is not supported on this platform",
    )
}

/// `os.getloadavg()`: the three 1/5/15-minute load averages.
#[cfg(unix)]
fn os_getloadavg() -> i64 {
    let mut averages = [0.0f64; 3];
    // SAFETY: the pointer is valid for three `f64` values.
    let count = unsafe { libc::getloadavg(averages.as_mut_ptr(), 3) };
    if count < 0 {
        return exc::raise_with_message(OS_ERROR, "getloadavg() failed");
    }
    let count = (count as usize).min(averages.len());
    let values: Vec<i64> = averages[..count]
        .iter()
        .map(|average| value::float_new(*average))
        .collect();
    value::tuple_new(values)
}

#[cfg(not(unix))]
fn os_getloadavg() -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.getloadavg is not supported on this platform",
    )
}

/// `os.uname()` on POSIX: the five identity strings from `uname(2)`.
#[cfg(unix)]
fn os_uname() -> i64 {
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `uname` initialises every field of the provided `utsname`.
    if unsafe { libc::uname(&mut info) } != 0 {
        return os_syscall_error("uname", std::io::Error::last_os_error(), None);
    }
    let field = |bytes: &[libc::c_char]| -> String {
        // SAFETY: `uname` NUL-terminates each field.
        unsafe { std::ffi::CStr::from_ptr(bytes.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    uname_result([
        ("sysname", field(&info.sysname)),
        ("nodename", field(&info.nodename)),
        ("release", field(&info.release)),
        ("version", field(&info.version)),
        ("machine", field(&info.machine)),
    ])
}

/// `os.uname()` elsewhere: the portable platform helpers.
#[cfg(not(unix))]
fn os_uname() -> i64 {
    uname_result([
        ("sysname", platform_system().to_string()),
        ("nodename", platform_node()),
        ("release", platform_release()),
        ("version", platform_version()),
        ("machine", platform_machine().to_string()),
    ])
}

/// `os.get_terminal_size(fd=1)`: the `columns`/`lines` of the terminal behind
/// `fd`, as a namespace. Raises `OSError` when `fd` is not a terminal.
#[cfg(unix)]
fn os_get_terminal_size(args: &[i64]) -> i64 {
    let fd = match args.first() {
        None => 1,
        Some(arg) => match value::as_integer(*arg) {
            Some(fd) => fd,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "get_terminal_size() argument must be an integer, not {}",
                        value::type_name(*arg)
                    ),
                )
            }
        },
    };
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` writes one `winsize` through the valid pointer.
    let result = unsafe {
        libc::ioctl(
            fd as libc::c_int,
            libc::TIOCGWINSZ,
            &mut size as *mut libc::winsize,
        )
    };
    if result != 0 {
        return os_syscall_error("get_terminal_size", std::io::Error::last_os_error(), None);
    }
    value::namespace_new(vec![
        ("columns".to_string(), encode_int(i64::from(size.ws_col))),
        ("lines".to_string(), encode_int(i64::from(size.ws_row))),
    ])
}

#[cfg(not(unix))]
fn os_get_terminal_size(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.get_terminal_size is not supported on this platform",
    )
}

/// `os.open(path, flags, mode=0o777)`: opens a file and returns the new
/// descriptor. The caller owns it; `os.close` is not part of this slice.
fn os_open(args: &[i64]) -> i64 {
    let Some((path_os, path)) = os_filesystem_operand(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "open() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let Some(flags) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "open() flags must be an integer, not {}",
                value::type_name(args[1])
            ),
        );
    };
    let mode = match args.get(2) {
        None => 0o777,
        Some(arg) => match value::as_integer(*arg) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() mode must be an integer, not {}",
                        value::type_name(*arg)
                    ),
                )
            }
        },
    };
    #[cfg(unix)]
    let c_path = {
        use std::os::unix::ffi::OsStrExt;
        match CString::new(path_os.as_os_str().as_bytes()) {
            Ok(path) => path,
            Err(_) => return exc::raise_with_message(VALUE_ERROR, "embedded null byte"),
        }
    };
    #[cfg(not(unix))]
    let c_path = match CString::new(path_os.to_string_lossy().as_bytes()) {
        Ok(path) => path,
        Err(_) => return exc::raise_with_message(VALUE_ERROR, "embedded null byte"),
    };
    // SAFETY: `c_path` is NUL-terminated and both flags values are integers;
    // the variadic mode is only read when `O_CREAT` is set.
    let fd = unsafe { libc::open(c_path.as_ptr(), flags as libc::c_int, mode as libc::c_uint) };
    if fd < 0 {
        return os_syscall_error("open", std::io::Error::last_os_error(), Some(&path));
    }
    encode_int(i64::from(fd))
}

/// `os.dup2(fd, fd2)`: duplicates `fd` onto `fd2` and returns `fd2`.
fn os_dup(args: &[i64]) -> i64 {
    let Some(fd) = args.first().and_then(|arg| value::as_integer(*arg)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dup() argument must be a file descriptor (integer)",
        );
    };
    // SAFETY: the descriptor is validated by the kernel.
    let result = unsafe { libc::dup(fd as libc::c_int) };
    if result < 0 {
        return os_syscall_error("dup", std::io::Error::last_os_error(), None);
    }
    encode_int(i64::from(result))
}

/// `os.dup2(fd, fd2, inheritable=True)`: duplicates `fd` onto `fd2` and
/// returns `fd2`. `inheritable` controls `FD_CLOEXEC` on the target.
fn os_dup2(args: &[i64], inheritable: bool) -> i64 {
    let (Some(fd), Some(target)) = (
        args.first().copied().and_then(value::as_integer),
        args.get(1).copied().and_then(value::as_integer),
    ) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dup2() arguments must be file descriptors (integers)",
        );
    };
    let target = target as libc::c_int;
    // SAFETY: both arguments are plain descriptors; the kernel validates them.
    let result = unsafe { libc::dup2(fd as libc::c_int, target) };
    if result < 0 {
        return os_syscall_error("dup2", std::io::Error::last_os_error(), None);
    }
    #[cfg(unix)]
    {
        // SAFETY: the descriptor is open after a successful `dup2`.
        let flags = unsafe { libc::fcntl(target, libc::F_GETFD) };
        if flags < 0 {
            return os_error_from_io("dup2", std::io::Error::last_os_error(), None);
        }
        let desired = if inheritable {
            flags & !libc::FD_CLOEXEC
        } else {
            flags | libc::FD_CLOEXEC
        };
        if desired != flags {
            // SAFETY: `desired` is a valid descriptor-flag word.
            let changed = unsafe { libc::fcntl(target, libc::F_SETFD, desired) };
            if changed < 0 {
                return os_error_from_io("dup2", std::io::Error::last_os_error(), None);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = inheritable;
    encode_int(i64::from(result))
}

/// `os.pipe()`: creates a pipe and returns `(read_fd, write_fd)`.
///
/// The descriptors are close-on-exec on platforms that offer `pipe2(2)`,
/// matching CPython 3.14's `os.pipe()` contract; otherwise `pipe(2)` plus
/// `fcntl(FD_CLOEXEC)` provides the same flags.
fn os_pipe() -> i64 {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: `fds` is a valid two-element array and O_CLOEXEC is a plain flag.
    let result = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: `fds` is a valid two-element array.
    let result = {
        let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if created == 0 {
            for fd in fds {
                // SAFETY: the descriptors were just created by `pipe`.
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
        }
        created
    };
    if result != 0 {
        return os_syscall_error("pipe", std::io::Error::last_os_error(), None);
    }
    let read_end = encode_int(i64::from(fds[0]));
    let write_end = encode_int(i64::from(fds[1]));
    if exc::pending() {
        // SAFETY: both descriptors were created above and nothing escaped.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return NONE;
    }
    value::tuple_new(vec![read_end, write_end])
}


/// `os.kill(pid, sig)`: sends `sig` to `pid` with `kill(2)`.
///
/// Both arguments are C `int`s in CPython, so out-of-range values raise
/// `OverflowError` before the syscall. The kernel's error is reported with
/// CPython's exception taxonomy: `ProcessLookupError` for `ESRCH`,
/// `PermissionError` for `EPERM`/`EACCES`, and `OSError` otherwise, each with
/// the `[Errno N] detail` message CPython prints for this function.
fn os_kill(args: &[i64]) -> i64 {
    let int_argument = |index: usize, label: &str| -> Result<i64, i64> {
        let argument = args.get(index).copied().unwrap_or(NONE);
        let Some(number) = value::as_integer(argument) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{label} must be an integer, not {}",
                    value::type_name(argument)
                ),
            ));
        };
        Ok(number)
    };
    let pid = match int_argument(0, "pid") {
        Ok(pid) => pid,
        Err(raised) => return raised,
    };
    let signal = match int_argument(1, "sig") {
        Ok(signal) => signal,
        Err(raised) => return raised,
    };
    let (Ok(pid), Ok(signal)) = (i32::try_from(pid), i32::try_from(signal)) else {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "os.kill(): pid and sig must fit in a C int",
        );
    };
    #[cfg(unix)]
    {
        // SAFETY: `kill(2)` only reads the two integer arguments.
        let result = unsafe { libc::kill(pid as libc::pid_t, signal as libc::c_int) };
        if result != 0 {
            return os_raise_io_error(std::io::Error::last_os_error(), None);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "os.kill() is not available on this platform",
        )
    }
}

/// `os.lseek(fd, offset, whence)`.
/// `os.openpty()`: the `(master, slave)` pseudo-terminal descriptors.
fn os_openpty() -> i64 {
    #[cfg(unix)]
    {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: the kernel writes both descriptors and accepts NULL
        // terminal attributes/window size.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if result != 0 {
            return os_syscall_error("openpty", std::io::Error::last_os_error(), None);
        }
        value::tuple_new(vec![encode_int(master as i64), encode_int(slave as i64)])
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "openpty is unavailable")
    }
}

/// `os.get_blocking(fd)`: whether the descriptor is in blocking mode.
fn os_get_blocking(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `fcntl` validates the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return os_syscall_error("get_blocking", std::io::Error::last_os_error(), None);
    }
    value::bool_value(flags & libc::O_NONBLOCK == 0)
}

/// `os.set_blocking(fd, blocking)`.
fn os_set_blocking(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `fcntl` validates the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return os_syscall_error("set_blocking", std::io::Error::last_os_error(), None);
    }
    let updated = if value::truthy(args[1]) {
        flags & !libc::O_NONBLOCK
    } else {
        flags | libc::O_NONBLOCK
    };
    // SAFETY: same descriptor and a flag set derived from `F_GETFL`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, updated) } < 0 {
        return os_syscall_error("set_blocking", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.execlp(file, arg0, *args)`: replaces the current process image with
/// `execvp(3)`, searching `PATH`. On failure the pending `OSError` is set.
fn os_execlp(args: &[i64]) -> i64 {
    let Some(file) = value::as_str(args[0])
        .or_else(|| value::as_bytes(args[0]).and_then(|bytes| std::str::from_utf8(bytes).ok()))
    else {
        return exc::raise_with_message(TYPE_ERROR, "execlp() file must be a str");
    };
    let Ok(file) = CString::new(file) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    let mut owned: Vec<CString> = Vec::with_capacity(args.len());
    for argument in &args[1..] {
        let Some(text) = value::as_str(*argument).or_else(|| {
            value::as_bytes(*argument).and_then(|bytes| std::str::from_utf8(bytes).ok())
        }) else {
            return exc::raise_with_message(TYPE_ERROR, "execlp() arguments must be str");
        };
        let Ok(text) = CString::new(text) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        owned.push(text);
    }
    let mut pointers: Vec<*const libc::c_char> = owned.iter().map(|item| item.as_ptr()).collect();
    pointers.push(std::ptr::null());
    // SAFETY: `file` and every `pointers` entry are NUL-terminated and live
    // until `execvp` either replaces the process or returns.
    unsafe {
        libc::execvp(file.as_ptr(), pointers.as_ptr());
    }
    os_syscall_error("execlp", std::io::Error::last_os_error(), None)
}

/// `os.spawnl(mode, path, arg0, *args)`: run a program with `spawn(3)`
/// semantics. Only `P_WAIT` (block and return the exit status) and the
/// `P_NOWAIT`/`P_NOWAITO` asynchronous forms are meaningful here; the
/// overlay mode replaces the current process through `execvp`.
fn os_spawnl(args: &[i64]) -> i64 {
    let Some(mode) = value::as_integer(args[0]) else {
        return exc::raise_with_message(TYPE_ERROR, "spawnl() mode must be an integer");
    };
    let Some(path) = value::as_str(args[1])
        .or_else(|| value::as_bytes(args[1]).and_then(|bytes| std::str::from_utf8(bytes).ok()))
    else {
        return exc::raise_with_message(TYPE_ERROR, "spawnl() path must be a str");
    };
    let mut argv: Vec<String> = Vec::with_capacity(args.len().saturating_sub(2));
    for argument in &args[2..] {
        let Some(text) = value::as_str(*argument).or_else(|| {
            value::as_bytes(*argument).and_then(|bytes| std::str::from_utf8(bytes).ok())
        }) else {
            return exc::raise_with_message(TYPE_ERROR, "spawnl() arguments must be str");
        };
        argv.push(text.to_string());
    }
    if argv.is_empty() {
        argv.push(path.to_string());
    }
    // `P_WAIT` is 0, `P_NOWAIT` is 1 and `P_NOWAITO` 3 on POSIX.
    if mode == 0 {
        let status = match std::process::Command::new(path).args(&argv[1..]).status() {
            Ok(status) => status,
            Err(error) => return os_error_from_io("spawnl", error, Some(path)),
        };
        if let Some(code) = status.code() {
            return encode_int(i64::from(code));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(signal) = status.signal() {
                return encode_int(-i64::from(signal));
            }
        }
        return encode_int(0);
    }
    match std::process::Command::new(path).args(&argv[1..]).spawn() {
        Ok(child) => encode_int(i64::from(child.id())),
        Err(error) => os_error_from_io("spawnl", error, Some(path)),
    }
}

/// Linux's `PC_*` name table, matching CPython's `os.pathconf_names`.
fn pathconf_name_number(name: &str) -> Option<i64> {
    Some(match name {
        "PC_LINK_MAX" => 0,
        "PC_MAX_CANON" => 1,
        "PC_MAX_INPUT" => 2,
        "PC_NAME_MAX" => 3,
        "PC_PATH_MAX" => 4,
        "PC_PIPE_BUF" => 5,
        "PC_CHOWN_RESTRICTED" => 6,
        "PC_NO_TRUNC" => 7,
        "PC_VDISABLE" => 8,
        "PC_SYNC_IO" => 9,
        "PC_ASYNC_IO" => 10,
        "PC_PRIO_IO" => 11,
        "PC_SOCK_MAXBUF" => 12,
        "PC_FILESIZEBITS" => 13,
        "PC_REC_INCR_XFER_SIZE" => 14,
        "PC_REC_MAX_XFER_SIZE" => 15,
        "PC_REC_MIN_XFER_SIZE" => 16,
        "PC_REC_XFER_ALIGN" => 17,
        "PC_ALLOC_SIZE_MIN" => 18,
        "PC_SYMLINK_MAX" => 19,
        _ => return None,
    })
}

/// `os.pathconf_names`: the cached name-to-number mapping.
fn pathconf_names() -> i64 {
    const KEY: &str = "os.pathconf_names";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let names = [
        "PC_LINK_MAX",
        "PC_MAX_CANON",
        "PC_MAX_INPUT",
        "PC_NAME_MAX",
        "PC_PATH_MAX",
        "PC_PIPE_BUF",
        "PC_CHOWN_RESTRICTED",
        "PC_NO_TRUNC",
        "PC_VDISABLE",
        "PC_SYNC_IO",
        "PC_ASYNC_IO",
        "PC_PRIO_IO",
        "PC_SOCK_MAXBUF",
        "PC_FILESIZEBITS",
        "PC_REC_INCR_XFER_SIZE",
        "PC_REC_MAX_XFER_SIZE",
        "PC_REC_MIN_XFER_SIZE",
        "PC_REC_XFER_ALIGN",
        "PC_ALLOC_SIZE_MIN",
        "PC_SYMLINK_MAX",
    ];
    let dict = value::dict_new(Vec::new());
    let roots = crate::heap::root_values(&[dict]);
    for name in names {
        let key = value::str_alloc(name.to_string());
        let item = encode_int(pathconf_name_number(name).unwrap_or(0));
        if let Some(mut entries) = value::dict_pairs_mut(dict) {
            entries.set(key, item);
        }
        crate::heap::write_barrier_edge(dict, key);
    }
    crate::heap::release_roots(roots);
    globals::registry_set(KEY, dict);
    dict
}

/// `os.pathconf(path, name)`: a POSIX path configuration value.
fn os_pathconf(args: &[i64]) -> i64 {
    let Some((path, display)) = os_filesystem_operand(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "pathconf() argument 1 must be a path, not an instance",
        );
    };
    let number = if let Some(name) = value::as_str(args[1]) {
        match pathconf_name_number(name) {
            Some(number) => number,
            None => {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("unknown pathconf name: {name}"),
                )
            }
        }
    } else if let Some(number) = value::as_integer(args[1]) {
        number
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "pathconf() argument 2 must be a str or int",
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is NUL-terminated and `number` is a valid `_PC_*`.
        let result = unsafe { libc::pathconf(c_path.as_ptr(), number as libc::c_int) };
        if result < 0 {
            return os_error_from_io(
                "pathconf",
                std::io::Error::last_os_error(),
                Some(&display),
            );
        }
        encode_int(result as i64)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, display, number);
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "pathconf is not supported")
    }
}

/// `os.sendfile(out_fd, in_fd, offset, count)`: copy between descriptors.
fn os_sendfile(args: &[i64]) -> i64 {
    let (Some(out), Some(input), Some(offset)) = (
        value::as_integer(args[0]),
        value::as_integer(args[1]),
        value::as_integer(args[2]),
    ) else {
        return exc::raise_with_message(TYPE_ERROR, "sendfile() arguments must be integers");
    };
    let count = match args.get(3).copied() {
        None | Some(NONE) => None,
        Some(argument) => match value::as_integer(argument) {
            Some(count) if count >= 0 => Some(count),
            _ => return exc::raise_with_message(TYPE_ERROR, "sendfile() count must be an integer"),
        },
    };
    #[cfg(target_os = "linux")]
    {
        let count = count.unwrap_or(i64::from(i32::MAX)) as usize;
        let mut current = offset;
        // SAFETY: `sendfile` copies into the destination descriptor; a null
        // offset pointer is not used, so the current file offset is untouched.
        let result = unsafe {
            libc::sendfile(
                out as libc::c_int,
                input as libc::c_int,
                &mut current,
                count,
            )
        };
        if result < 0 {
            return os_error_from_io("sendfile", std::io::Error::last_os_error(), None);
        }
        encode_int(result as i64)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (out, input, offset, count);
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "sendfile is not supported")
    }
}

/// `os.path.samestat(stat1, stat2)`: two `stat_result` values with the same
/// device and inode describe the same file.
fn os_path_samestat(args: &[i64]) -> i64 {
    let field = |instance: i64, name: &str| {
        value::instance_attr(instance, name).and_then(value::as_integer)
    };
    let (Some(left_dev), Some(left_ino)) = (field(args[0], "st_dev"), field(args[0], "st_ino"))
    else {
        return FALSE;
    };
    let (Some(right_dev), Some(right_ino)) = (field(args[1], "st_dev"), field(args[1], "st_ino"))
    else {
        return FALSE;
    };
    value::bool_value(left_dev == right_dev && left_ino == right_ino)
}

/// `os.path.samefile(path1, path2)`: two paths name the same file when their
/// device and inode match.
///
/// This is `genericpath.samefile`, i.e. `os.stat(path1)` and `os.stat(path2)`
/// followed by `samestat`, so a path that cannot be stat'ed propagates its
/// `OSError` (`FileNotFoundError` for a missing file) instead of answering
/// `False`.
fn os_path_samefile(args: &[i64]) -> i64 {
    let left = match os_path_stat_identity("samefile", args[0]) {
        Ok(identity) => identity,
        Err(raised) => return raised,
    };
    let right = match os_path_stat_identity("samefile", args[1]) {
        Ok(identity) => identity,
        Err(raised) => return raised,
    };
    value::bool_value(left == right)
}

/// `os.path.sameopenfile(fd1, fd2)`: two descriptors reference the same file
/// when `fstat` reports the same device and inode.
///
/// This is `genericpath.sameopenfile`. The operands are the integer
/// descriptors `os.fstat` takes; an object with `fileno()` (an open file) is
/// resolved through that method, which is the spelling the function documents
/// and the one `ntpath.sameopenfile` is tested with.
fn os_path_sameopenfile(args: &[i64]) -> i64 {
    let left = match os_path_fstat_identity("sameopenfile", args[0]) {
        Ok(identity) => identity,
        Err(raised) => return raised,
    };
    let right = match os_path_fstat_identity("sameopenfile", args[1]) {
        Ok(identity) => identity,
        Err(raised) => return raised,
    };
    value::bool_value(left == right)
}

/// `(device, inode)` of `path`, the pair `os.path.samefile` compares.
#[cfg(unix)]
fn os_path_stat_identity(function: &str, argument: i64) -> Result<(u64, u64), i64> {
    let Some(path) = os_path_os_string(argument) else {
        if exc::pending() {
            return Err(NONE);
        }
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}: path should be string, bytes or os.PathLike, not {}",
                value::type_name(argument)
            ),
        ));
    };
    let display = path.to_string_lossy().into_owned();
    let Ok(c_path) = std::ffi::CString::new(os_str_bytes(&path)) else {
        return Err(exc::raise_with_message(VALUE_ERROR, "embedded null byte"));
    };
    // SAFETY: `stat` fills a plain C struct for a NUL-terminated path; both
    // live for the duration of the call.
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c_path.as_ptr(), &mut metadata) } != 0 {
        return Err(os_error_from_io(
            function,
            std::io::Error::last_os_error(),
            Some(display.as_str()),
        ));
    }
    Ok((metadata.st_dev as u64, metadata.st_ino as u64))
}

/// `(device, inode)` of `path` without a portable `stat` layout: the
/// descriptor-relative identity calls are Unix-only, like the rest of the
/// descriptor surface.
#[cfg(not(unix))]
fn os_path_stat_identity(function: &str, _argument: i64) -> Result<(u64, u64), i64> {
    Err(exc::raise_with_message(
        exc::NOT_IMPLEMENTED_ERROR,
        &format!("{function} is not supported on this platform"),
    ))
}

/// `(device, inode)` of an open descriptor, the pair `os.path.sameopenfile`
/// compares.
#[cfg(unix)]
fn os_path_fstat_identity(function: &str, argument: i64) -> Result<(u64, u64), i64> {
    let fd = os_path_descriptor(function, argument)?;
    // SAFETY: `fstat` fills a plain C struct and the kernel validates `fd`.
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut metadata) } != 0 {
        return Err(os_error_from_io(
            function,
            std::io::Error::last_os_error(),
            None,
        ));
    }
    Ok((metadata.st_dev as u64, metadata.st_ino as u64))
}

#[cfg(not(unix))]
fn os_path_fstat_identity(function: &str, _argument: i64) -> Result<(u64, u64), i64> {
    Err(exc::raise_with_message(
        exc::NOT_IMPLEMENTED_ERROR,
        &format!("{function} is not supported on this platform"),
    ))
}

/// The descriptor of one `os.path.sameopenfile` operand.
///
/// An integer is used as is (CPython's `os.fstat` takes a descriptor); any
/// other object is asked for `fileno()`, so an open file works too. A value
/// that is neither raises the `TypeError` CPython reports for a non-integer
/// descriptor.
#[cfg(unix)]
fn os_path_descriptor(function: &str, argument: i64) -> Result<libc::c_int, i64> {
    let descriptor = match value::as_integer(argument) {
        Some(descriptor) => descriptor,
        None if value::as_instance(argument).is_some() => {
            let fileno = crate::methods::call(argument, b"fileno".as_ptr(), 6, 0, std::ptr::null());
            if exc::pending() {
                return Err(NONE);
            }
            match value::as_integer(fileno) {
                Some(descriptor) => descriptor,
                None => {
                    return Err(exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "{function}: fileno() returned {}, not an integer",
                            value::type_name(fileno)
                        ),
                    ))
                }
            }
        }
        None => {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(argument)
                ),
            ))
        }
    };
    i32::try_from(descriptor).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// `os.device_encoding(fd)`: the locale encoding when the descriptor is a
/// terminal, otherwise `None` (CPython's `nl_langinfo(CODESET)` behaviour is
/// approximated with the UTF-8 locale this runtime exposes).
fn os_device_encoding(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `isatty` only inspects the descriptor.
    if unsafe { libc::isatty(fd) } == 1 {
        value::str_from_bytes(b"UTF-8")
    } else {
        NONE
    }
}

/// `os.ftruncate(fd, length)`.
fn os_ftruncate(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let Some(length) = value::as_integer(args[1]) else {
        return exc::raise_with_message(TYPE_ERROR, "ftruncate() length must be an integer");
    };
    // SAFETY: `ftruncate` validates the descriptor and length.
    if unsafe { libc::ftruncate(fd, length) } < 0 {
        return os_syscall_error("ftruncate", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.readinto(fd, buffer[, n])`: read up to `n` bytes into a writable
/// bytes-like object (`bytearray` or a contiguous `memoryview` over one).
fn os_readinto(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let buffer = args.get(1).copied().unwrap_or(NONE);
    // The destination's base pointer and writable byte count. `_pyio.FileIO`
    // passes `memoryview(bytearray)` slices here, so views over a bytearray
    // are accepted alongside a plain bytearray.
    let (pointer, capacity) = if let Some(bytes) = value::bytearray_bytes_mut(buffer) {
        (bytes.as_mut_ptr(), bytes.len())
    } else if let Some(view) = value::as_memoryview(buffer) {
        let start = view.offset;
        let visible = view.len().saturating_mul(view.itemsize);
        let contiguous = view.stride == 1 && view.itemsize == 1 && !view.released && !view.readonly;
        let Some(bytes) = value::bytearray_bytes_mut(view.buffer) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "readinto() argument must be a writable bytes-like object",
            );
        };
        if !contiguous || start.checked_add(visible).is_none_or(|end| end > bytes.len()) {
            return exc::raise_with_message(
                TYPE_ERROR,
                "readinto() argument must be a contiguous writable buffer",
            );
        }
        // SAFETY: the view was created over this bytearray and the bounds check
        // above proves `start + visible` lies inside it.
        (unsafe { bytes.as_mut_ptr().add(start) }, visible)
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "readinto() argument must be a writable bytes-like object, not '{}'",
                value::type_name(buffer)
            ),
        );
    };
    let length = match args.get(2).copied() {
        None | Some(NONE) => capacity,
        Some(argument) => match value::as_integer(argument) {
            Some(n) => n.clamp(0, capacity as i64) as usize,
            None => return exc::raise_with_message(TYPE_ERROR, "readinto() n must be an integer"),
        },
    };
    loop {
        // Park the thread for the collector while the descriptor may block.
        crate::heap::blocking_enter();
        // SAFETY: the destination is valid for `length` bytes.
        let read = unsafe { libc::read(fd, pointer.cast(), length) };
        crate::heap::blocking_leave();
        if read < 0 {
            let error = std::io::Error::last_os_error();
            // PEP 475: dispatch handlers on `EINTR` and retry unless one raised.
            if error.raw_os_error() == Some(libc::EINTR) {
                crate::modules::signal_mod::dispatch_pending();
                if exc::pending() {
                    return NONE;
                }
                continue;
            }
            return os_error_from_io("readinto", error, None);
        }
        return encode_int(read as i64);
    }
}

/// `os.login_tty(fd)`: make the descriptor the controlling terminal.
fn os_login_tty(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: the descriptor is validated by the kernel.
    if unsafe { libc::login_tty(fd) } != 0 {
        return os_syscall_error("login_tty", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.setsid()`: create a new session.
fn os_setsid() -> i64 {
    // SAFETY: `setsid` has no arguments and fails with EPERM for a process
    // group leader.
    let result = unsafe { libc::setsid() };
    if result < 0 {
        return os_syscall_error("setsid", std::io::Error::last_os_error(), None);
    }
    encode_int(result as i64)
}

/// `os.forkpty()`: fork a child attached to a new pseudo-terminal.
fn os_forkpty() -> i64 {
    #[cfg(unix)]
    {
        let mut master = -1;
        // SAFETY: the kernel writes the master descriptor and validates the
        // NULL terminal attributes.
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if pid < 0 {
            return os_syscall_error("forkpty", std::io::Error::last_os_error(), None);
        }
        value::tuple_new(vec![encode_int(pid as i64), encode_int(master as i64)])
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "forkpty is unavailable")
    }
}

/// `os.symlink(src, dst)` and `os.link(src, dst)` over path-like operands.
fn os_link_path(function: &str, args: &[i64]) -> i64 {
    let mut paths = [PathBuf::new(), PathBuf::new()];
    for ((path, name), &argument) in paths.iter_mut().zip(["src", "dst"]).zip(args) {
        let Some(text) = os_path_os_string(argument) else {
            if exc::pending() {
                return NONE;
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}: {name} should be string, bytes or os.PathLike, not {}",
                    value::type_name(argument)
                ),
            );
        };
        *path = PathBuf::from(text);
    }
    let [src, dst] = &paths;
    let created = if function == "link" {
        std::fs::hard_link(src, dst)
    } else {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src, dst)
        }
        #[cfg(not(unix))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "symlink is not supported on this platform",
            ))
        }
    };
    match created {
        Ok(()) => NONE,
        Err(error) => os_syscall_error(function, error, src.to_str()),
    }
}

/// Cached class of the iterator `os.walk` returns.
fn os_walk_class() -> i64 {
    const KEY: &str = "os.WalkIterator.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__iter__".to_string(),
            value::native_function_new("os", "WalkIterator.__iter__", 1),
        ),
        (
            "__next__".to_string(),
            value::native_function_new("os", "WalkIterator.__next__", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("WalkIterator".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `os.walk(top, topdown=True, onerror=None, followlinks=False)`.
///
/// A directory is read only when the iterator reaches it, so a top-down caller
/// can prune or reorder `dirnames` in place, as documented for CPython.
fn os_walk(args: &[i64]) -> i64 {
    let top = os_fspath(args[0]);
    if exc::pending() {
        return NONE;
    }
    let flag = |index: usize, default: bool| match args.get(index) {
        Some(&item) => value::truthy(item),
        None => default,
    };
    let (topdown, followlinks) = (flag(1, true), flag(3, false));
    let onerror = args.get(2).copied().unwrap_or(NONE);
    let top_roots = heap::root_values(&[top, onerror]);
    let iterator = value::instance_new(os_walk_class());
    let roots = heap::root_values(&[iterator]);
    for (name, item) in [
        ("_topdown", value::bool_value(topdown)),
        ("_followlinks", value::bool_value(followlinks)),
        ("_onerror", onerror),
        ("_stack", NONE),
        ("_last", NONE),
    ] {
        value::instance_setattr(iterator, name.to_string(), item);
    }
    os_walk_push(iterator, top);
    heap::release_roots(roots);
    heap::release_roots(top_roots);
    iterator
}

/// Pushes a directory still to be read, or a finished `(path, dirnames,
/// filenames)` triple of a bottom-up walk. The stack is a chain of
/// `(item, rest)` pairs; `iterator` must be rooted.
fn os_walk_push(iterator: i64, item: i64) {
    let rest = value::instance_attr(iterator, "_stack").unwrap_or(NONE);
    let item_roots = heap::root_values(&[item, rest]);
    let pair = value::tuple_new(vec![item, rest]);
    let roots = heap::root_values(&[pair]);
    value::instance_setattr(iterator, "_stack".to_string(), pair);
    heap::release_roots(roots);
    heap::release_roots(item_roots);
}

/// A name or path in the flavour (`str` or `bytes`) of the walked directory.
fn os_walk_text(text: &OsStr, bytes: bool) -> i64 {
    if bytes {
        value::bytes_new(os_str_bytes(text))
    } else {
        value::str_alloc(text.to_string_lossy().into_owned())
    }
}

/// Pushes the subdirectories `names` of `top` so that the first is read first.
fn os_walk_descend(iterator: i64, top: i64, names: &[i64], followlinks: bool) {
    let bytes = value::as_bytes(top).is_some();
    let Some(directory) = os_path_os_string(top).map(PathBuf::from) else {
        return;
    };
    for &name in names.iter().rev() {
        let Some(name) = os_path_os_string(name) else {
            if !exc::pending() {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "join() argument must be str, bytes, or os.PathLike object, not '{}'",
                        value::type_name(name)
                    ),
                );
            }
            return;
        };
        let child = directory.join(name);
        if followlinks || !child.is_symlink() {
            os_walk_push(iterator, os_walk_text(child.as_os_str(), bytes));
        }
    }
}

/// Sorted entry names of `directory`, split into directories (including links
/// to directories) and everything else.
fn os_walk_read(directory: &Path) -> std::io::Result<(Vec<std::ffi::OsString>, Vec<std::ffi::OsString>)> {
    let (mut directories, mut files) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.path().is_dir() {
            directories.push(entry.file_name());
        } else {
            files.push(entry.file_name());
        }
    }
    directories.sort();
    files.sort();
    Ok((directories, files))
}

/// `WalkIterator.__next__`.
fn os_walk_next(iterator: i64) -> i64 {
    let roots = heap::root_values(&[iterator]);
    let result = os_walk_step(iterator);
    heap::release_roots(roots);
    result
}

fn os_walk_step(iterator: i64) -> i64 {
    let attribute = |name: &str| value::instance_attr(iterator, name).unwrap_or(NONE);
    let topdown = value::truthy(attribute("_topdown"));
    let followlinks = value::truthy(attribute("_followlinks"));
    // The caller may have edited the list it got last time.
    if let Some(&[top, names, _]) = value::as_tuple(attribute("_last")) {
        let names = value::as_list(names).unwrap_or_default().to_vec();
        let roots = heap::root_values(&names);
        os_walk_descend(iterator, top, &names, followlinks);
        value::instance_setattr(iterator, "_last".to_string(), NONE);
        heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
    }
    loop {
        let Some(&[item, rest]) = value::as_tuple(attribute("_stack")) else {
            return exc::raise_with_message(STOP_ITERATION, "");
        };
        let item_roots = heap::root_values(&[item]);
        value::instance_setattr(iterator, "_stack".to_string(), rest);
        let result = if value::as_tuple(item).is_some() {
            Some(item)
        } else {
            os_walk_visit(iterator, item, topdown, followlinks)
        };
        heap::release_roots(item_roots);
        if exc::pending() {
            return NONE;
        }
        if let Some(result) = result {
            return result;
        }
    }
}

/// Reads the directory `top`: its triple, or `None` when the walk goes on with
/// the next stack entry. `top` must be rooted.
fn os_walk_visit(iterator: i64, top: i64, topdown: bool, followlinks: bool) -> Option<i64> {
    let bytes = value::as_bytes(top).is_some();
    let directory = PathBuf::from(os_path_os_string(top)?);
    let (directories, files) = match os_walk_read(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            let onerror = value::instance_attr(iterator, "_onerror").unwrap_or(NONE);
            if onerror != NONE {
                os_stat_error(error, &directory.to_string_lossy());
                let raised = exc::pending_value();
                let roots = heap::root_values(&[raised]);
                exc::clear();
                crate::builtins::call(onerror, 1, [raised].as_ptr());
                heap::release_roots(roots);
            }
            return None;
        }
    };
    let names = |entries: &[std::ffi::OsString]| {
        let list = value::list_new(Vec::new());
        let roots = heap::root_values(&[list]);
        for entry in entries {
            container::list_append(list, os_walk_text(entry, bytes));
        }
        heap::release_roots(roots);
        list
    };
    let dirnames = names(&directories);
    let roots = heap::root_values(&[dirnames]);
    let filenames = names(&files);
    let file_roots = heap::root_values(&[filenames]);
    let triple = value::tuple_new(vec![top, dirnames, filenames]);
    let triple_roots = heap::root_values(&[triple]);
    if topdown {
        value::instance_setattr(iterator, "_last".to_string(), triple);
    } else {
        os_walk_push(iterator, triple);
        let names = value::as_list(dirnames).unwrap_or_default();
        os_walk_descend(iterator, top, names, followlinks);
    }
    heap::release_roots(triple_roots);
    heap::release_roots(file_roots);
    heap::release_roots(roots);
    topdown.then_some(triple)
}

fn os_lseek(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let Some(offset) = args.get(1).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "lseek() offset must be an integer");
    };
    let Some(whence) = args.get(2).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "lseek() whence must be an integer");
    };
    // SAFETY: the kernel validates the descriptor and whence value.
    let result = unsafe { libc::lseek(fd, offset, whence as libc::c_int) };
    if result < 0 {
        return os_syscall_error("lseek", std::io::Error::last_os_error(), None);
    }
    value::encode_int(result as i64)
        .unwrap_or_else(|| exc::raise_with_message(exc::OVERFLOW_ERROR, "lseek offset overflow"))
}

fn os_access(args: &[i64]) -> i64 {
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "access() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let Some(mode) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "access() mode must be an integer, not {}",
                value::type_name(args[1])
            ),
        );
    };
    // F_OK / X_OK / W_OK / R_OK only; any other mode is not supported.
    let mode = match mode {
        0 => libc::F_OK,
        1 => libc::X_OK,
        2 => libc::W_OK,
        4 => libc::R_OK,
        _ => return FALSE,
    };
    let Ok(path) = std::ffi::CString::new(path) else {
        return FALSE;
    };
    // SAFETY: `path` is a valid NUL-terminated C string and `mode` is one of
    // the `access(2)` flags above.
    let accessible = unsafe { libc::access(path.as_ptr(), mode) } == 0;
    if accessible {
        TRUE
    } else {
        FALSE
    }
}

/// `os.umask(mask)`: set the process umask and return the previous value.
fn os_umask(args: &[i64]) -> i64 {
    let Some(mask) = args.first().copied().and_then(value::as_integer) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "umask() argument must be an integer, not {}",
                args.first()
                    .map_or("nothing", |value| value::type_name(*value))
            ),
        );
    };
    // SAFETY: `umask(2)` has no memory-safety preconditions.
    let previous = unsafe { libc::umask(mask as libc::mode_t) };
    encode_int(i64::from(previous))
}

#[cfg(unix)]
fn parent_pid() -> i64 {
    i64::from(std::os::unix::process::parent_id())
}

#[cfg(not(unix))]
fn parent_pid() -> i64 {
    // No portable parent-process query; report 0 rather than guessing.
    0
}

/// `os.getenv(name[, default])`: the environment value, else the default,
/// else `None`.
fn getenv(args: &[i64]) -> i64 {
    let Some(name) = value::as_str(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("str expected, not {}", value::type_name(args[0])),
        );
    };
    // Copy before querying: the lookup cannot allocate Hydro objects, but the
    // owned name keeps the intent obvious and avoids borrowing across calls.
    let name = name.to_string();
    let fallback = || {
        if args.len() == 2 {
            args[1]
        } else {
            NONE
        }
    };
    if let Some(found) = environ_mapping_get(&name) {
        return found.unwrap_or_else(fallback);
    }
    match std::env::var(&name) {
        Ok(result) => value::str_alloc(result),
        Err(_) => fallback(),
    }
}

/// Positional dispatch shared by the `os` and `os.path` spellings.
fn os_call_hook(module: &str, function: &str, args: &[i64]) -> i64 {
    match module {
        "os" => os_call(function, args),
        "os.path" => os_path_call(function, args),
        _ => missing_attribute(module, function),
    }
}

/// Keyword dispatch shared by the `os` and `os.path` spellings.
fn os_call_kw_hook(
    module: &str,
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    match module {
        "os" => os_call_kw(function, args, keywords.to_vec()),
        "os.path" => os_path_call_kw(function, args, keywords),
        _ => missing_attribute(module, function),
    }
}

/// Constants computed by this build rather than declared in the static spec.
fn os_constant_hook(module: &str, name: &str) -> Option<i64> {
    match module {
        "os" => os_constant_by_name(name),
        "os.path" => os_path_constant(name),
        _ => None,
    }
}

/// `os` constants: the platform's path spellings, open flags, wait/seek
/// values and environment mapping.
fn os_constant_by_name(name: &str) -> Option<i64> {
    Some(match name {
        "name" => {
            let name = if cfg!(windows) { "nt" } else { "posix" };
            value::str_from_bytes(name.as_bytes())
        }
        "sep" => {
            let sep = if cfg!(windows) { "\\" } else { "/" };
            value::str_from_bytes(sep.as_bytes())
        }
        // `os.pardir` is `'..'` on every platform; `posixpath` uses it
        // directly when joining relative paths.
        "pardir" => value::str_from_bytes(b".."),
        "curdir" => value::str_from_bytes(b"."),
        "extsep" => value::str_from_bytes(b"."),
        // The `PATH` list separator, `:` on POSIX and `;` on Windows.
        "pathsep" => {
            let pathsep = if cfg!(windows) { ";" } else { ":" };
            value::str_from_bytes(pathsep.as_bytes())
        }
        "environ" => environ_dict(),
        // `os._Environ`: the type CPython gives `os.environ`. Programs use it
        // as a mapping key/type marker (rich's pretty printer).
        "_Environ" => environ_class(),
        "supports_dir_fd" | "supports_fd" | "supports_follow_symlinks"
        | "supports_effective_ids" => value::set_new(Vec::new()),
        // POSIX exposes the bytes environment (`os.environb`); Windows does
        // not, and CPython reports the flag accordingly.
        "supports_bytes_environ" => value::bool_value(!cfg!(windows)),
        // `os.pathconf_names`: the name table `pathconf` accepts.
        "pathconf_names" => pathconf_names(),
        // `posix._COPYFILE_DATA`: the `copy_file_range`/`sendfile` fastcopy
        // selector shutil passes to `_fastcopy_fcopyfile`.
        "_COPYFILE_DATA" => encode_int(2),
        // `os.DirEntry`: the `scandir` entry class.
        "DirEntry" => os_dir_entry_class(),
        // `os.stat_result`: the struct-sequence class `os.stat()` returns;
        // importable as a type (`pathlib._os` reads `stat_result.st_flags`).
        "stat_result" => crate::modules::helpers::structseq::structseq_class(
            &crate::modules::helpers::structseq::STAT_RESULT_LAYOUT,
        ),
        // `spawn(3)` modes; `P_OVERLAY` is absent on POSIX, as in CPython.
        "P_WAIT" => encode_int(0),
        "P_NOWAIT" => encode_int(1),
        "P_NOWAITO" => encode_int(3),
        // `os.times_result`: the class of the value returned by `os.times()`.
        "times_result" => times_result_class(),
        // `os.environb`: the raw-bytes environment mapping.
        "environb" => environb_dict(),
        // `os.PathLike` is the abstract base of path objects (see
        // [`pathlike_class`]); the class value is stable so `isinstance`
        // can compare it by identity.
        "PathLike" => pathlike_class(),
        // The `scandir()` result types (`os.DirEntry` is handled above).
        "ScandirIterator" => os_scandir_class(),
        "devnull" => {
            let devnull = if cfg!(windows) { "nul" } else { "/dev/null" };
            value::str_from_bytes(devnull.as_bytes())
        }
        "F_OK" => encode_int(libc::F_OK as i64),
        "X_OK" => encode_int(libc::X_OK as i64),
        "W_OK" => encode_int(libc::W_OK as i64),
        "R_OK" => encode_int(libc::R_OK as i64),
        // `<sysexits.h>` exit codes (Linux values).
        "EX_OK" => encode_int(0),
        "EX_USAGE" => encode_int(64),
        "EX_DATAERR" => encode_int(65),
        "EX_NOINPUT" => encode_int(66),
        "EX_NOUSER" => encode_int(67),
        "EX_NOHOST" => encode_int(68),
        "EX_UNAVAILABLE" => encode_int(69),
        "EX_SOFTWARE" => encode_int(70),
        "EX_OSERR" => encode_int(71),
        "EX_OSFILE" => encode_int(72),
        "EX_CANTCREAT" => encode_int(73),
        "EX_IOERR" => encode_int(74),
        "EX_TEMPFAIL" => encode_int(75),
        "EX_PROTOCOL" => encode_int(76),
        "EX_NOPERM" => encode_int(77),
        "EX_CONFIG" => encode_int(78),
        // `file_control` flags for `os.open`: the libc bit values (identical
        // on every supported Unix; Windows has no `os.open` here).
        "O_RDONLY" => encode_int(libc::O_RDONLY as i64),
        "O_WRONLY" => encode_int(libc::O_WRONLY as i64),
        "O_RDWR" => encode_int(libc::O_RDWR as i64),
        "O_CREAT" => encode_int(libc::O_CREAT as i64),
        "O_TRUNC" => encode_int(libc::O_TRUNC as i64),
        "O_APPEND" => encode_int(libc::O_APPEND as i64),
        "O_CLOEXEC" => encode_int(libc::O_CLOEXEC as i64),
        "O_NOCTTY" => encode_int(libc::O_NOCTTY as i64),
        // `altsep` is `None` on POSIX; `defpath` is the POSIX default search
        // path; `WNOHANG` is the non-blocking `waitpid` flag.
        "altsep" => {
            if cfg!(windows) {
                value::str_from_bytes(b"\\")
            } else {
                NONE
            }
        }
        "defpath" => {
            if cfg!(windows) {
                value::str_from_bytes(b".;C:\\bin")
            } else {
                value::str_from_bytes(b":/bin:/usr/bin")
            }
        }
        "WNOHANG" => encode_int(os_wnohang()),
        // `posix_spawn` file-action tags (CPython numbers them 0..3).
        "POSIX_SPAWN_OPEN" => encode_int(0),
        "POSIX_SPAWN_CLOSE" => encode_int(1),
        "POSIX_SPAWN_DUP2" => encode_int(2),
        "POSIX_SPAWN_CLOSEFROM" => encode_int(3),
        // `os.SEEK_*` shares the `io` whence values.
        "SEEK_SET" => encode_int(0),
        "SEEK_CUR" => encode_int(1),
        "SEEK_END" => encode_int(2),
        // Constants the runtime computes from the C library and the platform's
        // own path/flag rules.
        _ => return os_flag_constant(name),
    })
}

/// Attributes that alias a function value from another spelling.
///
/// CPython 3.14 implements `posixpath.splitroot`/`normpath` in C and exposes
/// them as `posix._path_splitroot_ex`/`_path_normpath`; `test_posixpath`
/// asserts the two names are the *same* function object, so resolve them to
/// the cached `os.path` values rather than fresh wrappers.
fn os_getattr_hook(module: &str, name: &str) -> Option<i64> {
    match (module, name) {
        ("os", "_path_splitroot_ex") => {
            Some(value::native_function_cached("os.path", "splitroot", 1))
        }
        ("os", "_path_normpath") => Some(value::native_function_cached("os.path", "normpath", 1)),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(os_call_hook),
    call_kw_module: Some(os_call_kw_hook),
    constant_module: Some(os_constant_hook),
    getattr_module: Some(os_getattr_hook),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

mod specs;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod times_result_tests {
    use super::*;
    use crate::modules::helpers::test_support::*;

    #[test]
    fn times_result_class_exposes_the_five_fields() {
        exc::init();
        let class = get("os", "times_result");
        assert_eq!(value::class_display_name(class), Some("times_result"));
        for (name, expected) in [
            ("n_fields", 5),
            ("n_sequence_fields", 5),
            ("n_unnamed_fields", 0),
        ] {
            assert_eq!(as_int(attribute(class, name)), expected, "{name}");
        }
        let fields = attribute(class, "_fields");
        let names: Vec<&str> = value::as_tuple(fields)
            .expect("_fields tuple")
            .iter()
            .map(|field| value::as_str(*field).expect("field name"))
            .collect();
        assert_eq!(
            names,
            [
                "user",
                "system",
                "children_user",
                "children_system",
                "elapsed"
            ]
        );
    }

    #[test]
    fn stat_result_class_is_exposed() {
        // `pathlib._os` reads `os.stat_result` while importing; a missing
        // attribute broke every test that imports pathlib.
        exc::init();
        let class = get("os", "stat_result");
        assert!(!exc::pending());
        assert_eq!(value::class_display_name(class), Some("stat_result"));
        assert_eq!(as_int(attribute(class, "n_sequence_fields")), 10);
        assert_eq!(as_int(attribute(class, "n_unnamed_fields")), 3);
    }

    #[test]
    fn os_times_returns_the_times_result_value() {
        exc::init();
        let result = call("os", "times", &[]);
        assert!(!exc::pending());
        assert_eq!(
            value::class_display_name(value::instance_class_value(result).expect("instance")),
            Some("times_result")
        );
        let values = structseq_values(result).expect("times_result values");
        assert_eq!(values.len(), 5);
        for value in &values {
            assert!(as_float(*value) >= 0.0);
        }
        assert_eq!(structseq_field(result, "user"), Some(values[0]));
        assert_eq!(structseq_field(result, "elapsed"), Some(values[4]));
        assert_eq!(crate::builtins::len(result), int(5));
        assert_eq!(
            as_float(container::subscript(result, int(0))),
            as_float(values[0])
        );
    }

    #[test]
    fn times_result_constructs_positionally_and_replaces_fields() {
        exc::init();
        let class = get("os", "times_result");
        let values = [1.0, 2.0, 3.0, 4.0, 5.0].map(value::float_new);
        let instance = call_value(class, &values);
        assert!(!exc::pending());
        let stored = structseq_values(instance).expect("constructed times_result");
        assert_eq!(stored, values.to_vec());
        assert_eq!(crate::builtins::len(instance), int(5));

        let slice = crate::builtins::slice_new(&[int(1), int(3)]);
        let window = container::subscript(instance, slice);
        assert_eq!(value::as_tuple(window).expect("slice tuple"), &values[1..3]);

        let replaced = call_kw(
            "os",
            "structseq.__replace__",
            &[instance],
            &[("user", value::float_new(9.0))],
        );
        assert!(!exc::pending());
        let replaced_values = structseq_values(replaced).expect("replaced times_result");
        assert_eq!(as_float(replaced_values[0]), 9.0);
        assert_eq!(as_float(replaced_values[1]), 2.0);

        exc::init();
        assert_eq!(
            call_kw(
                "os",
                "structseq.__replace__",
                &[instance],
                &[("error", value::float_new(1.0))],
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(message().contains("unexpected field name"));
    }
}

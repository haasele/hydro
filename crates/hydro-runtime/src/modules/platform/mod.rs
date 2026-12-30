//! `platform`: the host identity reported through `platform.*`.

use std::cmp::Ordering;

use super::ModuleDef;
use super::*;

fn platform_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "system" => value::str_from_bytes(platform_system().as_bytes()),
        "machine" => value::str_from_bytes(platform_machine().as_bytes()),
        "release" => value::str_alloc(platform_release()),
        "version" => value::str_alloc(platform_version()),
        "node" => value::str_alloc(platform_node()),
        "platform" => {
            // `platform(aliased=False, terse=False)`; the declared parameter
            // names were bound into these slots by the generic keyword binder.
            let aliased = args.first().is_some_and(|flag| value::truthy(*flag));
            let terse = args.get(1).is_some_and(|flag| value::truthy(*flag));
            let system = if aliased {
                platform_system_alias(platform_system())
            } else {
                platform_system()
            };
            // CPython's Windows branch drops the extra fields for `terse`;
            // its Unix branches (including Linux) produce one string either
            // way. Alias renames only apply to the SunOS/win32 spellings.
            if terse && system == "Windows" {
                value::str_alloc(format!("{}-{}", system, platform_release()))
            } else {
                value::str_alloc(format!(
                    "{}-{}-{}",
                    system,
                    platform_release(),
                    platform_machine()
                ))
            }
        }
        "python_version" => value::str_from_bytes(PYTHON_VERSION_STRING.as_bytes()),
        // `tuple(platform.python_version().split('.'))`: the marker evaluator
        // compares `python_version` against `"3.8"` and friends.
        "python_version_tuple" => {
            let parts: Vec<i64> = PYTHON_VERSION_STRING
                .split('.')
                .map(|part| value::str_alloc(part.to_string()))
                .collect();
            value::tuple_new(parts)
        }
        "python_implementation" => value::str_from_bytes(b"Hydro"),
        "python_build" => {
            let (buildno, builddate) = platform_python_build();
            value::tuple_new(vec![value::str_alloc(buildno), value::str_alloc(builddate)])
        }
        "python_compiler" => value::str_from_bytes(b"rustc"),
        "processor" => value::str_from_bytes(platform_processor().as_bytes()),
        "architecture" => value::tuple_new(vec![
            value::str_from_bytes(if usize::BITS == 64 {
                b"64bit"
            } else {
                b"32bit"
            }),
            value::str_from_bytes(match std::env::consts::OS {
                "windows" => b"WindowsPE",
                "macos" => b"Mach-O",
                _ => b"ELF",
            }),
        ]),
        // Non-Android/iOS/macOS CPython returns the caller's defaults.
        "android_ver" => value::namespace_new(vec![
            ("release".to_string(), value::str_from_bytes(b"")),
            ("api_level".to_string(), encode_int(0)),
            ("manufacturer".to_string(), value::str_from_bytes(b"")),
            ("model".to_string(), value::str_from_bytes(b"")),
            ("device".to_string(), value::str_from_bytes(b"")),
            ("is_emulator".to_string(), FALSE),
        ]),
        "ios_ver" => value::namespace_new(vec![
            ("system".to_string(), value::str_from_bytes(b"")),
            ("release".to_string(), value::str_from_bytes(b"")),
            ("model".to_string(), value::str_from_bytes(b"")),
            ("is_simulator".to_string(), FALSE),
        ]),
        "mac_ver" => value::tuple_new(vec![
            value::str_from_bytes(b""),
            value::tuple_new(vec![
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
            ]),
            value::str_from_bytes(b""),
        ]),
        "java_ver" => value::tuple_new(vec![
            value::str_from_bytes(b""),
            value::str_from_bytes(b""),
            value::tuple_new(vec![
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
            ]),
            value::tuple_new(vec![
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
                value::str_from_bytes(b""),
            ]),
        ]),
        "libc_ver" => libc_ver(args),
        "freedesktop_os_release" => value::dict_new(Vec::new()),
        "system_alias" => {
            let system = args
                .first()
                .and_then(|arg| value::as_str(*arg))
                .unwrap_or(platform_system());
            let release = args.get(1).copied().unwrap_or(NONE);
            let version = args.get(2).copied().unwrap_or(NONE);
            let alias = match system {
                "SunOS" => "Solaris",
                "win32" | "win16" => "Windows",
                other => other,
            };
            value::tuple_new(vec![value::str_alloc(alias.to_string()), release, version])
        }
        "python_branch" | "python_revision" => value::str_from_bytes(b""),
        "invalidate_caches" => NONE,
        // Non-Windows CPython returns None/False and an empty win32 version.
        "win32_edition" => NONE,
        "win32_is_iot" => FALSE,
        "win32_ver" => value::tuple_new(vec![
            value::str_from_bytes(b""),
            value::str_from_bytes(b""),
            value::str_from_bytes(b""),
            value::str_from_bytes(b""),
        ]),
        "uname" => platform_uname(),
        // `_comparable_version(version)`: the mixed int/str component list
        // `libc_ver` compares versions with, rendered the way CPython's
        // Python implementation returns it.
        "_comparable_version" => {
            let Some(text) = args.first().and_then(|item| value::as_str(*item)) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "_comparable_version() argument must be str, not {}",
                        args.first()
                            .map(|item| value::type_name(*item))
                            .unwrap_or("None")
                    ),
                );
            };
            let list = value::list_new(Vec::new());
            let roots = heap::root_values(std::slice::from_ref(&list));
            for (stage, component) in comparable_version(text) {
                // CPython's `_comparable_version` returns flat `(stage, value)`
                // pairs: the sort stage precedes each component.
                let stage_item = encode_int(stage);
                let stage_roots = heap::root_values(std::slice::from_ref(&stage_item));
                container::list_append(list, stage_item);
                heap::release_roots(stage_roots);
                let item = match component {
                    VersionComponent::Number(number) => encode_int(number as i64),
                    VersionComponent::Text(text) => value::str_alloc(text),
                };
                let item_roots = heap::root_values(std::slice::from_ref(&item));
                container::list_append(list, item);
                heap::release_roots(item_roots);
            }
            heap::release_roots(roots);
            list
        }
        _ => missing_attribute("platform", function),
    }
}

/// Keyword-aware platform dispatch.
///
/// Every `platform` entry point declares its parameter names in the central
/// spec, and the generic binder has already moved each named argument into its
/// positional slot, so the positional table serves the call unchanged. A name
/// the spec does not declare never reaches here (the frontend rejects it) and
/// is reported like CPython's own "unexpected keyword argument" error.
fn platform_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("platform.{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    platform_call(function, args)
}

// -------------------------------------------------------------------------
// libc_ver
// -------------------------------------------------------------------------

/// `platform.libc_ver(executable=None, lib='', version='', chunksize=16384)`.
///
/// Ports CPython 3.14's implementation: without an `executable` the glibc
/// `os.confstr('CS_GNU_LIBC_VERSION')` answer wins (read through the module, so
/// a program that installs its own `os.confstr` is observed), otherwise
/// `sys.executable` is scanned in `chunksize` windows for a libc marker and the
/// newest marker decides the `(lib, version)` pair. `lib` and `version` are the
/// fallbacks returned when nothing matches.
fn libc_ver(args: &[i64]) -> i64 {
    // The binder filled `executable`, `lib`, `version` and `chunksize`. An
    // omitted slot arrives as `None`, which stands for CPython's `''` default.
    let executable = args.first().copied().unwrap_or(NONE);
    let lib_value = args.get(1).copied().filter(|item| *item != NONE);
    let version_value = args.get(2).copied().filter(|item| *item != NONE);
    let chunksize = match args.get(3).copied().filter(|item| *item != NONE) {
        None => LIBC_VER_CHUNKSIZE,
        Some(item) => match value::as_integer(item) {
            Some(size) => size.max(0) as usize,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "libc_ver() argument 'chunksize' must be int, not {}",
                        value::type_name(item)
                    ),
                )
            }
        },
    };
    let mut scan = LibcScan {
        lib: lib_value
            .and_then(value::as_str)
            .map(str::to_string)
            .unwrap_or_default(),
        lib_value: None,
        ver: None,
    };
    let executable = if value::truthy(executable) {
        executable
    } else {
        // CPython's glibc shortcut, then `sys.executable`.
        if let Some((lib, version)) = libc_confstr_version() {
            let lib = value::str_alloc(lib);
            let lib_roots = heap::root_values(std::slice::from_ref(&lib));
            let version = value::str_alloc(version);
            let result = libc_pair(lib, version);
            heap::release_roots(lib_roots);
            return result;
        }
        let path = std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_empty() {
            return libc_fallback(lib_value, version_value);
        }
        value::str_alloc(path)
    };
    let Some(path) = value::as_str(executable) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "libc_ver() argument 'executable' must be a path-like object, not {}",
                value::type_name(executable)
            ),
        );
    };
    let path = std::fs::canonicalize(path)
        .map(|resolved| resolved.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    if let Err(message) = libc_scan_file(&path, chunksize, &mut scan) {
        return exc::raise_with_message(OS_ERROR, &message);
    }
    let lib = match (scan.lib_value, lib_value) {
        (Some(name), _) => value::str_alloc(name),
        (None, Some(value)) => value,
        (None, None) => value::str_from_bytes(b""),
    };
    let lib_roots = heap::root_values(std::slice::from_ref(&lib));
    let version = match scan.ver {
        Some(version) => value::str_alloc(version),
        None => version_value.unwrap_or_else(|| value::str_from_bytes(b"")),
    };
    let version_roots = heap::root_values(std::slice::from_ref(&version));
    let result = value::tuple_new(vec![lib, version]);
    heap::release_roots(version_roots);
    heap::release_roots(lib_roots);
    result
}

/// `(lib, version)` as the tuple `libc_ver` returns, keeping both strings
/// reachable while the tuple is allocated.
fn libc_pair(lib: i64, version: i64) -> i64 {
    let roots = heap::root_values(&[lib, version]);
    let result = value::tuple_new(vec![lib, version]);
    heap::release_roots(roots);
    result
}

/// The `libc_ver` fallback when there is no executable to scan: the caller's
/// `lib`/`version` values, or `('', '')`.
fn libc_fallback(lib: Option<i64>, version: Option<i64>) -> i64 {
    let lib = lib.unwrap_or_else(|| value::str_from_bytes(b""));
    let lib_roots = heap::root_values(std::slice::from_ref(&lib));
    let version = version.unwrap_or_else(|| value::str_from_bytes(b""));
    let version_roots = heap::root_values(std::slice::from_ref(&version));
    let result = libc_pair(lib, version);
    heap::release_roots(version_roots);
    heap::release_roots(lib_roots);
    result
}

/// CPython 3.14's default read window for `libc_ver`.
const LIBC_VER_CHUNKSIZE: usize = 16_384;

/// The libc markers `libc_ver` looks for, in CPython's exact group layout:
/// 1 `__libc_init`, 2/3 glibc, 4/5/6 `libc.so`, 7/8 `musl-`, 9/10 musl-so.
static LIBC_SEARCH: std::sync::LazyLock<Result<regex::bytes::Regex, String>> =
    std::sync::LazyLock::new(|| {
        // CPython compiles this with `re.ASCII`; the explicit character classes
        // keep the same meaning here, where the haystack is arbitrary binary data.
        regex::bytes::Regex::new(
            r"(?x)
              (__libc_init)
            | (GLIBC_([0-9.]+))
            | (libc(_[0-9A-Za-z_]+)?\.so(?:\.([0-9][0-9.]*))?)
            | (musl-([0-9.]+))
            | ((?:libc\.|ld-)musl(?:-[0-9A-Za-z_]+)?.so(?:\.([0-9][0-9.]*))?)
            ",
        )
        .map_err(|error| error.to_string())
    });

/// The `(lib, version)` state a `libc_ver` scan accumulates.
struct LibcScan {
    /// The lib name in effect, as CPython's `lib` local spells it.
    lib: String,
    /// The replacement module value once a marker named the lib.
    lib_value: Option<String>,
    /// The newest version found so far.
    ver: Option<String>,
}

impl LibcScan {
    fn set_lib(&mut self, name: &str) {
        self.lib = name.to_string();
        self.lib_value = Some(name.to_string());
    }

    fn set_ver(&mut self, version: Option<String>) {
        self.ver = version;
    }
}

/// One version component: a number (stage 100) or a textual marker such as
/// `dev`/`rc`/`pthread`.
enum VersionComponent {
    Number(i128),
    Text(String),
}

/// CPython's `_ver_stages`: the stage a textual version component sorts at.
fn version_stage(text: &str) -> i64 {
    match text {
        "dev" => 10,
        "alpha" | "a" => 20,
        "beta" | "b" => 30,
        "candidate" | "c" => 40,
        "pre" | "preview" => 50,
        "rc" => 60,
        "#" => 70,
        "pl" | "p" => 80,
        "final" => 90,
        _ => 0,
    }
}

/// CPython's `_comparable_version(version)`: splits on digit runs and the
/// `._+-` separators and pairs every component with its stage.
fn comparable_version(version: &str) -> Vec<(i64, VersionComponent)> {
    let mut result = Vec::new();
    let mut digits = String::new();
    let mut text = String::new();
    let flush_digits = |digits: &mut String, result: &mut Vec<(i64, VersionComponent)>| {
        if !digits.is_empty() {
            let number = digits.parse::<i128>().unwrap_or(i128::MAX);
            result.push((100, VersionComponent::Number(number)));
            digits.clear();
        }
    };
    let flush_text = |text: &mut String, result: &mut Vec<(i64, VersionComponent)>| {
        if !text.is_empty() {
            result.push((version_stage(text), VersionComponent::Text(text.clone())));
            text.clear();
        }
    };
    for ch in version.chars() {
        match ch {
            '0'..='9' => {
                flush_text(&mut text, &mut result);
                digits.push(ch);
            }
            '.' | '_' | '+' | '-' => {
                flush_digits(&mut digits, &mut result);
                flush_text(&mut text, &mut result);
            }
            _ => {
                flush_digits(&mut digits, &mut result);
                text.push(ch);
            }
        }
    }
    flush_digits(&mut digits, &mut result);
    flush_text(&mut text, &mut result);
    result
}

/// Orders two version strings the way CPython's component lists compare.
fn version_cmp(left: &str, right: &str) -> Ordering {
    let left = comparable_version(left);
    let right = comparable_version(right);
    for (left_item, right_item) in left.iter().zip(right.iter()) {
        let ordering =
            left_item
                .0
                .cmp(&right_item.0)
                .then_with(|| match (&left_item.1, &right_item.1) {
                    (VersionComponent::Number(a), VersionComponent::Number(b)) => a.cmp(b),
                    (VersionComponent::Text(a), VersionComponent::Text(b)) => a.cmp(b),
                    // A text marker sorts after a number at the same stage,
                    // keeping the order total (`1.2.5` < `1.2.5_pthread`).
                    (VersionComponent::Number(_), VersionComponent::Text(_)) => Ordering::Less,
                    (VersionComponent::Text(_), VersionComponent::Number(_)) => Ordering::Greater,
                });
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

/// `os.confstr('CS_GNU_LIBC_VERSION')` split into `(lib, version)`, read
/// through the module so an installed replacement is observed.
fn libc_confstr_version() -> Option<(String, String)> {
    let argument = value::str_alloc("CS_GNU_LIBC_VERSION".to_string());
    let roots = heap::root_values(std::slice::from_ref(&argument));
    let confstr = crate::modules::module_get_by_name("os", "confstr");
    if exc::pending() {
        // This runtime's `os` may not provide `confstr`; CPython ignores the
        // same `AttributeError`.
        exc::clear();
        heap::release_roots(roots);
        return None;
    }
    let answer = crate::builtins::call(confstr, 1, &argument as *const i64);
    heap::release_roots(roots);
    if exc::pending() {
        // `ValueError` (no `CS_GNU_LIBC_VERSION`) and `OSError` are swallowed.
        exc::clear();
        return None;
    }
    let text = value::as_str(answer)?;
    let mut parts = text.splitn(2, char::is_whitespace);
    let lib = parts.next()?.to_string();
    let version = parts.next()?.to_string();
    Some((lib, version))
}

/// Scans `path` in `chunksize` windows, updating `scan` with every libc marker.
///
/// Direct port of CPython's loop: a window whose last match ends at the buffer
/// end reads another chunk and keeps the final 1000 bytes, so a marker
/// straddling a chunk boundary is still seen.
fn libc_scan_file(path: &str, chunksize: usize, scan: &mut LibcScan) -> Result<(), String> {
    let search = (*LIBC_SEARCH)
        .as_ref()
        .map_err(|error| format!("libc search pattern failed: {error}"))?;
    let mut file = std::fs::File::open(path).map_err(|error| {
        format!(
            "[Errno {}] {}: '{path}'",
            error.raw_os_error().unwrap_or(0),
            error
        )
    })?;
    let mut binary = Vec::new();
    libc_read_chunk(&mut file, chunksize, &mut binary)?;
    let mut position = 0usize;
    while position < binary.len() {
        let found = if contains_libc_marker(&binary) {
            search
                .captures(&binary[position..])
                .and_then(|captures| {
                    let end = captures.get(0)?.end();
                    // Groups 1..=10 mirror CPython's named tuple of matches.
                    let groups: Vec<Option<String>> = (1..=10)
                        .map(|index| {
                            captures
                                .get(index)
                                .map(|group| String::from_utf8_lossy(group.as_bytes()).into_owned())
                        })
                        .collect();
                    Some((end, groups))
                })
        } else {
            None
        };
        // A match that ends exactly at the buffer end may be truncated, so
        // read on before accepting it.
        let truncated = match &found {
            None => true,
            Some((end, _)) => position + end == binary.len(),
        };
        if truncated {
            let loaded = binary.len();
            if libc_read_chunk(&mut file, chunksize, &mut binary)? {
                let keep_from = position.max(loaded.saturating_sub(1000));
                binary.drain(..keep_from);
                position = 0;
                continue;
            }
            if found.is_none() {
                break;
            }
        }
        let Some((end, groups)) = found else {
            break;
        };
        libc_apply_match(&groups, scan);
        position += end;
    }
    Ok(())
}

/// Appends the next `chunksize` window of `file` to `binary`; `false` at EOF.
fn libc_read_chunk(
    file: &mut std::fs::File,
    chunksize: usize,
    binary: &mut Vec<u8>,
) -> Result<bool, String> {
    use std::io::Read;
    let mut buffer = vec![0u8; chunksize];
    let read = file.read(&mut buffer).map_err(|error| {
        format!(
            "[Errno {}] {}",
            error.raw_os_error().unwrap_or(0),
            error
        )
    })?;
    binary.extend_from_slice(&buffer[..read]);
    Ok(read > 0)
}

/// Whether `binary` holds one of the three libc marker spellings CPython
/// looks for before running the full search.
fn contains_libc_marker(binary: &[u8]) -> bool {
    let has = |marker: &[u8]| binary.windows(marker.len()).any(|window| window == marker);
    has(b"libc") || has(b"GLIBC") || has(b"musl")
}

/// Applies one `LIBC_SEARCH` match to `scan`, following CPython's branches.
fn libc_apply_match(groups: &[Option<String>], scan: &mut LibcScan) {
    let group = |index: usize| groups.get(index - 1).cloned().flatten();
    let (libcinit, glibc, glibcversion) = (group(1), group(2), group(3));
    let (so, threads, soversion) = (group(4), group(5), group(6));
    let (musl, muslversion, musl_so, musl_sover) =
        (group(7), group(8), group(9), group(10));
    if libcinit.is_some() && scan.lib.is_empty() {
        scan.set_lib("libc");
    } else if glibc.is_some() {
        if scan.lib != "glibc" {
            scan.set_lib("glibc");
            scan.set_ver(glibcversion);
        } else if let Some(candidate) = glibcversion {
            let newest = scan.ver.clone().map(|current| {
                version_cmp(candidate.as_str(), current.as_str()) != Ordering::Less
            });
            if newest.unwrap_or(true) {
                scan.set_ver(Some(candidate));
            }
        }
    } else if so.is_some() {
        if scan.lib != "glibc" && scan.lib != "musl" {
            scan.set_lib("libc");
            if let Some(soversion) = soversion {
                let newer = scan.ver.clone().map(|current| {
                    version_cmp(soversion.as_str(), current.as_str()) == Ordering::Greater
                });
                if newer.unwrap_or(true) {
                    scan.set_ver(Some(soversion));
                }
            }
            if let (Some(threads), Some(current)) = (threads, scan.ver.clone()) {
                if !current.ends_with(threads.as_str()) {
                    scan.set_ver(Some(format!("{current}{threads}")));
                }
            }
        }
    } else if musl.is_some() {
        scan.set_lib("musl");
        if let Some(muslversion) = muslversion {
            let newer = scan.ver.clone().map(|current| {
                version_cmp(muslversion.as_str(), current.as_str()) == Ordering::Greater
            });
            if newer.unwrap_or(true) {
                scan.set_ver(Some(muslversion));
            }
        }
    } else if musl_so.is_some() {
        scan.set_lib("musl");
        if let Some(musl_sover) = musl_sover {
            let newer = scan.ver.clone().map(|current| {
                version_cmp(musl_sover.as_str(), current.as_str()) == Ordering::Greater
            });
            if newer.unwrap_or(true) {
                scan.set_ver(Some(musl_sover));
            }
        }
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(platform_call),
    call_kw: Some(platform_call_kw),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

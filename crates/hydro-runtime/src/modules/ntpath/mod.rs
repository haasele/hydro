//! `ntpath`: the Windows path grammar, independent of the host platform.
//!
//! Most `ntpath` members share the platform `os.path` implementation through
//! the alias table. The members here cannot: `expanduser`, `expandvars` and
//! `isdevdrive` are defined by `ntpath`'s own Windows rules (or by
//! `genericpath`'s portable fallback), so the dispatcher routes those names to
//! this module before consulting the alias.
//!
//! Both environment-sensitive functions read the **live** `os.environ`
//! mapping. `test.support.os_helper.EnvironmentVarGuard` only mutates that
//! Python mapping (and never `putenv`), so consulting `std::env` would miss
//! every change the guard makes.

use super::ModuleDef;
use crate::core::globals;
use crate::exc::{self, TYPE_ERROR};
use crate::value::{self, FALSE, NONE};

/// `isdevdrive(path)` is declared here because the central `ntpath` spec is
/// the shared `os.path` table; the runtime-owned arity keeps the Windows-only
/// member available on every host.
static ISDEVDRIVE: hydro_ir::stdlib::FunctionSpec = hydro_ir::stdlib::FunctionSpec {
    name: "isdevdrive",
    min_args: 1,
    max_args: 1,
    ret: hydro_ir::Type::Bool,
    params: &["path"],
    dynamic_keywords: false,
};

/// Positional call dispatch for the registry-served `ntpath` module.
///
/// Members this module owns run natively; every other name is the shared
/// `os.path` surface, resolved through the platform module.
fn ntpath_call(function: &str, args: &[i64]) -> i64 {
    if function == "splitroot" {
        return crate::modules::os::ntpath_splitroot(args);
    }
    if let Some(result) = ntpath_dispatch(function, args) {
        return result;
    }
    let resolved = crate::modules::module_get_by_name("os.path", function);
    if crate::exc::pending() {
        return resolved;
    }
    crate::core::builtins::call(resolved, args.len(), args.as_ptr())
}

fn ntpath_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    ntpath_call(function, args)
}

fn ntpath_getattr(_module: &str, name: &str) -> Option<i64> {
    match name {
        "splitroot" => Some(crate::value::native_function_cached(
            "ntpath", "splitroot", 1,
        )),
        "expanduser" => Some(crate::value::native_function_cached(
            "ntpath",
            "expanduser",
            1,
        )),
        "expandvars" => Some(crate::value::native_function_cached(
            "ntpath",
            "expandvars",
            1,
        )),
        "isdevdrive" => Some(crate::value::native_function_cached(
            "ntpath",
            "isdevdrive",
            1,
        )),
        _ => None,
    }
}

/// Constants (`ALLOW_MISSING`, `sep`, ...) come from the shared `os.path`
/// table so identity and values match both spellings.
fn ntpath_constant(name: &str) -> Option<i64> {
    let resolved = crate::modules::module_get_by_name("os.path", name);
    if crate::exc::pending() {
        crate::exc::clear();
        // A genuine miss leaves the attribute error behind; a successful
        // constant may itself have probed an absent binding, so only the
        // `None` result counts as "not served here".
        if resolved == crate::value::NONE {
            return None;
        }
    }
    Some(resolved)
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(ntpath_call),
    call_kw: Some(ntpath_call_kw),
    constant: Some(ntpath_constant),
    getattr_module: Some(ntpath_getattr),
    function_spec: Some(function_spec),
    names: Some(names),
    ..ModuleDef::EMPTY
};

/// Names this module contributes beyond the shared `os.path` spec, so
/// `vars(ntpath)` / `dir(ntpath)` expose the runtime-only member.
static EXTRA_NAMES: &[&str] = &["isdevdrive"];

fn names() -> &'static [&'static str] {
    EXTRA_NAMES
}

fn function_spec(function: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    (function == "isdevdrive").then_some(&ISDEVDRIVE)
}

/// Dispatches the `ntpath` members this module owns. `None` means the caller
/// should fall through to the platform `os.path` alias.
pub(crate) fn ntpath_dispatch(function: &str, args: &[i64]) -> Option<i64> {
    let argument = *args.first()?;
    match function {
        "expanduser" => Some(expanduser(argument)),
        "expandvars" => Some(expandvars(argument)),
        "isdevdrive" => Some(isdevdrive(argument)),
        _ => None,
    }
}

/// A path operand in the flavour CPython preserves: `str` in, `str` out;
/// `bytes` (and bytes-returning path-likes) in, `bytes` out.
enum Operand {
    Text(String),
    Bytes(Vec<u8>),
}

/// Resolves `path` through `os.fspath` semantics.
fn operand(function: &str, argument: i64) -> Option<Operand> {
    if let Some(text) = value::as_str(argument) {
        return Some(Operand::Text(text.to_string()));
    }
    if let Some(bytes) = bytes_operand(argument) {
        return Some(Operand::Bytes(bytes));
    }
    if let Some(path) = value::as_path(argument) {
        return Some(Operand::Text(path.path().to_string()));
    }
    if let Some(path) = crate::modules::os::os_path_os_string(argument) {
        return Some(os_string_operand(path));
    }
    if exc::pending() {
        return None;
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{function}() argument must be str, bytes or os.PathLike object, not {}",
            value::type_name(argument)
        ),
    );
    None
}

/// A real `bytes` operand; `bytearray` is bytes-like but `os.fspath` rejects
/// it, so it must fall through to the path-like handling (and its error).
fn bytes_operand(argument: i64) -> Option<Vec<u8>> {
    if value::as_bytearray(argument).is_some() {
        return None;
    }
    value::as_bytes(argument).map(|bytes| bytes.to_vec())
}

/// Converts a resolved `os.PathLike` result, keeping a bytes flavour when the
/// object's `__fspath__` returned bytes.
fn os_string_operand(path: std::ffi::OsString) -> Operand {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bytes = path.into_vec();
        match String::from_utf8(bytes) {
            Ok(text) => Operand::Text(text),
            Err(error) => Operand::Bytes(error.into_bytes()),
        }
    }
    #[cfg(not(unix))]
    {
        Operand::Text(path.to_string_lossy().into_owned())
    }
}

// Environment ---------------------------------------------------------------

/// The live `os.environ` mapping, when it has been materialised.
///
/// `EnvironmentVarGuard` mutates this Python dict directly; once it exists it
/// is the authority, and an absent key must not fall back to the process
/// environment (the guard commonly removes variables that `putenv` still
/// holds).
fn environ_pairs() -> Option<&'static [(i64, i64)]> {
    let dict = globals::registry_get("os.environ")?;
    value::as_dict(dict)
}

/// `name in os.environ` plus its value. `None` means the mapping was never
/// materialised and the process environment is the fallback; `Some(None)`
/// means the live mapping exists but does not contain `name`.
fn environ_lookup(name: &str) -> Option<Option<String>> {
    if let Some(pairs) = environ_pairs() {
        for (key, item) in pairs {
            if value::as_str(*key) == Some(name) {
                return Some(value::as_str(*item).map(str::to_string));
            }
        }
        return Some(None);
    }
    Some(std::env::var(name).ok())
}

fn environ_text(name: &str) -> Option<String> {
    environ_lookup(name).flatten()
}

/// Raw-bytes lookup for `os.environb`-flavoured operands. The live string
/// mapping is consulted first (the test guard only edits it); a non-UTF-8
/// name that cannot match a string key falls back to the process environment.
fn environ_bytes(name: &[u8]) -> Option<Vec<u8>> {
    if let Some(pairs) = environ_pairs() {
        let key = std::str::from_utf8(name).ok()?;
        for (candidate, item) in pairs {
            if value::as_str(*candidate) == Some(key) {
                return value::as_str(*item).map(|text| text.as_bytes().to_vec());
            }
        }
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(name);
        std::env::var_os(name).map(|contents| contents.as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        let key = std::str::from_utf8(name).ok()?;
        std::env::var(key).ok().map(String::into_bytes)
    }
}

// expandvars ----------------------------------------------------------------

/// `ntpath.expandvars(path)`: `$var`, `${var}` and `%var%` expansion against
/// the live `os.environ`, following CPython's `_varpattern`.
fn expandvars(argument: i64) -> i64 {
    let Some(operand) = operand("expandvars", argument) else {
        return NONE;
    };
    match operand {
        Operand::Text(text) => {
            if !text.contains('$') && !text.contains('%') {
                return value::str_alloc(text);
            }
            let expanded = expand_vars_str_with(&text, &environ_text);
            value::str_alloc(expanded)
        }
        Operand::Bytes(bytes) => {
            if !bytes.contains(&b'$') && !bytes.contains(&b'%') {
                return value::bytes_new(bytes);
            }
            let expanded = expand_vars_bytes_with(&bytes, &environ_bytes);
            value::bytes_new(expanded)
        }
    }
}

/// The `str` half of CPython 3.14's `ntpath.expandvars`. The environment is a
/// lookup closure so the scanner is testable without touching `os.environ`.
///
/// Rules:
/// - text inside single quotes is copied verbatim;
/// - `$$` -> `$` and `%%` -> `%`;
/// - `$name` / `${name}` / `%name%` expand when present;
/// - incomplete or unknown references are copied unchanged.
fn expand_vars_str_with<F>(text: &str, environment: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\'' => {
                out.push('\'');
                index += 1;
                while index < chars.len() && chars[index] != '\'' {
                    out.push(chars[index]);
                    index += 1;
                }
                if index < chars.len() {
                    out.push('\'');
                    index += 1;
                }
            }
            '%' => {
                if chars.get(index + 1) == Some(&'%') {
                    out.push('%');
                    index += 2;
                    continue;
                }
                match (index + 1..chars.len()).find(|&cursor| chars[cursor] == '%') {
                    Some(close) => {
                        let name: String = chars[index + 1..close].iter().collect();
                        match environment(&name) {
                            Some(expanded) => out.push_str(&expanded),
                            None => out.extend(&chars[index..=close]),
                        }
                        index = close + 1;
                    }
                    None => {
                        // `[^%]*%?` consumes the rest; without a closing `%`
                        // the reference is incomplete and stays literal.
                        out.extend(&chars[index..]);
                        index = chars.len();
                    }
                }
            }
            '$' => {
                if chars.get(index + 1) == Some(&'$') {
                    out.push('$');
                    index += 2;
                    continue;
                }
                if chars.get(index + 1) == Some(&'{') {
                    match (index + 2..chars.len()).find(|&cursor| chars[cursor] == '}') {
                        Some(close) => {
                            let name: String = chars[index + 2..close].iter().collect();
                            match environment(&name) {
                                Some(expanded) => out.push_str(&expanded),
                                None => out.extend(&chars[index..=close]),
                            }
                            index = close + 1;
                        }
                        None => {
                            out.extend(&chars[index..]);
                            index = chars.len();
                        }
                    }
                    continue;
                }
                let mut end = index + 1;
                while end < chars.len() && is_variable_char(chars[end]) {
                    end += 1;
                }
                if end == index + 1 {
                    out.push('$');
                    index += 1;
                    continue;
                }
                let name: String = chars[index + 1..end].iter().collect();
                match environment(&name) {
                    Some(expanded) => out.push_str(&expanded),
                    None => out.extend(&chars[index..end]),
                }
                index = end;
            }
            character => {
                out.push(character);
                index += 1;
            }
        }
    }
    out
}

/// `[-\w]` with `re.ASCII`: letters, digits, `_` and `-`.
fn is_variable_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '-'
}

fn is_variable_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// The `bytes` half of `expandvars`; it mirrors [`expand_vars_str_with`].
fn expand_vars_bytes_with<F>(text: &[u8], environment: &F) -> Vec<u8>
where
    F: Fn(&[u8]) -> Option<Vec<u8>>,
{
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        match text[index] {
            b'\'' => {
                out.push(b'\'');
                index += 1;
                while index < text.len() && text[index] != b'\'' {
                    out.push(text[index]);
                    index += 1;
                }
                if index < text.len() {
                    out.push(b'\'');
                    index += 1;
                }
            }
            b'%' => {
                if text.get(index + 1) == Some(&b'%') {
                    out.push(b'%');
                    index += 2;
                    continue;
                }
                match (index + 1..text.len()).find(|&cursor| text[cursor] == b'%') {
                    Some(close) => {
                        let name = &text[index + 1..close];
                        match environment(name) {
                            Some(expanded) => out.extend_from_slice(&expanded),
                            None => out.extend_from_slice(&text[index..=close]),
                        }
                        index = close + 1;
                    }
                    None => {
                        out.extend_from_slice(&text[index..]);
                        index = text.len();
                    }
                }
            }
            b'$' => {
                if text.get(index + 1) == Some(&b'$') {
                    out.push(b'$');
                    index += 2;
                    continue;
                }
                if text.get(index + 1) == Some(&b'{') {
                    match (index + 2..text.len()).find(|&cursor| text[cursor] == b'}') {
                        Some(close) => {
                            let name = &text[index + 2..close];
                            match environment(name) {
                                Some(expanded) => out.extend_from_slice(&expanded),
                                None => out.extend_from_slice(&text[index..=close]),
                            }
                            index = close + 1;
                        }
                        None => {
                            out.extend_from_slice(&text[index..]);
                            index = text.len();
                        }
                    }
                    continue;
                }
                let mut end = index + 1;
                while end < text.len() && is_variable_byte(text[end]) {
                    end += 1;
                }
                if end == index + 1 {
                    out.push(b'$');
                    index += 1;
                    continue;
                }
                let name = &text[index + 1..end];
                match environment(name) {
                    Some(expanded) => out.extend_from_slice(&expanded),
                    None => out.extend_from_slice(&text[index..end]),
                }
                index = end;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

// expanduser ----------------------------------------------------------------

/// `ntpath.expanduser(path)`: `~`/`~user` expansion using the Windows
/// variables (`USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`, and `USERNAME`),
/// never `HOME`.
fn expanduser(argument: i64) -> i64 {
    let Some(operand) = operand("expanduser", argument) else {
        return NONE;
    };
    match operand {
        Operand::Text(path) => value::str_alloc(expand_user_text_with(&path, &environ_text)),
        Operand::Bytes(path) => value::bytes_new(expand_user_bytes_with(&path, &environ_text)),
    }
}

fn expand_user_text_with<F>(path: &str, environment: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    if !path.starts_with('~') {
        return path.to_string();
    }
    let chars: Vec<char> = path.chars().collect();
    let mut end = 1;
    while end < chars.len() && chars[end] != '\\' && chars[end] != '/' {
        end += 1;
    }
    let Some(mut home) = user_home(environment) else {
        return path.to_string();
    };
    if end != 1 {
        let target_user: String = chars[1..end].iter().collect();
        let Some(adjusted) = adjust_user_home(home, &target_user, environment) else {
            return path.to_string();
        };
        home = adjusted;
    }
    let mut expanded = home;
    expanded.extend(&chars[end..]);
    expanded
}

fn expand_user_bytes_with<F>(path: &[u8], environment: &F) -> Vec<u8>
where
    F: Fn(&str) -> Option<String>,
{
    if path.first() != Some(&b'~') {
        return path.to_vec();
    }
    let mut end = 1;
    while end < path.len() && path[end] != b'\\' && path[end] != b'/' {
        end += 1;
    }
    let Some(mut home) = user_home(environment) else {
        return path.to_vec();
    };
    if end != 1 {
        let target_user = String::from_utf8_lossy(&path[1..end]).into_owned();
        let Some(adjusted) = adjust_user_home(home, &target_user, environment) else {
            return path.to_vec();
        };
        home = adjusted;
    }
    let mut expanded = home.into_bytes();
    expanded.extend_from_slice(&path[end..]);
    expanded
}

/// The current user's profile directory, if one can be determined.
fn user_home<F>(environment: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(profile) = environment("USERPROFILE") {
        return Some(profile);
    }
    let home_path = environment("HOMEPATH")?;
    let drive = environment("HOMEDRIVE").unwrap_or_default();
    Some(ntpath_join(&drive, &home_path))
}

/// Resolves `~user` against the current profile layout, or `None` when the
/// guess would be unreliable (CPython's `USERNAME`/basename check).
fn adjust_user_home<F>(home: String, target_user: &str, environment: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let current_user = environment("USERNAME");
    if current_user.as_deref() == Some(target_user) {
        return Some(home);
    }
    if current_user.as_deref() != Some(ntpath_basename(&home).as_str()) {
        return None;
    }
    Some(ntpath_join(&ntpath_dirname(&home), target_user))
}

/// `ntpath.join` for the two fragments `expanduser` combines: a drive (or
/// drive + directory) and a profile path.
///
/// The full `join(*paths)` surface stays with the shared `os.path` member;
/// this reproduces CPython's drive/root rules for the two fragments here so a
/// rooted or drive-qualified profile path composes the way `ntpath` does.
fn ntpath_join(head: &str, tail: &str) -> String {
    if head.is_empty() {
        return tail.to_string();
    }
    if tail.is_empty() {
        return head.to_string();
    }
    let (head_drive, head_root, head_path) = split_drive_root_path(head);
    let (tail_drive, tail_root, tail_path) = split_drive_root_path(tail);
    if !tail_root.is_empty() {
        // A rooted tail replaces the head's root and path, keeping the head's
        // drive unless the tail names its own.
        let drive = if tail_drive.is_empty() {
            head_drive
        } else {
            tail_drive
        };
        return compose_path(drive, tail_root, tail_path);
    }
    if !tail_drive.is_empty() {
        if !tail_drive.eq_ignore_ascii_case(head_drive) {
            return tail.to_string();
        }
        let mut path = head_path.to_string();
        append_separator(&mut path);
        path.push_str(tail_path);
        return compose_path(tail_drive, head_root, &path);
    }
    // Relative tail: append to the head's path.
    let mut path = head_path.to_string();
    append_separator(&mut path);
    path.push_str(tail);
    compose_path(head_drive, head_root, &path)
}

/// The `(drive, root, tail)` triple of a Windows path, using the same
/// boundaries as CPython's `ntpath.splitroot`.
fn split_drive_root_path(path: &str) -> (&str, &str, &str) {
    let drive = ntpath_drive_prefix(path);
    let rest = &path[drive.len()..];
    if starts_with_separator(rest) {
        let (root, tail) = rest.split_at(1);
        (drive, root, tail)
    } else {
        (drive, "", rest)
    }
}

fn compose_path(drive: &str, root: &str, path: &str) -> String {
    let mut composed = String::with_capacity(drive.len() + root.len() + path.len() + 1);
    composed.push_str(drive);
    composed.push_str(root);
    // A UNC drive (`\\server\share`) with no root needs a separator before a
    // relative path; a lettered drive or an already-rooted result does not.
    if !path.is_empty()
        && root.is_empty()
        && !drive.is_empty()
        && !drive.ends_with(':')
        && !drive.ends_with('\\')
        && !drive.ends_with('/')
    {
        composed.push('\\');
    }
    composed.push_str(path);
    composed
}

fn append_separator(path: &mut String) {
    if !path.is_empty() && !path.ends_with('\\') && !path.ends_with('/') {
        path.push('\\');
    }
}

fn starts_with_separator(path: &str) -> bool {
    path.starts_with('\\') || path.starts_with('/')
}

/// The drive prefix of a Windows path: `C:` for a lettered drive, or the
/// `\\server\share` spanning prefix, or `""`.
fn ntpath_drive_prefix(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return &path[..2];
    }
    if bytes.len() >= 2 && is_separator(bytes[0]) && is_separator(bytes[1]) {
        let mut cursor = 2;
        while cursor < bytes.len() && !is_separator(bytes[cursor]) {
            cursor += 1;
        }
        if cursor < bytes.len() {
            cursor += 1;
            while cursor < bytes.len() && !is_separator(bytes[cursor]) {
                cursor += 1;
            }
            return &path[..cursor];
        }
    }
    ""
}

fn is_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

fn ntpath_basename(path: &str) -> String {
    match path.rfind(['\\', '/']) {
        Some(index) => path[index + 1..].to_string(),
        None => path.to_string(),
    }
}

fn ntpath_dirname(path: &str) -> String {
    let Some(index) = path.rfind(['\\', '/']) else {
        return String::new();
    };
    let head = &path[..=index];
    if head.chars().all(|character| character == '\\' || character == '/') {
        return head.to_string();
    }
    // `C:\` is already a root; stripping its separator would turn it into the
    // drive-relative prefix `C:`.
    let drive = ntpath_drive_prefix(path).len();
    if drive > 0
        && head[drive..]
            .chars()
            .all(|character| character == '\\' || character == '/')
    {
        return head.to_string();
    }
    head.trim_end_matches(['\\', '/'])
        .to_string()
}

// isdevdrive ----------------------------------------------------------------

/// `genericpath.isdevdrive`'s portable fallback: validate the path, then
/// report `False`. Dev Drives only exist on Win32.
fn isdevdrive(argument: i64) -> i64 {
    // `os.fspath(path)` is the only validation the generic implementation
    // performs; a valid operand (str, bytes or path-like) never raises.
    if crate::modules::os::os_path_os_string(argument).is_none() {
        if exc::pending() {
            return NONE;
        }
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected str, bytes or os.PathLike object, not {}",
                value::type_name(argument)
            ),
        );
        return NONE;
    }
    FALSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup<'a>(map: &'a HashMap<&'a str, &'a str>) -> impl Fn(&str) -> Option<String> + 'a {
        move |name: &str| map.get(name).map(|value| (*value).to_string())
    }

    #[test]
    fn expandvars_matches_cpython_ntpath_cases() {
        let mut environment = HashMap::new();
        environment.insert("foo", "bar");
        environment.insert("{foo", "baz1");
        environment.insert("{foo}", "baz2");
        let env = lookup(&environment);
        for (input, expected) in [
            ("foo", "foo"),
            ("$foo bar", "bar bar"),
            ("${foo}bar", "barbar"),
            ("$[foo]bar", "$[foo]bar"),
            ("$bar bar", "$bar bar"),
            ("$?bar", "$?bar"),
            ("$foo}bar", "bar}bar"),
            ("${foo", "${foo"),
            ("${{foo}}", "baz1}"),
            ("$foo$foo", "barbar"),
            ("$bar$bar", "$bar$bar"),
            ("%foo% bar", "bar bar"),
            ("%foo%bar", "barbar"),
            ("%foo%%foo%", "barbar"),
            ("%%foo%%foo%foo%", "%foo%foobar"),
            ("%?bar%", "%?bar%"),
            ("%foo%%bar", "bar%bar"),
            ("'%foo%'%bar", "'%foo%'%bar"),
            ("bar'%foo%", "bar'%foo%"),
        ] {
            assert_eq!(expand_vars_str_with(input, &env), expected, "{input:?}");
        }
    }

    #[test]
    fn expandvars_bytes_matches_the_str_scanner() {
        let mut environment = HashMap::new();
        environment.insert("foo", "bar");
        let env = lookup(&environment);
        let bytes = |name: &[u8]| -> Option<Vec<u8>> {
            let name = std::str::from_utf8(name).ok()?;
            env(name).map(String::into_bytes)
        };
        for input in [
            &b"$foo bar"[..],
            &b"${foo}bar"[..],
            &b"$[foo]bar"[..],
            &b"%foo%%bar"[..],
        ] {
            let expected = expand_vars_str_with(std::str::from_utf8(input).unwrap(), &env);
            assert_eq!(
                expand_vars_bytes_with(input, &bytes),
                expected.into_bytes(),
                "{input:?}"
            );
        }
    }

    #[test]
    fn expandvars_handles_large_inputs_linearly() {
        let env = |name: &str| {
            if name == "A" {
                Some("B".to_string())
            } else {
                None
            }
        };
        assert_eq!(expand_vars_str_with(&"%A%".repeat(100_000), &env), "B".repeat(100_000));
        assert_eq!(expand_vars_str_with(&"$$".repeat(100_000), &env), "$".repeat(100_000));
        assert_eq!(
            expand_vars_str_with(&"''".repeat(100_000), &env),
            "''".repeat(100_000)
        );
    }

    #[test]
    fn expanduser_uses_drive_and_username() {
        let mut environment = HashMap::new();
        environment.insert("HOMEDRIVE", "C:\\");
        environment.insert("HOMEPATH", "Users\\eric");
        environment.insert("USERNAME", "eric");
        let env = lookup(&environment);
        assert_eq!(expand_user_text_with("test", &env), "test");
        assert_eq!(expand_user_text_with("~test", &env), "C:\\Users\\test");
        assert_eq!(expand_user_text_with("~", &env), "C:\\Users\\eric");

        let mut without_drive = environment.clone();
        without_drive.remove("HOMEDRIVE");
        let env = lookup(&without_drive);
        assert_eq!(expand_user_text_with("~test", &env), "Users\\test");
        assert_eq!(expand_user_text_with("~", &env), "Users\\eric");
    }

    #[test]
    fn expanduser_uses_userprofile_and_keeps_the_suffix() {
        let mut environment = HashMap::new();
        environment.insert("USERPROFILE", "C:\\Users\\eric");
        environment.insert("USERNAME", "eric");
        environment.insert("HOME", "F:\\");
        let env = lookup(&environment);
        assert_eq!(expand_user_text_with("~test", &env), "C:\\Users\\test");
        assert_eq!(expand_user_text_with("~", &env), "C:\\Users\\eric");
        assert_eq!(
            expand_user_text_with("~test\\foo\\bar", &env),
            "C:\\Users\\test\\foo\\bar"
        );
        assert_eq!(
            expand_user_text_with("~test/foo/bar", &env),
            "C:\\Users\\test/foo/bar"
        );
        assert_eq!(
            expand_user_text_with("~\\foo\\bar", &env),
            "C:\\Users\\eric\\foo\\bar"
        );
        assert_eq!(
            expand_user_text_with("~/foo/bar", &env),
            "C:\\Users\\eric/foo/bar"
        );
        assert_eq!(
            expand_user_bytes_with(b"~test\\foo", &env),
            b"C:\\Users\\test\\foo".to_vec()
        );
    }

    #[test]
    fn expanduser_refuses_to_guess_a_different_profile() {
        let mut environment = HashMap::new();
        environment.insert("USERPROFILE", "C:\\Users\\eric");
        environment.insert("USERNAME", "idle");
        let env = lookup(&environment);
        assert_eq!(expand_user_text_with("~test", &env), "~test");
        assert_eq!(expand_user_text_with("~", &env), "C:\\Users\\eric");

        let empty: HashMap<&str, &str> = HashMap::new();
        let env = lookup(&empty);
        assert_eq!(expand_user_text_with("~test", &env), "~test");
    }

    #[test]
    fn join_and_split_helpers_match_ntpath() {
        // Values verified against CPython 3.14's `ntpath`.
        for (head, tail, expected) in [
            ("C:\\", "\\Users", "C:\\Users"),
            ("C:", "\\Users", "C:\\Users"),
            ("C:\\", "/Users", "C:/Users"),
            ("C:\\", "Users", "C:\\Users"),
            ("C:", "Users", "C:Users"),
            ("C:\\Users", "test", "C:\\Users\\test"),
            ("Users", "test", "Users\\test"),
            ("", "Users", "Users"),
            ("C:\\x", "C:foo", "C:\\x\\foo"),
            ("C:\\", "C:foo", "C:\\foo"),
            ("C:\\", "D:foo", "D:foo"),
            ("\\\\server\\share", "x", "\\\\server\\share\\x"),
            ("\\\\server\\share", "\\x", "\\\\server\\share\\x"),
        ] {
            assert_eq!(ntpath_join(head, tail), expected, "{head:?} + {tail:?}");
        }
        assert_eq!(ntpath_basename("C:\\Users\\eric"), "eric");
        assert_eq!(ntpath_dirname("C:\\Users\\eric"), "C:\\Users");
        assert_eq!(ntpath_dirname("C:\\"), "C:\\");
        assert_eq!(ntpath_dirname("\\Users"), "\\");
        assert_eq!(ntpath_dirname("Users\\eric"), "Users");
    }
}

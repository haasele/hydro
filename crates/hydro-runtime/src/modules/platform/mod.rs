//! `platform`: the host identity reported through `platform.*`.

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
        "libc_ver" => {
            value::tuple_new(vec![value::str_from_bytes(b""), value::str_from_bytes(b"")])
        }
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
        _ => missing_attribute("platform", function),
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(platform_call),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

//! `platform` identity helpers shared by the platform, sys and os modules.

use super::super::*;

pub(crate) fn platform() -> &'static str {
    if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
}
/// Reads a kernel pseudo-file, trimming the trailing newline. Missing files
/// yield the empty string (portable fallback).
pub(crate) fn read_trimmed(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}
pub(crate) fn platform_system() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows",
        other => other,
    }
}
pub(crate) fn platform_machine() -> &'static str {
    std::env::consts::ARCH
}
pub(crate) fn platform_release() -> String {
    if cfg!(target_os = "linux") {
        read_trimmed("/proc/sys/kernel/osrelease")
    } else {
        String::new()
    }
}
pub(crate) fn platform_version() -> String {
    if cfg!(target_os = "linux") {
        read_trimmed("/proc/sys/kernel/version")
    } else {
        String::new()
    }
}
pub(crate) fn platform_node() -> String {
    if let Ok(node) = std::env::var("HOSTNAME") {
        if !node.is_empty() {
            return node;
        }
    }
    if cfg!(target_os = "linux") {
        let node = read_trimmed("/proc/sys/kernel/hostname");
        if !node.is_empty() {
            return node;
        }
    }
    String::new()
}
pub(crate) fn platform_processor() -> &'static str {
    platform_machine()
}
/// CPython's `system_alias`: the marketing names for the systems whose kernel
/// name differs. `platform()` only applies it when `aliased=True`.
pub(crate) fn platform_system_alias(system: &'static str) -> &'static str {
    match system {
        "SunOS" => "Solaris",
        "win32" | "win16" => "Windows",
        other => other,
    }
}
/// `platform.python_build()`: CPython's `_sys_version()[4:6]`.
///
/// The build number is the text between `(` (and an optional `#`) and the
/// first comma, and the build date is the date and time fields inside the
/// parentheses joined by a space. Hydro's `sys.version` is
/// `<version> (Hydro <crate version>)`, so the build number is
/// `Hydro <crate version>` and the build date is empty.
pub(crate) fn platform_python_build() -> (String, String) {
    let version = format!(
        "{PYTHON_VERSION_STRING} (Hydro {})",
        env!("CARGO_PKG_VERSION")
    );
    let Some(open) = version.find('(') else {
        return (String::new(), String::new());
    };
    let rest = &version[open + 1..];
    let rest = rest.strip_prefix('#').unwrap_or(rest);
    let Some(close) = rest.find(')') else {
        return (String::new(), String::new());
    };
    let mut fields = rest[..close].splitn(3, ',');
    let buildno = fields.next().unwrap_or("").trim().to_string();
    let builddate = match (fields.next(), fields.next()) {
        (Some(date), Some(time)) => format!("{} {}", date.trim(), time.trim()),
        (Some(date), None) => date.trim().to_string(),
        _ => String::new(),
    };
    (buildno, builddate)
}
/// `platform.uname()`: the six-field `uname_result` namedtuple.
///
/// The identity fields mirror the individual `platform` helpers, so
/// `platform.uname().machine == platform.machine()` and the value unpacks in
/// CPython's `system, node, release, version, machine, processor` order.
pub(crate) fn platform_uname() -> i64 {
    platform_uname_result([
        ("system", platform_system().to_string()),
        ("node", platform_node()),
        ("release", platform_release()),
        ("version", platform_version()),
        ("machine", platform_machine().to_string()),
        ("processor", platform_processor().to_string()),
    ])
}
pub(crate) fn cpu_count() -> i64 {
    std::thread::available_parallelism()
        .map(|count| count.get() as i64)
        .unwrap_or(1)
}
/// `os.process_cpu_count()`: the CPUs available to this process. The standard
/// library exposes the affinity-aware count (when it can), which is what CPython
/// reports; `available_parallelism` is the portable approximation.
pub(crate) fn process_cpu_count() -> i64 {
    cpu_count()
}

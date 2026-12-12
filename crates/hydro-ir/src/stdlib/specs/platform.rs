//! `platform` stdlib module spec.

use super::super::prelude::*;

/// `platform`: build and uname facts. `platform(aliased=False, terse=False)`
/// takes CPython's two documented keyword arguments; `python_build()` and
/// `python_compiler()` read the same `sys.version` provenance as the CPython
/// pure-Python implementation.
pub static PLATFORM: ModuleSpec = ModuleSpec {
    name: "platform",
    functions: &[
        f("system", 0, 0, Type::Str),
        f("machine", 0, 0, Type::Str),
        f("release", 0, 0, Type::Str),
        f("version", 0, 0, Type::Str),
        f("node", 0, 0, Type::Str),
        kw("platform", 0, 2, Type::Str, &["aliased", "terse"]),
        f("python_version", 0, 0, Type::Str),
        f("python_version_tuple", 0, 0, Type::Tuple),
        f("python_implementation", 0, 0, Type::Str),
        // `python_build()` -> `(buildno, builddate)` and
        // `python_compiler()` -> the compiler identification.
        f("python_build", 0, 0, Type::Tuple),
        f("python_compiler", 0, 0, Type::Str),
        f("processor", 0, 0, Type::Str),
        kw(
            "architecture",
            0,
            3,
            Type::Tuple,
            &["executable", "bits", "linkage"],
        ),
        kw(
            "android_ver",
            0,
            6,
            Type::Any,
            &[
                "release",
                "api_level",
                "manufacturer",
                "model",
                "device",
                "is_emulator",
            ],
        ),
        kw(
            "ios_ver",
            0,
            4,
            Type::Any,
            &["system", "release", "model", "is_simulator"],
        ),
        kw(
            "mac_ver",
            0,
            3,
            Type::Tuple,
            &["release", "versioninfo", "machine"],
        ),
        kw(
            "java_ver",
            0,
            4,
            Type::Tuple,
            &["release", "vendor", "vminfo", "osinfo"],
        ),
        // `libc_ver(executable=None, lib='', version='', chunksize=16384)`:
        // CPython 3.14 reads the executable in `chunksize` windows, so the
        // window size is part of the documented keyword surface.
        kw(
            "libc_ver",
            0,
            4,
            Type::Tuple,
            &["executable", "lib", "version", "chunksize"],
        ),
        f("freedesktop_os_release", 0, 0, Type::Any),
        f("system_alias", 3, 3, Type::Tuple),
        f("python_branch", 0, 0, Type::Str),
        f("python_revision", 0, 0, Type::Str),
        f("invalidate_caches", 0, 0, Type::None),
        // Windows-only helpers return the non-Windows fallbacks: no edition,
        // not IoT, and four empty version fields.
        f("win32_edition", 0, 0, Type::Any),
        f("win32_is_iot", 0, 0, Type::Bool),
        f("win32_ver", 0, 0, Type::Tuple),
        // `platform.uname()`: CPython's `uname_result` namedtuple with
        // `system`/`node`/`release`/`version`/`machine`/`processor`.
        f("uname", 0, 0, Type::Any),
        // `_comparable_version(version)`: the component list
        // `_sys_version`/`_java_ver` compare against.
        f("_comparable_version", 1, 1, Type::List),
    ],
    constants: &[],
};

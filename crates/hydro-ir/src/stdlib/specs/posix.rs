//! `posix` stdlib module spec.

use super::super::prelude::*;
use super::os::OS;

/// `posix`: the Unix flavour of `os`. The table is `os`'s, so the platform
/// spelling resolves the same names.
pub static POSIX: ModuleSpec = ModuleSpec {
    name: "posix",
    functions: OS.functions,
    constants: OS.constants,
};

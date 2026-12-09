//! `posixpath` stdlib module spec.

use super::super::prelude::*;
use super::os_path::OS_PATH;

/// `posixpath`: the POSIX `os.path` implementation. `os.path` already is the
/// POSIX module, so the names are shared. (`ntpath` below aliases the same
/// table: the function surface is identical; only Windows path syntax would
/// differ.)
pub static POSIXPATH: ModuleSpec = ModuleSpec {
    name: "posixpath",
    functions: OS_PATH.functions,
    constants: OS_PATH.constants,
};

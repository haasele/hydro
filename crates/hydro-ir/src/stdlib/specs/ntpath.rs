//! `ntpath` stdlib module spec.

use super::super::prelude::*;
use super::os_path::OS_PATH;

/// `ntpath`: the Windows `os.path` implementation, aliased to the same
/// function surface as `posixpath`.
pub static NTPATH: ModuleSpec = ModuleSpec {
    name: "ntpath",
    functions: OS_PATH.functions,
    constants: OS_PATH.constants,
};

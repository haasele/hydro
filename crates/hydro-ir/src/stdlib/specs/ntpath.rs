//! `ntpath` stdlib module spec.

use super::super::prelude::*;
use super::os_path::OS_PATH;

/// `ntpath`: the Windows `os.path` implementation, aliased to the same
/// function surface as `posixpath`.
///
/// `isdevdrive` is not in the shared table: the runtime owns that member
/// (see the native `ntpath` module), so the static alias table stays
/// identical to `os.path` as the alias invariant test requires.
pub static NTPATH: ModuleSpec = ModuleSpec {
    name: "ntpath",
    functions: OS_PATH.functions,
    constants: OS_PATH.constants,
};

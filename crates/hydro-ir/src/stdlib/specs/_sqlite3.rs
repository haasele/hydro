//! `_sqlite3` stdlib module spec.

use super::super::prelude::*;

use super::sqlite3::SQLITE3;

/// `_sqlite3`: the C accelerator spelling of `sqlite3`; same surface.
pub static _SQLITE3: ModuleSpec = ModuleSpec {
    name: "_sqlite3",
    functions: SQLITE3.functions,
    constants: SQLITE3.constants,
};

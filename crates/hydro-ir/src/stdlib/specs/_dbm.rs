//! `_dbm` stdlib module spec.

use super::super::prelude::*;

/// `_dbm`: the NDBM backend behind `dbm.ndbm`. Its mapping object has no
/// `firstkey`/`nextkey`/`sync`, matching CPython.
pub static DBM: ModuleSpec = ModuleSpec {
    name: "_dbm",
    functions: &[
        f("open", 1, 3, Type::Any),
        f("_dbm_close", 1, 1, Type::None),
        f("_dbm_keys", 1, 1, Type::List),
        f("_dbm_get", 1, 3, Type::Any),
        f("_dbm_setdefault", 1, 3, Type::Any),
        f("_dbm_clear", 1, 1, Type::None),
        f("_dbm_contains", 2, 2, Type::Bool),
        f("_dbm_len", 1, 1, Type::Int),
        f("_dbm_bool", 1, 1, Type::Bool),
        f("_dbm_getitem", 2, 2, Type::Any),
        f("_dbm_setitem", 3, 3, Type::None),
        f("_dbm_delitem", 2, 2, Type::None),
        f("_dbm_enter", 1, 1, Type::Any),
        f("_dbm_exit", 1, 4, Type::None),
    ],
    constants: &[
        c("error", Type::Any),
        // The mapping type itself, like CPython's `_dbm.dbm`.
        c("dbm", Type::Any),
        c("library", Type::Str),
    ],
};

//! `_gdbm` stdlib module spec.

use super::super::prelude::*;

/// `_gdbm`: the libgdbm backend behind `dbm.gnu`. `open` returns a `gdbm`
/// mapping object; the `_gdbm_*` entries are that object's native method
/// bodies (the receiver is included in each arity).
pub static GDBM: ModuleSpec = ModuleSpec {
    name: "_gdbm",
    functions: &[
        f("open", 1, 3, Type::Any),
        f("_gdbm_close", 1, 1, Type::None),
        f("_gdbm_keys", 1, 1, Type::List),
        f("_gdbm_get", 1, 3, Type::Any),
        f("_gdbm_setdefault", 1, 3, Type::Any),
        f("_gdbm_firstkey", 1, 1, Type::Any),
        f("_gdbm_nextkey", 2, 2, Type::Any),
        f("_gdbm_reorganize", 1, 1, Type::None),
        f("_gdbm_sync", 1, 1, Type::None),
        f("_gdbm_clear", 1, 1, Type::None),
        f("_gdbm_contains", 2, 2, Type::Bool),
        f("_gdbm_len", 1, 1, Type::Int),
        f("_gdbm_bool", 1, 1, Type::Bool),
        f("_gdbm_getitem", 2, 2, Type::Any),
        f("_gdbm_setitem", 3, 3, Type::None),
        f("_gdbm_delitem", 2, 2, Type::None),
        f("_gdbm_enter", 1, 1, Type::Any),
        f("_gdbm_exit", 1, 4, Type::None),
    ],
    constants: &[
        c("error", Type::Any),
        // The mapping type itself, like CPython's `_gdbm.gdbm`.
        c("gdbm", Type::Any),
        c("open_flags", Type::Str),
        c("_GDBM_VERSION", Type::Tuple),
    ],
};

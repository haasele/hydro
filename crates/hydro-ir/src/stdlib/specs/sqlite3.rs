//! `sqlite3` stdlib module spec.

use super::super::prelude::*;

/// `sqlite3`: the DB-API 2.0 module backed by libsqlite3. `Connection` and
/// `Cursor` are declared both as constructors (module-call lowering) and as
/// constants (class values for `isinstance`/attribute reads).
pub(crate) static SQLITE3_FUNCTIONS: [FunctionSpec; 4] = [
        // `connect(database, ..., uri=False)`: keyword-only `database=` is
        // valid, so the entry is dynamic with zero fixed slots.
        kw_dynamic("connect", 0, 8, Type::Any, &[]),
        f("complete_statement", 1, 1, Type::Bool),
        f("Connection", 1, 8, Type::Any),
        f("Cursor", 1, 1, Type::Any),
];

pub(crate) static SQLITE3_CONSTANTS: [ConstantSpec; 19] = [
        c("Connection", Type::Any),
        c("Cursor", Type::Any),
        c("Error", Type::Any),
        c("Warning", Type::Any),
        c("InterfaceError", Type::Any),
        c("DatabaseError", Type::Any),
        c("DataError", Type::Any),
        c("OperationalError", Type::Any),
        c("IntegrityError", Type::Any),
        c("InternalError", Type::Any),
        c("ProgrammingError", Type::Any),
        c("NotSupportedError", Type::Any),
        c("apilevel", Type::Str),
        c("threadsafety", Type::Int),
        c("paramstyle", Type::Str),
        c("sqlite_version", Type::Str),
        c("sqlite_version_info", Type::Tuple),
        c("PARSE_DECLTYPES", Type::Int),
        c("PARSE_COLNAMES", Type::Int),
];

pub static SQLITE3: ModuleSpec = ModuleSpec {
    name: "sqlite3",
    functions: &SQLITE3_FUNCTIONS,
    constants: &SQLITE3_CONSTANTS,
};

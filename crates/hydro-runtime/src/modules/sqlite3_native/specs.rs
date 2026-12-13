//! Function/arity table for `sqlite3` connection/cursor methods the central spec does not model.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "sqlite3.Connection.__init__",
        native_member("sqlite3.Connection.__init__", 9, 9),
    ),
    (
        // `cursor(factory=Cursor)`: the factory is optional.
        "sqlite3.Connection.cursor",
        native_member("sqlite3.Connection.cursor", 1, 2),
    ),
    (
        // `execute(sql, parameters=(), /)`: the parameters operand is
        // optional, so two to three arguments are accepted.
        "sqlite3.Connection.execute",
        native_member("sqlite3.Connection.execute", 2, 3),
    ),
    (
        "sqlite3.Connection.executemany",
        native_member("sqlite3.Connection.executemany", 3, 3),
    ),
    (
        "sqlite3.Connection.commit",
        native_member("sqlite3.Connection.commit", 1, 1),
    ),
    (
        "sqlite3.Connection.rollback",
        native_member("sqlite3.Connection.rollback", 1, 1),
    ),
    (
        "sqlite3.Connection.close",
        native_member("sqlite3.Connection.close", 1, 1),
    ),
    (
        "sqlite3.Connection.create_function",
        native_dynamic_member(
            "sqlite3.Connection.create_function",
            4,
            4,
            &["name", "narg", "func"],
        ),
    ),
    (
        "sqlite3.Connection.__enter__",
        native_member("sqlite3.Connection.__enter__", 1, 1),
    ),
    (
        "sqlite3.Connection.__exit__",
        native_member("sqlite3.Connection.__exit__", 4, 4),
    ),
    (
        "sqlite3.Cursor.__init__",
        native_member("sqlite3.Cursor.__init__", 2, 2),
    ),
    (
        // `execute(sql, parameters=(), /)`: see `Connection.execute`.
        "sqlite3.Cursor.execute",
        native_member("sqlite3.Cursor.execute", 2, 3),
    ),
    (
        "sqlite3.Cursor.executemany",
        native_member("sqlite3.Cursor.executemany", 3, 3),
    ),
    (
        "sqlite3.Cursor.fetchone",
        native_member("sqlite3.Cursor.fetchone", 1, 1),
    ),
    (
        // `fetchmany(size=cursor.arraysize)`: the size is optional.
        "sqlite3.Cursor.fetchmany",
        native_member("sqlite3.Cursor.fetchmany", 1, 2),
    ),
    (
        "sqlite3.Cursor.fetchall",
        native_member("sqlite3.Cursor.fetchall", 1, 1),
    ),
    (
        "sqlite3.Cursor.close",
        native_member("sqlite3.Cursor.close", 1, 1),
    ),
    (
        "sqlite3.Cursor.__iter__",
        native_member("sqlite3.Cursor.__iter__", 1, 1),
    ),
    (
        "sqlite3.Cursor.__next__",
        native_member("sqlite3.Cursor.__next__", 1, 1),
    ),
    // `sqlite3.Row(cursor, row)` and its mapping surface.
    (
        "sqlite3.Row.__init__",
        native_member("sqlite3.Row.__init__", 3, 3),
    ),
    (
        "sqlite3.Row.__getitem__",
        native_member("sqlite3.Row.__getitem__", 2, 2),
    ),
    ("sqlite3.Row.keys", native_member("sqlite3.Row.keys", 1, 1)),
    ("sqlite3.Row.__iter__", native_member("sqlite3.Row.__iter__", 1, 1)),
    ("sqlite3.Row.__len__", native_member("sqlite3.Row.__len__", 1, 1)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}

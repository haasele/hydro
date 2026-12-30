#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(source: &str) -> i64 {
    value::str_alloc(source.to_string())
}

fn int(number: i64) -> i64 {
    ops::int_result(number)
}

fn method(name: &str, args: &[i64]) -> i64 {
    call(name, args)
}

fn connection() -> i64 {
    let database = text(":memory:");
    let handle = call("connect", &[database]);
    assert!(!exc::pending(), "connect() failed: {:?}", pending_text());
    handle
}

fn pending_text() -> String {
    if exc::pending() {
        value::to_string(exc::pending_value())
    } else {
        String::new()
    }
}

fn expect_error(class: &str) -> String {
    assert!(exc::pending(), "expected {class}, no exception was raised");
    let pending = exc::pending_value();
    let actual = value::instance_class_value(pending)
        .map(|class_value| {
            value::class_display_name(class_value)
                .unwrap_or("?")
                .to_string()
        })
        .unwrap_or_else(|| value::type_name(pending).to_string());
    let message = value::to_string(pending);
    exc::clear();
    assert_eq!(
        actual, class,
        "unexpected exception class (message: {message})"
    );
    message
}

fn rows(value_arg: i64) -> Vec<i64> {
    value::as_list(value_arg).expect("list").to_vec()
}

#[test]
fn create_insert_select_update_and_description() {
    exc::init();
    let conn = connection();

    let cursor = method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, weight REAL)"),
        ],
    );
    assert!(!exc::pending(), "create failed: {:?}", pending_text());
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "rowcount").unwrap()),
        Some(-1)
    );
    assert_eq!(value::instance_attr(cursor, "description").unwrap(), NONE);

    let cursor = method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("INSERT INTO t (name, weight) VALUES (?, ?)"),
            value::tuple_new(vec![text("a"), value::float_new(1.5)]),
        ],
    );
    assert!(!exc::pending(), "insert failed: {:?}", pending_text());
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "rowcount").unwrap()),
        Some(1)
    );
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "lastrowid").unwrap()),
        Some(1)
    );

    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT id, name, weight, NULL FROM t")],
    );
    assert!(!exc::pending(), "select failed: {:?}", pending_text());
    let description = value::instance_attr(cursor, "description").unwrap();
    let columns = value::as_tuple(description).expect("description tuple");
    assert_eq!(columns.len(), 4);
    let first = value::as_tuple(columns[0]).expect("descriptor tuple");
    assert_eq!(first.len(), 7);
    assert_eq!(value::as_str(first[0]), Some("id"));
    assert_eq!(first[1], NONE);

    let row = method("sqlite3.Cursor.fetchone", &[cursor]);
    let fields = value::as_tuple(row).expect("row tuple");
    assert_eq!(value::as_integer(fields[0]), Some(1));
    assert_eq!(value::as_str(fields[1]), Some("a"));
    assert_eq!(value::as_float(fields[2]), Some(1.5));
    assert_eq!(fields[3], NONE);
    assert_eq!(method("sqlite3.Cursor.fetchone", &[cursor]), NONE);

    // update through executemany
    let sets = value::list_new(vec![
        value::tuple_new(vec![text("b"), int(2)]),
        value::tuple_new(vec![text("c"), int(3)]),
    ]);
    let cursor = method(
        "sqlite3.Connection.executemany",
        &[
            conn,
            text("INSERT INTO t (name, weight) VALUES (?, ?)"),
            sets,
        ],
    );
    assert!(!exc::pending(), "executemany failed: {:?}", pending_text());
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "rowcount").unwrap()),
        Some(2)
    );

    let cursor = method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("UPDATE t SET name = ? WHERE id = ?"),
            value::tuple_new(vec![text("z"), int(1)]),
        ],
    );
    assert!(!exc::pending(), "update failed: {:?}", pending_text());
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "rowcount").unwrap()),
        Some(1)
    );

    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT name FROM t ORDER BY id")],
    );
    let all = rows(method("sqlite3.Cursor.fetchall", &[cursor]));
    let names: Vec<String> = all
        .into_iter()
        .map(|row| {
            let fields = value::as_tuple(row).expect("row");
            value::as_str(fields[0]).expect("name").to_string()
        })
        .collect();
    assert_eq!(names, vec!["z", "b", "c"]);

    method("sqlite3.Connection.close", &[conn]);
    assert!(!exc::pending());
}

#[test]
fn rollback_context_manager_and_in_transaction() {
    exc::init();
    let conn = connection();
    method(
        "sqlite3.Connection.execute",
        &[conn, text("CREATE TABLE t (a INTEGER)")],
    );
    assert!(!exc::pending(), "{:?}", pending_text());

    method(
        "sqlite3.Connection.execute",
        &[conn, text("INSERT INTO t VALUES (1)")],
    );
    assert!(!exc::pending(), "{:?}", pending_text());
    assert_eq!(value::instance_attr(conn, "in_transaction").unwrap(), TRUE);

    method("sqlite3.Connection.rollback", &[conn]);
    assert_eq!(value::instance_attr(conn, "in_transaction").unwrap(), FALSE);

    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT COUNT(*) FROM t")],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(0));

    // A failing `with` body rolls back; a successful one commits.
    method(
        "sqlite3.Connection.execute",
        &[conn, text("INSERT INTO t VALUES (2)")],
    );
    assert_eq!(value::instance_attr(conn, "in_transaction").unwrap(), TRUE);
    let failure = method("sqlite3.Connection.__exit__", &[conn, int(1), NONE, NONE]);
    assert_eq!(failure, FALSE);
    assert_eq!(value::instance_attr(conn, "in_transaction").unwrap(), FALSE);
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT COUNT(*) FROM t")],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(0));

    method(
        "sqlite3.Connection.execute",
        &[conn, text("INSERT INTO t VALUES (3)")],
    );
    let success = method("sqlite3.Connection.__exit__", &[conn, NONE, NONE, NONE]);
    assert_eq!(success, FALSE);
    assert_eq!(value::instance_attr(conn, "in_transaction").unwrap(), FALSE);
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT COUNT(*) FROM t")],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(1));
}

#[test]
fn parameter_styles_and_binding_errors() {
    exc::init();
    let conn = connection();
    method(
        "sqlite3.Connection.execute",
        &[conn, text("CREATE TABLE t (a INTEGER, b TEXT)")],
    );
    assert!(!exc::pending());

    method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("INSERT INTO t VALUES (?, ?)"),
            value::list_new(vec![int(1), text("x")]),
        ],
    );
    assert!(!exc::pending(), "{:?}", pending_text());

    // Named binding: `:a` selects the row inserted above (value 1); the
    // unused `b` entry proves extra mapping keys are ignored.
    let mapping = value::dict_new(vec![(text("a"), int(1)), (text("b"), text("y"))]);
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT a FROM t WHERE a = :a"), mapping],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(1));
    let _ = cursor;

    // `$name` is accepted like `:name`; the statement returns the bound
    // values directly, so this does not depend on table contents.
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT :a, $b"), mapping],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(1));
    assert_eq!(value::as_str(row[1]), Some("y"));
    let _ = cursor;

    method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("SELECT ?"),
            value::tuple_new(vec![int(1), int(2)]),
        ],
    );
    let message = expect_error("ProgrammingError");
    assert!(
        message.contains("Incorrect number of bindings supplied"),
        "{message}"
    );

    method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT ?"), text("not a sequence")],
    );
    assert_eq!(
        expect_error("ProgrammingError"),
        "parameters are of unsupported type"
    );

    method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("SELECT :a"),
            value::dict_new(vec![(text("b"), int(1))]),
        ],
    );
    let message = expect_error("ProgrammingError");
    assert!(message.contains("did not supply a value"), "{message}");

    method(
        "sqlite3.Connection.execute",
        &[
            conn,
            text("SELECT ?"),
            value::tuple_new(vec![value::dict_new(Vec::new())]),
        ],
    );
    let message = expect_error("ProgrammingError");
    assert!(message.contains("is not supported"), "{message}");
}

#[test]
fn executemany_binds_each_row_and_reports_rowcount() {
    exc::init();
    let conn = connection();
    method(
        "sqlite3.Connection.execute",
        &[conn, text("CREATE TABLE t (a INTEGER, b TEXT)")],
    );
    assert!(!exc::pending(), "{:?}", pending_text());
    let batch = value::list_new(vec![
        value::tuple_new(vec![int(1), text("a")]),
        value::tuple_new(vec![int(2), text("b")]),
        value::tuple_new(vec![int(3), text("c")]),
    ]);
    let cursor = method(
        "sqlite3.Connection.executemany",
        &[conn, text("INSERT INTO t VALUES (?, ?)"), batch],
    );
    assert!(!exc::pending(), "{:?}", pending_text());
    assert_eq!(
        value::as_integer(value::instance_attr(cursor, "rowcount").unwrap()),
        Some(3)
    );

    let cursor = method(
        "sqlite3.Connection.executemany",
        &[
            conn,
            text("SELECT ?"),
            value::list_new(vec![value::tuple_new(vec![int(1)])]),
        ],
    );
    assert_eq!(
        expect_error("ProgrammingError"),
        "executemany() can only execute DML statements."
    );
    let _ = cursor;

    // fetchmany honours the default arraysize (1) and an explicit size.
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT a FROM t ORDER BY a")],
    );
    let pair = rows(method("sqlite3.Cursor.fetchmany", &[cursor, int(2)]));
    assert_eq!(pair.len(), 2);
    let single = rows(method("sqlite3.Cursor.fetchmany", &[cursor]));
    assert_eq!(single.len(), 1);
    assert_eq!(method("sqlite3.Cursor.fetchone", &[cursor]), NONE);

    // The cursor is its own iterator and raises StopIteration at the end.
    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT a FROM t ORDER BY a")],
    );
    assert_eq!(method("sqlite3.Cursor.__iter__", &[cursor]), cursor);
    let first = method("sqlite3.Cursor.__next__", &[cursor]);
    assert!(value::as_tuple(first).is_some());
    let _ = method("sqlite3.Cursor.__next__", &[cursor]);
    let _ = method("sqlite3.Cursor.__next__", &[cursor]);
    let _ = method("sqlite3.Cursor.__next__", &[cursor]);
    assert_eq!(
        exc::pending_tag(),
        i64::from(exc::STOP_ITERATION),
        "iterator did not stop"
    );
    exc::clear();
}

#[test]
fn errors_map_onto_dbapi_classes() {
    exc::init();
    let conn = connection();
    method(
        "sqlite3.Connection.execute",
        &[conn, text("CREATE TABLE t (id INTEGER PRIMARY KEY)")],
    );
    method(
        "sqlite3.Connection.execute",
        &[conn, text("INSERT INTO t VALUES (1)")],
    );
    assert!(!exc::pending(), "{:?}", pending_text());

    method(
        "sqlite3.Connection.execute",
        &[conn, text("INSERT INTO t VALUES (1)")],
    );
    assert!(expect_error("IntegrityError").contains("UNIQUE constraint failed"));

    method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT * FROM missing")],
    );
    assert!(expect_error("OperationalError").contains("no such table"));

    method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT 1; SELECT 2")],
    );
    let message = expect_error("ProgrammingError");
    assert_eq!(message, "You can only execute one statement at a time.");

    let cursor = method("sqlite3.Connection.cursor", &[conn]);
    method("sqlite3.Cursor.close", &[cursor]);
    method("sqlite3.Cursor.fetchone", &[cursor]);
    assert_eq!(
        expect_error("ProgrammingError"),
        "Cannot operate on a closed cursor."
    );

    method("sqlite3.Connection.close", &[conn]);
    method("sqlite3.Connection.execute", &[conn, text("SELECT 1")]);
    assert_eq!(
        expect_error("ProgrammingError"),
        "Cannot operate on a closed database."
    );
}

#[test]
fn create_function_is_a_real_udf() {
    exc::init();
    let conn = connection();
    // A real native callable (`math.sqrt`) as the SQL function.
    let function = value::native_function_new("math", "sqrt", 1);
    assert!(is_callable(function));
    let result = create_function(&[conn, text("mysqrt"), int(1), function], &[]);
    assert!(
        !exc::pending(),
        "create_function failed: {:?}",
        pending_text()
    );
    assert_eq!(result, NONE);

    let cursor = method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT mysqrt(16)")],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_float(row[0]), Some(4.0));

    // `math.sqrt(-1)` raises inside the callback; CPython reports the
    // generic OperationalError and clears the Python exception.
    create_function(&[conn, text("mysqrt"), int(1), function], &[]);
    assert!(!exc::pending(), "{:?}", pending_text());
    method(
        "sqlite3.Connection.execute",
        &[conn, text("SELECT mysqrt(-1)")],
    );
    assert_eq!(
        expect_error("OperationalError"),
        "user-defined function raised exception"
    );
}

#[test]
fn connect_accepts_keywords_and_autocommit_isolation_level() {
    exc::init();
    let keyword_timeout = call_kw(
        "connect",
        &[text(":memory:")],
        &[("timeout".to_string(), value::float_new(1.0))],
    );
    assert!(
        !exc::pending(),
        "keyword connect failed: {:?}",
        pending_text()
    );

    // `isolation_level=None` disables the implicit BEGIN on DML.
    let autocommit = call_kw(
        "connect",
        &[text(":memory:")],
        &[("isolation_level".to_string(), NONE)],
    );
    assert!(!exc::pending(), "{:?}", pending_text());
    assert_eq!(
        value::instance_attr(autocommit, "isolation_level").unwrap(),
        NONE
    );
    method(
        "sqlite3.Connection.execute",
        &[autocommit, text("CREATE TABLE t (a INTEGER)")],
    );
    method(
        "sqlite3.Connection.execute",
        &[autocommit, text("INSERT INTO t VALUES (1)")],
    );
    assert!(!exc::pending(), "{:?}", pending_text());
    assert_eq!(
        value::instance_attr(autocommit, "in_transaction").unwrap(),
        FALSE
    );
    let cursor = method(
        "sqlite3.Connection.execute",
        &[autocommit, text("SELECT COUNT(*) FROM t")],
    );
    let row = value::as_tuple(method("sqlite3.Cursor.fetchone", &[cursor])).expect("row");
    assert_eq!(value::as_integer(row[0]), Some(1));

    // Unknown and duplicated keyword names are rejected.
    call_kw(
        "connect",
        &[text(":memory:")],
        &[("bogus".to_string(), int(1))],
    );
    assert_eq!(
        expect_error("TypeError"),
        "connect() got an unexpected keyword argument 'bogus'"
    );
    call_kw(
        "connect",
        &[text(":memory:")],
        &[("database".to_string(), text(":memory:"))],
    );
    assert_eq!(
        expect_error("TypeError"),
        "connect() got multiple values for argument 'database'"
    );
    let _ = keyword_timeout;
}

#[test]
fn connection_statements_and_module_constants() {
    exc::init();
    assert_eq!(
        constant("apilevel").map(value::to_string),
        Some("2.0".to_string())
    );
    assert_eq!(
        constant("paramstyle").map(value::to_string),
        Some("qmark".to_string())
    );
    assert_eq!(
        constant("threadsafety").and_then(value::as_integer),
        Some(3)
    );
    let version = constant("sqlite_version").expect("sqlite_version");
    assert!(!value::to_string(version).is_empty());
    let info = constant("sqlite_version_info").expect("version_info");
    assert_eq!(value::as_tuple(info).map(<[i64]>::len), Some(3));
    assert_eq!(complete_statement(&[text("SELECT 1;")]), TRUE);
    assert_eq!(complete_statement(&[text("SELECT 1")]), FALSE);

    let conn = connection();
    assert_eq!(method("sqlite3.Connection.__enter__", &[conn]), conn);
}

#[test]
fn module_exposes_registration_registries_and_marker_class() {
    exc::init();
    // `sqlite3.PrepareProtocol` is a real cached class, and the
    // `_sqlite3` spelling resolves to the same object.
    let protocol = constant("PrepareProtocol").expect("PrepareProtocol");
    assert!(value::as_class(protocol).is_some());
    assert_eq!(class_value("_sqlite3", "PrepareProtocol"), Some(protocol));
    // `sqlite3.adapters`/`converters` are the very dicts the binder and
    // the column-converter lookup consult.
    let adapters = constant("adapters").expect("adapters");
    assert_eq!(constant("adapters"), Some(adapters));
    assert_eq!(adapters, adapters_dict());
    let converters = constant("converters").expect("converters");
    assert_eq!(constant("converters"), Some(converters));
    assert_eq!(converters, converters_dict());
    // The `autocommit` sentinel accepted by `connect()`.
    assert_eq!(
        constant("LEGACY_TRANSACTION_CONTROL").and_then(value::as_integer),
        Some(-1)
    );
    // `dbapi2.Binary` is `memoryview` itself, not a wrapper type.
    let binary = constant("Binary").expect("Binary");
    assert_eq!(value::builtin_type_token(binary), Some("memoryview"));
    assert_eq!(constant("no_such_member"), None);
}

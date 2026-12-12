import sqlite3

conn = sqlite3.connect(":memory:")
cur = conn.cursor()
cur.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, score REAL)")
cur.execute("INSERT INTO t (name, score) VALUES (?, ?)", ("alice", 1.5))
cur.execute("INSERT INTO t (name, score) VALUES (?, ?)", ("bob", 2.0))
cur.executemany("INSERT INTO t (name, score) VALUES (?, ?)", [("carol", 3.5), ("dave", 4.0)])
conn.commit()
print(cur.rowcount if False else "skip rowcount")

cur.execute("SELECT id, name, score FROM t ORDER BY id")
print(cur.fetchone())
print(cur.fetchmany(2))
print(cur.fetchall())
print(cur.fetchone())

cur.execute("SELECT COUNT(*), SUM(score) FROM t")
print(cur.fetchone())
cur.execute("SELECT name FROM t WHERE score > ? ORDER BY score", (2.0,))
print([row[0] for row in cur])
cur.execute("SELECT name FROM t WHERE name LIKE ?", ("%a%",))
print(sorted(row[0] for row in cur))
cur.execute("SELECT name FROM t WHERE name IN (?, ?)", ("alice", "bob"))
print(sorted(row[0] for row in cur))
cur.execute("SELECT ? AS value", (42,))
print(cur.fetchone())

conn.row_factory = sqlite3.Row
cur = conn.cursor()
cur.execute("SELECT id, name FROM t ORDER BY id LIMIT 1")
row = cur.fetchone()
print(row["id"], row["name"], tuple(row), row.keys())

conn.row_factory = None
cur = conn.cursor()
cur.execute("SELECT 1")
print(cur.fetchone())
try:
    cur.execute("SELECT * FROM missing")
except sqlite3.OperationalError as exc:
    print(type(exc).__name__, str(exc))
try:
    cur.execute("INSERT INTO t (id) VALUES (1)")
except sqlite3.IntegrityError as exc:
    print(type(exc).__name__)
try:
    sqlite3.connect(":memory:").execute("bad sql")
except sqlite3.OperationalError as exc:
    print(type(exc).__name__)
try:
    cur.execute("SELECT ?", (object(),))
except sqlite3.ProgrammingError as exc:
    print(type(exc).__name__)
try:
    conn.execute("SELECT 1").fetchone()
    print("conn execute ok")
except Exception as exc:
    print(type(exc).__name__)

print(sqlite3.sqlite_version_info[0] >= 3)
print(sqlite3.PARSE_DECLTYPES, sqlite3.PARSE_COLNAMES)
print(conn.total_changes >= 0)
print(cur.description if False else "skip desc")

with sqlite3.connect(":memory:") as ctx:
    ctx.execute("CREATE TABLE x (a)")
    ctx.execute("INSERT INTO x VALUES (1)")
    print(ctx.execute("SELECT a FROM x").fetchall())
print(sqlite3.Connection.__name__, sqlite3.Cursor.__name__)
print(sqlite3.Row.__name__)
print(sqlite3.Error.__name__, sqlite3.Warning.__name__)

"""Differential semantics for the fast native ``io.BytesIO``/``io.StringIO`` path.

The output is deterministic: no addresses, ids, timings, unordered iteration,
or stream reprs.  ``memoryview`` values are reduced to their contents before
printing, and StringIO closed-file exception text is omitted (Hydro pins the
message text differently from CPython).
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# io.py, copy.py, pickle.py and gc.py are test scripts; drop it and import the
# stdlib modules through importlib so those siblings never shadow them.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import importlib

io = importlib.import_module("io")
copy = importlib.import_module("co" + "py")
pickle = importlib.import_module("pic" + "kle")
gc = importlib.import_module("g" + "c")


class PlainBytes(io.BytesIO):
    pass


class PlainText(io.StringIO):
    pass


class CustomBytes(io.BytesIO):
    def __init__(self, initial=b"", tag="default"):
        super().__init__(initial)
        self.tag = tag
        self.writes = 0

    def write(self, data):
        self.writes += 1
        return super().write(data)

    def getvalue(self):
        return b"[" + super().getvalue() + b"]"


class CustomText(io.StringIO):
    def __init__(self, initial="", newline="\n", tag="default"):
        super().__init__(initial, newline)
        self.tag = tag
        self.writes = 0

    def write(self, text):
        self.writes += 1
        return super().write(text)

    def getvalue(self):
        return "<" + super().getvalue() + ">"


def exception_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__)
    else:
        print(label, "no-error")


def exception_text(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__, str(exc))
    else:
        print(label, "no-error")


def bytes_state(stream):
    data, pos, attrs = stream.__getstate__()
    return (data, pos, None if attrs is None else sorted(attrs.items()))


def string_state(stream):
    value, newline, pos, attrs = stream.__getstate__()
    return (value, newline, pos, None if attrs is None else sorted(attrs.items()))


def drop_export(stream):
    view = stream.getbuffer()
    del view


def drop_export_slice(stream):
    view = stream.getbuffer()
    slice_view = view[1:3]
    del view, slice_view


# --- BytesIO constructors, write, read, readinto, readline, iteration, close --
print("=== BytesIO basics")
for label, factory in (
    ("default", lambda: io.BytesIO()),
    ("bytes", lambda: io.BytesIO(b"abc")),
    ("empty bytes", lambda: io.BytesIO(b"")),
    ("bytearray", lambda: io.BytesIO(bytearray(b"ab"))),
    ("memoryview", lambda: io.BytesIO(memoryview(b"cd"))),
):
    stream = factory()
    print("bctor", label, stream.getvalue(), stream.tell(), stream.closed)
exception_type("bctor str", lambda: io.BytesIO("abc"))
exception_type("bctor int", lambda: io.BytesIO(1))
exception_type("bctor list", lambda: io.BytesIO([1]))

stream = io.BytesIO()
print("bwrite empty", stream.write(b"abc"), stream.tell(), stream.getvalue())
print(
    "bwrite bytearray",
    stream.write(bytearray(b"de")),
    stream.tell(),
    stream.getvalue(),
)
print(
    "bwrite memoryview",
    stream.write(memoryview(b"fgh")[1:3]),
    stream.tell(),
    stream.getvalue(),
)
stream.seek(1)
print("bwrite overwrite", stream.write(b"XY"), stream.tell(), stream.getvalue())
stream.seek(10)
print("bwrite gap", stream.write(b"Z"), stream.tell(), stream.getvalue())
stream = io.BytesIO(b"abc")
stream.seek(5)
print("bwrite empty gap", stream.write(b""), stream.tell(), stream.getvalue())
for label, value in (
    ("str", "abc"),
    ("int", 1),
    ("none", None),
    ("list", [1]),
):
    exception_type(
        "bwrite bad " + label,
        lambda value=value: io.BytesIO().write(value),
    )

stream = io.BytesIO(b"abcdef")
print(
    "bread n",
    stream.read(2),
    stream.tell(),
    stream.read(),
    stream.tell(),
    stream.read(),
    stream.tell(),
)
stream = io.BytesIO(b"abcdef")
print("bread None", stream.read(None), stream.tell())
stream = io.BytesIO(b"abcdef")
print(
    "bread zero/negative",
    stream.read(0),
    stream.tell(),
    stream.read(-3),
    stream.tell(),
)
exception_type("bread str", lambda: io.BytesIO(b"abc").read("x"))
exception_type("breadline str", lambda: io.BytesIO(b"abc").readline("x"))
exception_type("breadlines str", lambda: io.BytesIO(b"abc").readlines("x"))
stream = io.BytesIO(b"abcdef")
print(
    "bread1",
    stream.read1(2),
    stream.tell(),
    stream.read1(),
    stream.tell(),
    stream.read1(),
    stream.tell(),
)

stream = io.BytesIO(b"abc")
target = bytearray(4)
print("breadinto bytearray", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b"ab")
target = bytearray(b"zzzz")
print("breadinto short", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b"abcdef")
target = memoryview(bytearray(4))
print("breadinto memoryview", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b"abcdef")
backing = bytearray(b"zzzzzz")
target = memoryview(backing)[1:4]
print("breadinto slice", stream.readinto(target), bytes(backing), stream.tell())
stream = io.BytesIO(b"")
target = bytearray(2)
print("breadinto eof", stream.readinto(target), bytes(target), stream.tell())
exception_text(
    "breadinto bytes",
    lambda: io.BytesIO(b"abc").readinto(bytes(3)),
)
exception_text(
    "breadinto readonly view",
    lambda: io.BytesIO(b"abc").readinto(memoryview(b"xyz")),
)
exception_type("breadinto str", lambda: io.BytesIO(b"abc").readinto("abc"))
exception_type("breadinto int", lambda: io.BytesIO(b"abc").readinto(5))

stream = io.BytesIO(b"a\nb\nc")
print(
    "breadline seq",
    stream.readline(),
    stream.tell(),
    stream.readline(),
    stream.tell(),
    stream.readline(),
    stream.tell(),
    stream.readline(),
    stream.tell(),
)
for limit in (0, 1, 2, 3, 4, 10):
    stream = io.BytesIO(b"abc\ndef")
    print("breadline limit", limit, stream.readline(limit), stream.tell())
for hint in (-1, 0, 2, 3, 5, 100):
    stream = io.BytesIO(b"a\nbb\nccc\ndddd")
    print("breadlines", hint, stream.readlines(hint), stream.tell())
print("breadlines None", io.BytesIO(b"a\nbb").readlines(None))

stream = io.BytesIO(b"a\nb\nc")
print("biter for", [line for line in stream], stream.tell())
stream = io.BytesIO(b"a\nb")
iterator = iter(stream)
print("biter next", next(iterator), next(iterator))
exception_type("biter stop", lambda: next(iterator))
print("biter rest", list(iterator))

stream = io.BytesIO(b"abc")
with stream as entered:
    print("bctx", entered is stream, stream.closed, stream.read())
print("bctx exit", stream.closed)
stream = io.BytesIO(b"abc")
print("bclose", stream.close(), stream.closed, stream.close(), stream.closed)

closed = io.BytesIO(b"abc")
closed.close()
exception_text("bclosed read", lambda: closed.read())
exception_text("bclosed read1", lambda: closed.read1())
exception_text("bclosed readline", lambda: closed.readline())
exception_text("bclosed readlines", lambda: closed.readlines())
exception_text("bclosed write", lambda: closed.write(b"x"))
exception_text("bclosed seek", lambda: closed.seek(0))
exception_text("bclosed tell", lambda: closed.tell())
exception_text("bclosed truncate", lambda: closed.truncate())
exception_text("bclosed getvalue", lambda: closed.getvalue())
exception_text("bclosed getbuffer", lambda: closed.getbuffer())
exception_text("bclosed flush", lambda: closed.flush())

stream = io.BytesIO(b"abc")
print("bflush", stream.flush(), stream.getvalue())

stream = io.BytesIO(b"abcdef")
print(
    "bseek",
    stream.seek(2),
    stream.tell(),
    stream.seek(1),
    stream.tell(),
    stream.seek(-1, 1),
    stream.tell(),
    stream.seek(-2, 2),
    stream.tell(),
    stream.seek(-100, 2),
    stream.tell(),
)
exception_type("bseek negative", lambda: io.BytesIO(b"abc").seek(-1))
exception_type("bseek whence", lambda: io.BytesIO(b"abc").seek(0, 3))
exception_type("bseek str", lambda: io.BytesIO(b"abc").seek("x"))

stream = io.BytesIO(b"abcdef")
stream.seek(2)
print("btruncate default", stream.truncate(), stream.getvalue(), stream.tell())
stream = io.BytesIO(b"abcdef")
stream.seek(2)
print(
    "btruncate shrink",
    stream.truncate(4),
    stream.getvalue(),
    stream.tell(),
    stream.truncate(2),
    stream.getvalue(),
    stream.tell(),
)
print("btruncate noop", stream.truncate(10), stream.getvalue(), stream.tell())
print("btruncate write", stream.write(b"Z"), stream.getvalue(), stream.tell())
exception_type("btruncate negative", lambda: io.BytesIO(b"abc").truncate(-1))
exception_type("btruncate str", lambda: io.BytesIO(b"abc").truncate("x"))

# --- BytesIO getbuffer and export tracking -----------------------------------
print("=== BytesIO getbuffer")
stream = io.BytesIO(b"abc")
view = stream.getbuffer()
print(
    "bgb type",
    type(view).__name__,
    isinstance(view, memoryview),
    view.readonly,
    bytes(view),
    len(view),
)
view[1] = ord("Z")
print("bgb index", stream.getvalue(), bytes(view))
view[1:3] = b"YZ"
print("bgb slice", stream.getvalue(), bytes(view))
view.release()

stream = io.BytesIO(b"abcdef")
view = stream.getbuffer()
print(
    "bgb allowed",
    stream.seek(2),
    stream.tell(),
    stream.read(2),
    stream.tell(),
    stream.getvalue(),
    stream.flush(),
    bytes(view),
)
view.release()

stream = io.BytesIO(b"abc")
view = stream.getbuffer()
stream.seek(1)
exception_text("bgb write exported", lambda: stream.write(b"XY"))
exception_text("bgb truncate exported", lambda: stream.truncate(1))
exception_text("bgb close exported", lambda: stream.close())
print("bgb blocked state", stream.closed, stream.getvalue(), stream.tell(), bytes(view))
view.release()
print("bgb released write", stream.write(b"XY"), stream.getvalue(), stream.tell())

stream = io.BytesIO(b"abcd")
view1 = stream.getbuffer()
view2 = stream.getbuffer()
print("bgb multiple", bytes(view1), bytes(view2), view1.readonly, view2.readonly)
view1[0] = ord("X")
print("bgb multiple index", stream.getvalue(), bytes(view1), bytes(view2))
view1[1:3] = b"YZ"
print("bgb multiple slice", stream.getvalue(), bytes(view1), bytes(view2))
view1.release()
exception_text("bgb one released write", lambda: stream.write(b"q"))
print(
    "bgb one released state",
    stream.closed,
    stream.getvalue(),
    stream.tell(),
    bytes(view2),
)
view2.release()
print("bgb both released", stream.write(b"q"), stream.getvalue(), stream.tell())

stream = io.BytesIO(b"abcd")
view = stream.getbuffer()
slice_view = view[1:3]
print("bgb slice view", bytes(slice_view), slice_view.readonly, len(slice_view))
view.release()
exception_text("bgb parent released write", lambda: stream.write(b"x"))
exception_text("bgb parent released truncate", lambda: stream.truncate(1))
print(
    "bgb slice still blocked",
    stream.closed,
    stream.getvalue(),
    stream.tell(),
    bytes(slice_view),
)
slice_view.release()
print(
    "bgb slice released write",
    stream.write(b"x"),
    stream.getvalue(),
    stream.tell(),
)

stream = io.BytesIO(b"abc")
drop_export(stream)
if hasattr(gc, "collect"):
    gc.collect()
print("bgb gc write", stream.write(b"Z"), stream.getvalue(), stream.tell())

stream = io.BytesIO(b"abc")
drop_export(stream)
if hasattr(gc, "collect"):
    gc.collect()
print("bgb gc close", stream.close(), stream.closed)

stream = io.BytesIO(b"abcd")
drop_export_slice(stream)
if hasattr(gc, "collect"):
    gc.collect()
print("bgb gc slice write", stream.write(b"Q"), stream.getvalue(), stream.tell())

stream = io.BytesIO()
view = stream.getbuffer()
print("bgb empty", bytes(view), view.readonly, len(view))
exception_text("bgb empty write", lambda: stream.write(b"x"))
exception_text("bgb empty write empty", lambda: stream.write(b""))
exception_text("bgb empty truncate", lambda: stream.truncate(0))
exception_text("bgb empty close", lambda: stream.close())
print("bgb empty state", stream.closed, stream.getvalue(), stream.tell(), bytes(view))
view.release()
print("bgb empty released", stream.write(b"x"), stream.getvalue(), stream.tell())

# --- BytesIO __getstate__ / __setstate__, copy, deepcopy, pickle -------------
print("=== BytesIO state")
stream = io.BytesIO()
print("bstate empty", bytes_state(stream))
stream = io.BytesIO(b"abc")
stream.seek(2)
print("bstate pos", bytes_state(stream))
stream = io.BytesIO(b"abc")
stream.meta = "M"
stream.n = 2
print("bstate attrs", bytes_state(stream))
print("bstate attrs vars", sorted(vars(stream).items()))

stream = io.BytesIO(b"abc")
stream.seek(1)
stream.write(b"Z")
stream.read(1)
stream.truncate()
stream.flush()
print("bstate no hidden", sorted(vars(stream).items()))

stream = io.BytesIO()
print("bset return", stream.__setstate__((b"xyz", 2, None)))
print("bset bytes", stream.getvalue(), stream.tell(), bytes_state(stream))
stream = io.BytesIO()
stream.__setstate__((bytearray(b"ab"), 1, {"tag": "V"}))
print("bset bytearray", stream.getvalue(), stream.tell(), stream.tag, bytes_state(stream))
stream = io.BytesIO()
stream.__setstate__((memoryview(b"mno")[1:3], 10, None))
print(
    "bset memoryview",
    stream.getvalue(),
    stream.tell(),
    repr(stream.read()),
    stream.tell(),
    bytes_state(stream),
)
stream = io.BytesIO()
stream.__setstate__((b"", 0, {}))
print("bset empty dict", stream.getvalue(), stream.tell(), sorted(vars(stream).items()))

exception_text(
    "bset short tuple",
    lambda: io.BytesIO().__setstate__((b"x", 0)),
)
exception_text("bset not tuple", lambda: io.BytesIO().__setstate__(None))
exception_text(
    "bset bad data str",
    lambda: io.BytesIO().__setstate__(("x", 0, None)),
)
exception_text(
    "bset bad data int",
    lambda: io.BytesIO().__setstate__((1, 0, None)),
)
exception_text(
    "bset bad pos",
    lambda: io.BytesIO().__setstate__((b"x", "0", None)),
)
exception_text(
    "bset negative pos",
    lambda: io.BytesIO().__setstate__((b"x", -1, None)),
)
exception_text(
    "bset bad attrs list",
    lambda: io.BytesIO().__setstate__((b"x", 0, [])),
)
exception_text(
    "bset bad attrs str",
    lambda: io.BytesIO().__setstate__((b"x", 0, "bad")),
)

closed = io.BytesIO(b"abc")
closed.close()
exception_text("bstate closed getstate", closed.__getstate__)
exception_text(
    "bstate closed setstate",
    lambda: closed.__setstate__((b"x", 0, None)),
)

orig = io.BytesIO(b"abc")
orig.seek(2)
orig.tag = "C"
orig.items = ["a"]
shallow = copy.copy(orig)
deep = copy.deepcopy(orig)
print(
    "bcopy shallow",
    type(shallow).__name__,
    shallow.getvalue(),
    shallow.tell(),
    shallow.tag,
    shallow.items is orig.items,
)
print(
    "bcopy deep",
    type(deep).__name__,
    deep.getvalue(),
    deep.tell(),
    deep.tag,
    deep.items is orig.items,
)
shallow.items.append("b")
deep.items.append("d")
print("bcopy attrs", orig.items, shallow.items, deep.items)

for proto in (2, 5):
    orig = io.BytesIO(b"abc")
    orig.seek(1)
    orig.tag = "P"
    orig.items = ["i"]
    restored = pickle.loads(pickle.dumps(orig, protocol=proto))
    print(
        "bpickle",
        proto,
        type(restored).__name__,
        restored.getvalue(),
        restored.tell(),
        restored.tag,
        restored.items,
        restored.items is orig.items,
    )

# --- StringIO basics --------------------------------------------------------
print("=== StringIO basics")
stream = io.StringIO()
print("swrite", stream.write("hello"), stream.tell(), stream.getvalue())
print("swrite more", stream.write(" world"), stream.tell(), stream.getvalue())
stream.seek(0)
print(
    "sread",
    repr(stream.read(2)),
    stream.tell(),
    repr(stream.read(2)),
    stream.tell(),
    repr(stream.read(3)),
    stream.tell(),
    repr(stream.read()),
    stream.tell(),
)
for size in (0, 2, 100):
    stream = io.StringIO("abcdef")
    print("sread size", size, repr(stream.read(size)), stream.tell())
for size in (None, -1, -5):
    stream = io.StringIO("abcdef")
    print("sread negative", size, repr(stream.read(size)), stream.tell())
exception_type("sread str", lambda: io.StringIO("abc").read("x"))
exception_type("swrite bytes", lambda: io.StringIO().write(b"abc"))
exception_type("swrite None", lambda: io.StringIO().write(None))
exception_type("sinit int", lambda: io.StringIO(1))
exception_type("sinit bytes", lambda: io.StringIO(b"abc"))
print("sinit None", repr(io.StringIO(None).getvalue()))

stream = io.StringIO("a\nbc\n")
print(
    "sreadline seq",
    repr(stream.readline()),
    stream.tell(),
    repr(stream.readline()),
    stream.tell(),
    repr(stream.readline()),
    stream.tell(),
    repr(stream.readline()),
    stream.tell(),
)
for hint in (0, 1, 2, 3, 10):
    stream = io.StringIO("abc\ndef")
    print("sreadline hint", hint, repr(stream.readline(hint)), stream.tell())
for hint in (-1, 0, 2, 3, 5, 100):
    stream = io.StringIO("a\nbb\nccc\ndddd")
    print("sreadlines", hint, stream.readlines(hint), stream.tell())
print("sreadlines None", io.StringIO("a\nbb").readlines(None))

stream = io.StringIO("a\nb\nc")
print("siter", [line for line in stream], stream.tell())
stream = io.StringIO("a\nb")
iterator = iter(stream)
print("snext", repr(next(iterator)), repr(next(iterator)))
exception_type("snext stop", lambda: next(iterator))
print("snext rest", list(iterator))

stream = io.StringIO("abc")
with stream as entered:
    print("sctx", entered is stream, stream.closed, repr(stream.read()))
print("sctx exit", stream.closed)
stream = io.StringIO("abc")
print("sclose", stream.close(), stream.closed, stream.close(), stream.closed)
stream = io.StringIO("abc")
print("sflush", stream.flush(), repr(stream.getvalue()))
stream.close()
print("sflush closed", stream.flush(), stream.closed)

closed = io.StringIO("abc")
closed.close()
exception_type("sclosed write", lambda: closed.write("x"))
exception_type("sclosed read", lambda: closed.read())
exception_type("sclosed readline", lambda: closed.readline())
exception_type("sclosed readlines", lambda: closed.readlines())
exception_type("sclosed getvalue", lambda: closed.getvalue())
exception_type("sclosed truncate", lambda: closed.truncate())
exception_type("sclosed seek", lambda: closed.seek(0))
exception_type("sclosed tell", lambda: closed.tell())
exception_type("sclosed readable", lambda: closed.readable())
exception_type("sclosed writable", lambda: closed.writable())
exception_type("sclosed seekable", lambda: closed.seekable())

stream = io.StringIO("abcdef")
stream.seek(4)
print("strunc None", stream.truncate(None), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef")
stream.seek(4)
print("strunc default", stream.truncate(), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef")
stream.seek(2)
print(
    "strunc shrink",
    stream.truncate(4),
    repr(stream.getvalue()),
    stream.tell(),
    stream.truncate(2),
    repr(stream.getvalue()),
    stream.tell(),
)
print("strunc noop", stream.truncate(10), repr(stream.getvalue()), stream.tell())
print("strunc write", stream.write("Z"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef")
stream.seek(1)
print("strunc zero", stream.truncate(0), repr(stream.getvalue()), stream.tell())
print("strunc pad write", stream.write("Q"), repr(stream.getvalue()), stream.tell())
exception_text("strunc negative", lambda: io.StringIO("abc").truncate(-1))
exception_text("strunc str", lambda: io.StringIO("abc").truncate("x"))
exception_text("strunc huge", lambda: io.StringIO("abc").truncate(10**30))

stream = io.StringIO("héllo\nwörld")
print(
    "suni positions",
    stream.tell(),
    repr(stream.read(2)),
    stream.tell(),
    repr(stream.read(1)),
    stream.tell(),
    repr(stream.readline()),
    stream.tell(),
    repr(stream.read()),
    stream.tell(),
)
stream = io.StringIO("héllo")
stream.seek(1)
print("suni overwrite", stream.write("XY"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("héllo")
stream.seek(5)
print("suni append", stream.write("é"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("héllo wörld")
stream.seek(2)
print(
    "suni slices",
    repr(stream.read(3)),
    stream.tell(),
    repr(stream.getvalue()[1:4]),
    repr(stream.getvalue()[-3:]),
)

stream = io.StringIO("abcdef")
stream.seek(2)
print("soverwrite", stream.write("XY"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abc")
stream.seek(6)
print("sgap read", repr(stream.read()), stream.tell())
print("sgap write", stream.write("Z"), repr(stream.getvalue()), stream.tell())

stream = io.StringIO("abcdef")
stream.seek(2)
print(
    "sseek relative zero",
    stream.seek(0, 1),
    stream.tell(),
    stream.seek(0, 2),
    stream.tell(),
    stream.seek(1, 0),
    stream.tell(),
)
stream = io.StringIO("abcdef")
exception_type("sseek bad whence", lambda: stream.seek(0, 3))
exception_type("sseek negative", lambda: stream.seek(-1))
exception_text("sseek str", lambda: stream.seek("x"))
exception_text("sseek float", lambda: stream.seek(1.5))

# --- StringIO newline translation and tracking ------------------------------
print("=== StringIO newline translation")
for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO(newline=newline)
    print(
        "snl empty",
        repr(newline),
        repr(stream.getvalue()),
        stream.tell(),
        repr(stream.newlines),
    )

exception_text("snl bad value", lambda: io.StringIO("", newline="x"))
exception_text("snl bad long", lambda: io.StringIO("", newline="ab"))
exception_text("snl bad int", lambda: io.StringIO("", newline=1))
exception_text("snl bad bytes", lambda: io.StringIO("", newline=b"\n"))

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("a\nb\rc\r\nd", newline=newline)
    print(
        "snl init",
        repr(newline),
        repr(stream.getvalue()),
        stream.tell(),
        repr(stream.newlines),
    )

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO(newline=newline)
    before = stream.newlines
    written = stream.write("a\nb\rc\r\nd")
    print(
        "snl write",
        repr(newline),
        repr(before),
        written,
        stream.tell(),
        repr(stream.getvalue()),
        repr(stream.newlines),
    )

for newline in (None, ""):
    for text in ("\n", "\r", "\r\n", "\n\r", "\r\r\n", "\n\r\n"):
        stream = io.StringIO(newline=newline)
        written = stream.write(text)
        print(
            "snl track",
            repr(newline),
            repr(text),
            written,
            stream.tell(),
            repr(stream.getvalue()),
            repr(stream.newlines),
        )

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO(newline=newline)
    before = stream.newlines
    written = stream.write("a\nb\rc\r\nd")
    after_write = stream.newlines
    stream.seek(0)
    read_back = stream.read()
    print(
        "snl phases",
        repr(newline),
        repr(before),
        written,
        repr(after_write),
        repr(read_back),
        stream.tell(),
        repr(stream.newlines),
    )

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("a\nb\rc\r\nd", newline=newline)
    stream.seek(0)
    print(
        "snl read partial",
        repr(newline),
        repr(stream.read(2)),
        stream.tell(),
        repr(stream.read(1)),
        stream.tell(),
    )

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("a\nb\rc\r\nd", newline=newline)
    lines = []
    while True:
        line = stream.readline()
        if not line:
            break
        lines.append(line)
    print(
        "snl split",
        repr(newline),
        lines,
        stream.tell(),
        repr(stream.newlines),
    )
    stream.seek(0)
    print(
        "snl readlines",
        repr(newline),
        stream.readlines(),
        stream.tell(),
    )

for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("xxxx", newline=newline)
    stream.seek(1)
    written = stream.write("a\r\nb")
    print(
        "snl mid write",
        repr(newline),
        written,
        stream.tell(),
        repr(stream.getvalue()),
        repr(stream.newlines),
    )

# --- StringIO state, state errors, copy, deepcopy, pickle --------------------
print("=== StringIO state")
for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("a\nb", newline=newline)
    stream.seek(1)
    print("sstate newline field", repr(newline), string_state(stream))

stream = io.StringIO()
print("sstate empty", string_state(stream))
stream = io.StringIO("abc", newline="")
print("sstate data", string_state(stream))
stream = io.StringIO("abc")
stream.seek(2)
print("sstate pos", string_state(stream))

stream = io.StringIO("abc")
stream.seek(1)
stream.write("Z")
stream.read(1)
stream.truncate()
stream.flush()
print("sstate no hidden", sorted(vars(stream).items()))

stream = io.StringIO()
print("sset return", stream.__setstate__(("xyz", "\n", 2, None)))
print(
    "sset text",
    repr(stream.getvalue()),
    stream.tell(),
    repr(stream.newlines),
    string_state(stream),
)
stream = io.StringIO()
stream.__setstate__(("abc", None, 1, {"tag": "S", "n": 3}))
print(
    "sset dict",
    repr(stream.getvalue()),
    stream.tell(),
    repr(stream.newlines),
    stream.tag,
    stream.n,
    string_state(stream),
)
stream = io.StringIO()
stream.__setstate__((None, "\n", 0, None))
print("sset None value", repr(stream.getvalue()), stream.tell())
stream = io.StringIO()
stream.__setstate__(("ab", "\n", 10, None))
print(
    "sset pos beyond",
    repr(stream.getvalue()),
    stream.tell(),
    repr(stream.read()),
    stream.tell(),
)

stream = io.StringIO()
stream.__setstate__(("a\rb\nc\r\nd", None, 3, None))
print(
    "sset verbatim none",
    repr(stream.getvalue()),
    stream.tell(),
    repr(stream.newlines),
)
stream.seek(0)
print(
    "sset verbatim read",
    repr(stream.read(2)),
    repr(stream.readline()),
    repr(stream.readline()),
    repr(stream.readline()),
    repr(stream.read()),
    stream.tell(),
)
for newline in ("", "\n", "\r", "\r\n"):
    stream = io.StringIO()
    stream.__setstate__(("x\ny\rz\r\nw", newline, 2, None))
    print(
        "sset verbatim",
        repr(newline),
        repr(stream.getvalue()),
        stream.tell(),
        repr(stream.newlines),
    )
for newline in (None, ""):
    stream = io.StringIO()
    stream.__setstate__(("a\rb\nc\r\nd", newline, 1, None))
    print(
        "sset scan",
        repr(newline),
        repr(stream.getvalue()),
        stream.tell(),
        repr(stream.newlines),
    )

exception_text(
    "sset short tuple",
    lambda: io.StringIO().__setstate__(("abc", "\n", 0)),
)
exception_text("sset not tuple", lambda: io.StringIO().__setstate__(None))
exception_text(
    "sset bad value bytes",
    lambda: io.StringIO().__setstate__((b"abc", "\n", 0, None)),
)
exception_text(
    "sset bad value int",
    lambda: io.StringIO().__setstate__((1, "\n", 0, None)),
)
exception_text(
    "sset negative pos",
    lambda: io.StringIO().__setstate__(("abc", "\n", -1, None)),
)
exception_text(
    "sset bad pos",
    lambda: io.StringIO().__setstate__(("abc", "\n", "0", None)),
)
exception_text(
    "sset bad newline value",
    lambda: io.StringIO().__setstate__(("abc", "bad", 0, None)),
)
exception_text(
    "sset bad newline type",
    lambda: io.StringIO().__setstate__(("abc", 1, 0, None)),
)
exception_text(
    "sset bad attrs list",
    lambda: io.StringIO().__setstate__(("abc", "\n", 0, [])),
)
exception_text(
    "sset bad attrs str",
    lambda: io.StringIO().__setstate__(("abc", "\n", 0, "bad")),
)

closed = io.StringIO("abc")
closed.close()
exception_type("sstate closed getstate", closed.__getstate__)
exception_type(
    "sstate closed setstate",
    lambda: closed.__setstate__(("a", "\n", 0, None)),
)

orig = io.StringIO("a\nb", newline=None)
orig.seek(1)
orig.tag = "C"
orig.items = ["a"]
shallow = copy.copy(orig)
deep = copy.deepcopy(orig)
print(
    "scopy shallow",
    type(shallow).__name__,
    repr(shallow.getvalue()),
    shallow.tell(),
    repr(shallow.newlines),
    shallow.tag,
    shallow.items is orig.items,
)
print(
    "scopy deep",
    type(deep).__name__,
    repr(deep.getvalue()),
    deep.tell(),
    repr(deep.newlines),
    deep.tag,
    deep.items is orig.items,
)
shallow.items.append("b")
deep.items.append("d")
print("scopy attrs", orig.items, shallow.items, deep.items)

for proto in (2, 5):
    orig = io.StringIO("a\nb", newline=None)
    orig.seek(1)
    orig.tag = "P"
    orig.items = ["i"]
    restored = pickle.loads(pickle.dumps(orig, protocol=proto))
    print(
        "spickle",
        proto,
        type(restored).__name__,
        repr(restored.getvalue()),
        restored.tell(),
        repr(restored.newlines),
        restored.tag,
        restored.items,
    )
    orig_crlf = io.StringIO("x\ny", newline="\r\n")
    orig_crlf.seek(1)
    orig_crlf.tag = "Q"
    orig_crlf.items = ["j"]
    restored_crlf = pickle.loads(pickle.dumps(orig_crlf, protocol=proto))
    print(
        "spickle crlf",
        proto,
        type(restored_crlf).__name__,
        repr(restored_crlf.getvalue()),
        restored_crlf.tell(),
        repr(restored_crlf.newlines),
        restored_crlf.tag,
        restored_crlf.items,
    )

# --- Subclassing BytesIO and StringIO ---------------------------------------
print("=== subclassing")
plain_b = PlainBytes(b"abc")
plain_b.extra = "E"
print(
    "sub plain bytes",
    isinstance(plain_b, io.BytesIO),
    type(plain_b).__name__,
    plain_b.getvalue(),
    plain_b.tell(),
    plain_b.extra,
)
print(
    "sub plain bytes write",
    plain_b.write(b"Z"),
    plain_b.getvalue(),
    plain_b.tell(),
)

plain_t = PlainText("a\rb", newline=None)
plain_t.extra = "E"
print(
    "sub plain text",
    isinstance(plain_t, io.StringIO),
    type(plain_t).__name__,
    repr(plain_t.getvalue()),
    plain_t.tell(),
    repr(plain_t.newlines),
    plain_t.extra,
)
print(
    "sub plain text write",
    plain_t.write("c\nd"),
    repr(plain_t.getvalue()),
    plain_t.tell(),
    repr(plain_t.newlines),
)

custom_b = CustomBytes(b"ab", tag="B")
print(
    "sub custom bytes init",
    isinstance(custom_b, io.BytesIO),
    type(custom_b).__name__,
    custom_b.tag,
    custom_b.writes,
    custom_b.getvalue(),
    custom_b.tell(),
)
print(
    "sub custom bytes write",
    custom_b.write(b"cd"),
    custom_b.writes,
    custom_b.getvalue(),
    custom_b.tell(),
)
custom_b.seek(0)
print(
    "sub custom bytes inherited",
    custom_b.read(1),
    custom_b.tell(),
    custom_b.readline(),
    custom_b.tell(),
)

custom_t = CustomText("a\rb", newline=None, tag="T")
print(
    "sub custom text init",
    isinstance(custom_t, io.StringIO),
    type(custom_t).__name__,
    custom_t.tag,
    custom_t.writes,
    repr(custom_t.getvalue()),
    custom_t.tell(),
    repr(custom_t.newlines),
)
print(
    "sub custom text write",
    custom_t.write("c\nd"),
    custom_t.writes,
    repr(custom_t.getvalue()),
    custom_t.tell(),
    repr(custom_t.newlines),
)
custom_t.seek(0)
print(
    "sub custom text inherited",
    repr(custom_t.read(1)),
    custom_t.tell(),
    repr(custom_t.readline()),
    custom_t.tell(),
)

for label, orig in (
    ("plain", PlainBytes(b"mn")),
    ("custom", CustomBytes(b"mn", tag="CB")),
):
    orig.seek(1)
    orig.extra = ["e"]
    shallow = copy.copy(orig)
    deep = copy.deepcopy(orig)
    print(
        "sub bcopy",
        label,
        type(shallow).__name__,
        isinstance(shallow, io.BytesIO),
        shallow.getvalue(),
        shallow.tell(),
        shallow.extra is orig.extra,
        getattr(shallow, "tag", None),
        getattr(shallow, "writes", None),
    )
    print(
        "sub bdeep",
        label,
        type(deep).__name__,
        deep.getvalue(),
        deep.tell(),
        deep.extra is orig.extra,
        getattr(deep, "tag", None),
        getattr(deep, "writes", None),
    )
    for proto in (2, 5):
        restored = pickle.loads(pickle.dumps(orig, protocol=proto))
        print(
            "sub bpickle",
            label,
            proto,
            type(restored).__name__,
            isinstance(restored, io.BytesIO),
            restored.getvalue(),
            restored.tell(),
            restored.extra,
            getattr(restored, "tag", None),
            getattr(restored, "writes", None),
        )

for label, orig in (
    ("plain", PlainText("a\nb", newline=None)),
    ("custom", CustomText("a\nb", newline=None, tag="CT")),
):
    orig.seek(1)
    orig.extra = ["e"]
    shallow = copy.copy(orig)
    deep = copy.deepcopy(orig)
    print(
        "sub tcopy",
        label,
        type(shallow).__name__,
        isinstance(shallow, io.StringIO),
        repr(shallow.getvalue()),
        shallow.tell(),
        repr(shallow.newlines),
        shallow.extra is orig.extra,
        getattr(shallow, "tag", None),
        getattr(shallow, "writes", None),
    )
    print(
        "sub tdeep",
        label,
        type(deep).__name__,
        repr(deep.getvalue()),
        deep.tell(),
        repr(deep.newlines),
        deep.extra is orig.extra,
        getattr(deep, "tag", None),
        getattr(deep, "writes", None),
    )
    for proto in (2, 5):
        restored = pickle.loads(pickle.dumps(orig, protocol=proto))
        print(
            "sub tpickle",
            label,
            proto,
            type(restored).__name__,
            isinstance(restored, io.StringIO),
            repr(restored.getvalue()),
            restored.tell(),
            repr(restored.newlines),
            restored.extra,
            getattr(restored, "tag", None),
            getattr(restored, "writes", None),
        )

# --- GC churn with live streams and a live export ---------------------------
print("=== GC churn")
if hasattr(gc, "collect"):
    gc.collect()

live_b = io.BytesIO(b"live-bytes")
live_b.seek(2)
live_t = io.StringIO("live-text\n", newline=None)
live_t.seek(3)
live_view = live_b.getbuffer()

for step in range(100):
    temps = []
    for j in range(4):
        temp_b = io.BytesIO(b"x" * (j + 1))
        temp_b.seek(j)
        temp_b.write(b"y")
        temp_t = io.StringIO("line\n" * (j + 1), newline=None)
        temp_t.write("tail")
        temps.append((temp_b, temp_t, [j, "s", b"b" * (j + 1)], "tmp" * (j + 1)))
    dropped_b = io.BytesIO(b"abc")
    drop_export(dropped_b)
    del dropped_b, temp_b, temp_t, temps

if hasattr(gc, "collect"):
    gc.collect()

exception_text("gc live export write", lambda: live_b.write(b"?"))
exception_text("gc live export close", lambda: live_b.close())
print(
    "gc live bytes",
    live_b.getvalue(),
    live_b.tell(),
    bytes(live_view),
    live_b.read(1),
    live_b.tell(),
)
print(
    "gc live text",
    repr(live_t.getvalue()),
    live_t.tell(),
    repr(live_t.newlines),
    repr(live_t.read(2)),
    live_t.tell(),
)

live_view.release()
print(
    "gc release write",
    live_b.write(b"!"),
    live_b.getvalue(),
    live_b.tell(),
)

released_b = io.BytesIO(b"abc")
drop_export(released_b)
if hasattr(gc, "collect"):
    gc.collect()
print(
    "gc drop release",
    released_b.write(b"Z"),
    released_b.getvalue(),
    released_b.tell(),
)
released_b.close()
print("gc drop close", released_b.closed)

"""Differential method surface for native calls on ``io.BytesIO``,
``io.StringIO``, list, dict, str, bytes and bytearray, including errors and
basic subclasses, compared against CPython 3.14.9.

Every call that may raise is wrapped by ``expect`` (deterministic exception
type) or guarded explicitly, so the program exits 0 under CPython.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# io.py, gc.py, copy.py and friends are test scripts; drop it so the real stdlib
# modules are imported below.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import io


def expect(label, fn):
    try:
        value = fn()
    except Exception as exc:
        print("error", label, type(exc).__name__)
    else:
        print("ok", label, repr(value))


def dyn(value):
    return value


def dyn_call(fn, *args, **kwargs):
    return fn(*args, **kwargs)


def dyn_method(obj, name, *args, **kwargs):
    return getattr(obj, name)(*args, **kwargs)


# ===================================================================== BytesIO
print("=== BytesIO constructors")
stream = io.BytesIO()
print("binit default", stream.getvalue(), stream.tell(), stream.closed, stream.readable(), stream.writable(), stream.seekable(), stream.__iter__() is stream)
print("binit bytes", io.BytesIO(b"abc").getvalue())
print("binit bytearray", io.BytesIO(bytearray(b"xy")).getvalue())
print("binit memoryview", io.BytesIO(memoryview(b"mn")).getvalue())
print("binit None", io.BytesIO(None).getvalue())
expect("binit str", lambda: io.BytesIO("abc"))
expect("binit int", lambda: io.BytesIO(1))
expect("binit list", lambda: io.BytesIO([1]))

print("=== BytesIO write/read/readinto/readline/readlines/getvalue")
stream = io.BytesIO()
print("bwrite bytes", stream.write(b"abc"), stream.tell(), stream.getvalue())
print("bwrite bytearray", stream.write(bytearray(b"de")), stream.tell(), stream.getvalue())
print("bwrite memoryview", stream.write(memoryview(b"fg")), stream.tell(), stream.getvalue())
expect("bwrite str", lambda: io.BytesIO().write("abc"))
expect("bwrite None", lambda: io.BytesIO().write(None))
expect("bwrite int", lambda: io.BytesIO().write(1))
expect("bwrite list", lambda: io.BytesIO().write([1]))
stream = io.BytesIO(b"abcdef"); stream.seek(3)
print("bwrite overwrite", stream.write(b"XY"), stream.tell(), stream.getvalue())
stream = io.BytesIO(b"abc"); stream.seek(5)
print("bwrite gap", stream.write(b"Z"), stream.tell(), stream.getvalue())
stream = io.BytesIO(b"abc"); stream.seek(10)
print("bwrite empty gap", stream.write(b""), stream.tell(), stream.getvalue())

for size in (0, 2, 100):
    stream = io.BytesIO(b"abcdef")
    print("bread size", size, stream.read(size), stream.tell())
for size in (-1, -5, None):
    stream = io.BytesIO(b"abcdef")
    print("bread special", size, stream.read(size), stream.tell())
stream = io.BytesIO(b"abcdef")
print("bread default", stream.read(), stream.tell())
expect("bread str", lambda: io.BytesIO(b"abc").read("x"))
expect("bread float", lambda: io.BytesIO(b"abc").read(1.5))
for size in (0, 2, 100, -1, -5, None):
    stream = io.BytesIO(b"abcdef")
    print("bread1 size", size, stream.read1(size), stream.tell())
stream = io.BytesIO(b"abcdef")
print("bread1 default", stream.read1(), stream.tell())
expect("bread1 str", lambda: io.BytesIO(b"abc").read1("x"))

stream = io.BytesIO(b"abc"); target = bytearray(4)
print("breadinto bytearray", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b"ab"); target = bytearray(b"zzzz")
print("breadinto short", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b"abcdef"); target = memoryview(bytearray(4))
print("breadinto memoryview", stream.readinto(target), bytes(target), stream.tell())
stream = io.BytesIO(b""); target = bytearray(2)
print("breadinto eof", stream.readinto(target), bytes(target), stream.tell())
expect("breadinto str", lambda: io.BytesIO(b"abc").readinto("abc"))
expect("breadinto int", lambda: io.BytesIO(b"abc").readinto(5))

stream = io.BytesIO(b"a\nb\nc")
print("breadline default", stream.readline(), stream.readline(), stream.readline(), stream.readline(), stream.tell())
for limit in (0, 1, 2, 3, 4, 10):
    stream = io.BytesIO(b"abc\ndef")
    print("breadline limit", limit, stream.readline(limit), stream.tell())
expect("breadline str", lambda: io.BytesIO(b"abc").readline("x"))
for hint in (-1, 0, 2, 3, 5, 100, None):
    stream = io.BytesIO(b"a\nbb\nccc\ndddd")
    print("breadlines hint", hint, stream.readlines(hint), stream.tell())
stream = io.BytesIO(b"a\nbb")
print("breadlines default", stream.readlines(), stream.tell())
expect("breadlines str", lambda: io.BytesIO(b"abc").readlines("x"))

print("=== BytesIO getbuffer/export")
stream = io.BytesIO(b"abc"); view = stream.getbuffer()
print("bgetbuffer", bytes(view), len(view), view.readonly, stream.getvalue())
view[1] = ord("Z")
print("bgetbuffer mutate", stream.getvalue(), bytes(view))
view[1:3] = b"YZ"
print("bgetbuffer slice", stream.getvalue(), bytes(view))
expect("bexport write", lambda: stream.write(b"!"))
expect("bexport truncate", lambda: stream.truncate(1))
expect("bexport close", lambda: stream.close())
print("bexport state", stream.closed, stream.getvalue(), stream.tell(), bytes(view))
view.release()
expect("bwrite after release", lambda: stream.write(b"!"))
print("bwrite released state", stream.getvalue(), stream.tell())

print("=== BytesIO seek/tell/truncate/close/with/iter")
stream = io.BytesIO(b"abcdef")
print("bseek whence0", stream.seek(2), stream.tell())
print("bseek whence1", stream.seek(1, 1), stream.tell())
print("bseek whence2", stream.seek(-2, 2), stream.tell())
print("bseek past end", stream.seek(10), stream.tell(), stream.read(), stream.tell())
expect("bseek negative start", lambda: io.BytesIO(b"abc").seek(-1))
expect("bseek whence 3", lambda: io.BytesIO(b"abc").seek(0, 3))
expect("bseek str", lambda: io.BytesIO(b"abc").seek("x"))
expect("bseek float", lambda: io.BytesIO(b"abc").seek(1.5))

stream = io.BytesIO(b"abcdef"); stream.seek(4)
print("btruncate default", stream.truncate(), stream.getvalue(), stream.tell())
stream = io.BytesIO(b"abcdef"); stream.seek(2)
print("btruncate 4", stream.truncate(4), stream.getvalue(), stream.tell())
stream = io.BytesIO(b"abcdef"); stream.seek(2)
print("btruncate noop", stream.truncate(10), stream.getvalue(), stream.tell())
print("btruncate write", stream.write(b"Z"), stream.getvalue(), stream.tell())
stream = io.BytesIO(b"abcdef"); stream.seek(2)
print("btruncate zero", stream.truncate(0), stream.getvalue(), stream.tell())
print("btruncate zero write", stream.write(b"Q"), stream.getvalue(), stream.tell())
expect("btruncate negative", lambda: io.BytesIO(b"abc").truncate(-1))
expect("btruncate str", lambda: io.BytesIO(b"abc").truncate("x"))

stream = io.BytesIO(b"abc"); print("bflush", stream.flush(), stream.getvalue())
stream = io.BytesIO(b"abc")
with stream as entered:
    print("bwith", entered is stream, stream.closed, stream.read())
print("bwith exit", stream.closed)
stream = io.BytesIO(b"abc"); print("bclose", stream.close(), stream.closed, stream.close(), stream.closed)
stream = io.BytesIO(b"a\nb\nc")
print("biter list", list(stream), stream.tell())
stream = io.BytesIO(b"a\nb"); iterator = iter(stream)
print("biter next", iterator is stream, next(iterator), next(iterator), stream.tell())
expect("biter stop", lambda: next(iterator))
print("biter rest", list(iterator))
for line in io.BytesIO(b"x\ny"):
    print("biter for", line)

closed = io.BytesIO(b"abc"); closed.close(); print("bclosed state", closed.closed)
for label, fn in (
    ("read", lambda: closed.read()), ("read1", lambda: closed.read1()), ("readline", lambda: closed.readline()),
    ("readlines", lambda: closed.readlines()), ("write", lambda: closed.write(b"x")),
    ("readinto", lambda: closed.readinto(bytearray(2))), ("seek", lambda: closed.seek(0)),
    ("tell", lambda: closed.tell()), ("truncate", lambda: closed.truncate()), ("getvalue", lambda: closed.getvalue()),
    ("getbuffer", lambda: closed.getbuffer()), ("flush", lambda: closed.flush()), ("readable", lambda: closed.readable()),
    ("writable", lambda: closed.writable()), ("seekable", lambda: closed.seekable()), ("fileno", lambda: closed.fileno()),
    ("getstate", lambda: closed.__getstate__()), ("setstate", lambda: closed.__setstate__((b"a", 0, None))),
):
    expect("bclosed " + label, fn)

print("=== BytesIO state and subclasses")
stream = io.BytesIO(b"abc"); stream.seek(2); state = stream.__getstate__()
print("bstate", bytes(state[0]), state[1], state[2])
stream.meta = "M"; state = stream.__getstate__()
print("bstate attrs", bytes(state[0]), state[1], sorted(state[2].items()))
restored = io.BytesIO(b"round"); restored.seek(3); roundtrip = io.BytesIO()
print("broundtrip setstate", roundtrip.__setstate__(restored.__getstate__()))
print("broundtrip", roundtrip.getvalue(), roundtrip.tell(), roundtrip.closed)
target = io.BytesIO(); target.__setstate__((bytearray(b"mn"), 1, {"tag": "V"}))
print("bsetstate attrs", target.getvalue(), target.tell(), target.tag)
expect("bsetstate not tuple", lambda: io.BytesIO().__setstate__(None))
expect("bsetstate bad data", lambda: io.BytesIO().__setstate__(("abc", 0, None)))


class PlainBytes(io.BytesIO):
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


plain_b = PlainBytes(b"abc"); plain_b.extra = "E"; plain_b.seek(1)
print("bsub plain", type(plain_b).__name__, isinstance(plain_b, io.BytesIO), plain_b.tell(), plain_b.extra)
print("bsub plain read", plain_b.read(), plain_b.tell(), plain_b.getvalue())
print("bsub plain write", plain_b.write(b"XY"), plain_b.getvalue(), plain_b.tell())
custom_b = CustomBytes(b"ab", tag="B")
print("bsub custom init", type(custom_b).__name__, isinstance(custom_b, io.BytesIO), custom_b.tag, custom_b.writes, custom_b.getvalue(), custom_b.tell())
print("bsub custom write", custom_b.write(b"xy"), custom_b.tell(), custom_b.writes, custom_b.getvalue())
custom_b.seek(0)
print("bsub custom read", custom_b.read(), custom_b.tell(), custom_b.getvalue())

# ===================================================================== StringIO
print("=== StringIO basics")
stream = io.StringIO()
print("sinit default", repr(stream.getvalue()), stream.tell(), stream.closed, stream.readable(), stream.writable(), stream.seekable(), stream.__iter__() is stream)
print("sinit text", repr(io.StringIO("abc").getvalue()), "sinit None", repr(io.StringIO(None).getvalue()))
expect("sinit int", lambda: io.StringIO(1))
expect("sinit bytes", lambda: io.StringIO(b"abc"))
stream = io.StringIO()
print("swrite", stream.write("hello"), stream.tell(), repr(stream.getvalue()))
print("swrite more", stream.write(" world"), stream.tell(), repr(stream.getvalue()))
stream.seek(0); print("swrite readback", repr(stream.read()), stream.tell())
expect("swrite bytes", lambda: io.StringIO().write(b"abc"))
expect("swrite None", lambda: io.StringIO().write(None))
expect("swrite int", lambda: io.StringIO().write(1))
stream = io.StringIO("héllo"); stream.seek(1)
print("sunicode overwrite", stream.write("XY"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("héllo"); stream.seek(5)
print("sunicode append", stream.write("é"), repr(stream.getvalue()), stream.tell())

for size in (0, 2, 100, -1, -5, None):
    stream = io.StringIO("abcdef")
    print("sread size", size, repr(stream.read(size)), stream.tell())
expect("sread str", lambda: io.StringIO("abc").read("x"))
expect("sread float", lambda: io.StringIO("abc").read(1.5))
stream = io.StringIO("a\nbc\n")
print("sreadline default", repr(stream.readline()), repr(stream.readline()), repr(stream.readline()), stream.tell())
for hint in (0, 1, 2, 3, 10, None):
    stream = io.StringIO("abc\ndef")
    print("sreadline hint", hint, repr(stream.readline(hint)), stream.tell())
expect("sreadline str", lambda: io.StringIO("abc").readline("x"))
for hint in (-1, 0, 2, 3, 5, 100, None):
    stream = io.StringIO("a\nbb\nccc\ndddd")
    print("sreadlines hint", hint, stream.readlines(hint), stream.tell())
expect("sreadlines str", lambda: io.StringIO("abc").readlines("x"))

stream = io.StringIO("abcdef"); stream.seek(4)
print("struncate default", stream.truncate(), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef"); stream.seek(4)
print("struncate None", stream.truncate(None), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef"); stream.seek(2)
print("struncate 4", stream.truncate(4), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef"); stream.seek(2)
print("struncate noop", stream.truncate(10), repr(stream.getvalue()), stream.tell())
print("struncate noop write", stream.write("Z"), repr(stream.getvalue()), stream.tell())
stream = io.StringIO("abcdef"); stream.seek(1)
print("struncate zero", stream.truncate(0), repr(stream.getvalue()), stream.tell())
print("struncate zero write", stream.write("Q"), repr(stream.getvalue()), stream.tell())
expect("struncate negative", lambda: io.StringIO("abc").truncate(-1))
expect("struncate str", lambda: io.StringIO("abc").truncate("x"))
expect("struncate huge", lambda: io.StringIO("abc").truncate(10**30))

stream = io.StringIO("abcdef")
print("sseek whence0", stream.seek(2, 0), stream.tell(), repr(stream.read()))
stream = io.StringIO("abcdef"); print("sseek reset", stream.seek(0, 0), stream.tell())
stream = io.StringIO("abcdef"); print("sseek whence2 zero", stream.seek(0, 2), stream.tell())
expect("sseek whence1 nonzero", lambda: io.StringIO("abcdef").seek(1, 1))
expect("sseek whence2 nonzero", lambda: io.StringIO("abcdef").seek(1, 2))
expect("sseek negative start", lambda: io.StringIO("abc").seek(-1))
expect("sseek whence 3", lambda: io.StringIO("abc").seek(0, 3))
expect("sseek str", lambda: io.StringIO("abc").seek("x"))
expect("sseek float", lambda: io.StringIO("abc").seek(1.5))

stream = io.StringIO("abc"); print("sflush", stream.flush(), repr(stream.getvalue()))
stream = io.StringIO("abc")
with stream as entered:
    print("swith", entered is stream, stream.closed, repr(stream.read()))
print("swith exit", stream.closed)
stream = io.StringIO("abc"); print("sclose", stream.close(), stream.closed, stream.close(), stream.closed)
stream = io.StringIO("a\nb\nc"); print("siter list", list(stream), stream.tell())
stream = io.StringIO("a\nb"); iterator = iter(stream)
print("siter next", iterator is stream, repr(next(iterator)), repr(next(iterator)), stream.tell())
expect("siter stop", lambda: next(iterator))
print("siter rest", list(iterator))
for line in io.StringIO("x\ny"):
    print("siter for", repr(line))

closed = io.StringIO("abc"); closed.close(); print("sclosed state", closed.closed, closed.flush(), closed.closed)
for label, fn in (
    ("read", lambda: closed.read()), ("readline", lambda: closed.readline()), ("readlines", lambda: closed.readlines()),
    ("write", lambda: closed.write("x")), ("seek", lambda: closed.seek(0)), ("tell", lambda: closed.tell()),
    ("truncate", lambda: closed.truncate()), ("getvalue", lambda: closed.getvalue()), ("readable", lambda: closed.readable()),
    ("writable", lambda: closed.writable()), ("seekable", lambda: closed.seekable()), ("fileno", lambda: closed.fileno()),
    ("getstate", lambda: closed.__getstate__()), ("setstate", lambda: closed.__setstate__(("a", "\n", 0, None))),
):
    expect("sclosed " + label, fn)
expect("sfileno open", lambda: io.StringIO("abc").fileno())

print("=== StringIO newlines")
for newline in (None, "", "\n", "\r", "\r\n"):
    stream = io.StringIO("a\nb\rc\r\nd", newline=newline)
    print("snl init", repr(newline), repr(stream.getvalue()), repr(stream.newlines), stream.tell())
    stream = io.StringIO(newline=newline)
    written = stream.write("a\nb\rc\r\n")
    print("snl write", repr(newline), written, repr(stream.getvalue()), repr(stream.newlines), stream.tell())
    stream.seek(0)
    print("snl readback", repr(newline), repr(stream.read()), repr(stream.newlines), stream.tell())
    stream = io.StringIO("a\nb\rc\r\nd", newline=newline); lines = []
    while True:
        line = stream.readline()
        if not line:
            break
        lines.append(line)
    print("snl readline loop", repr(newline), lines, repr(stream.newlines), stream.tell())
    stream = io.StringIO("L1\nL2\r\nL3\rL4", newline=newline)
    print("snl lines", repr(newline), stream.readlines(), repr(stream.newlines))
expect("snl illegal x", lambda: io.StringIO("", newline="x"))
expect("snl illegal long", lambda: io.StringIO("", newline="ab"))
expect("snl illegal int", lambda: io.StringIO("", newline=1))
expect("snl illegal bytes", lambda: io.StringIO("", newline=b"\n"))

print("=== StringIO state and subclasses")
stream = io.StringIO("a\nb", newline=None); stream.seek(1); state = stream.__getstate__()
print("sstate", repr(state[0]), repr(state[1]), state[2], state[3])
stream.tag = "S"; state = stream.__getstate__()
print("sstate attrs", repr(state[0]), repr(state[1]), state[2], sorted(state[3].items()))
restored = io.StringIO("a\nb", newline=None); restored.seek(1); roundtrip = io.StringIO()
print("sroundtrip setstate", roundtrip.__setstate__(restored.__getstate__()))
print("sroundtrip", repr(roundtrip.getvalue()), repr(roundtrip.newlines), roundtrip.tell(), roundtrip.closed)
target = io.StringIO(); target.__setstate__(("ab", "\n", 1, {"tag": "V"}))
print("ssetstate attrs", repr(target.getvalue()), repr(target.newlines), target.tell(), target.tag)
expect("ssetstate not tuple", lambda: io.StringIO().__setstate__(None))
expect("ssetstate bad value", lambda: io.StringIO().__setstate__((1, "\n", 0, None)))
expect("ssetstate illegal nl", lambda: io.StringIO().__setstate__(("abc", "x", 0, None)))


class PlainText(io.StringIO):
    pass


class CustomText(io.StringIO):
    def __init__(self, initial="", newline="\n", tag="default"):
        super().__init__(initial, newline=newline)
        self.tag = tag
        self.writes = 0

    def write(self, data):
        self.writes += 1
        return super().write(data)

    def getvalue(self):
        return "<" + super().getvalue() + ">"


plain_t = PlainText("a\rb", newline=None); plain_t.extra = "E"; plain_t.seek(1)
print("ssub plain", type(plain_t).__name__, isinstance(plain_t, io.StringIO), repr(plain_t.getvalue()), repr(plain_t.newlines), plain_t.tell(), plain_t.extra)
print("ssub plain read", repr(plain_t.read()), plain_t.tell(), repr(plain_t.getvalue()))
print("ssub plain write", plain_t.write("Z"), repr(plain_t.getvalue()), plain_t.tell())
custom_t = CustomText("a\rb", newline=None, tag="T")
print("ssub custom init", type(custom_t).__name__, isinstance(custom_t, io.StringIO), custom_t.tag, custom_t.writes, repr(custom_t.getvalue()), custom_t.tell())
print("ssub custom write", custom_t.write("xy\n"), custom_t.tell(), custom_t.writes, repr(custom_t.getvalue()))
custom_t.seek(0)
print("ssub custom read", repr(custom_t.read()), custom_t.tell(), repr(custom_t.getvalue()), repr(custom_t.newlines))

# ===================================================================== list
print("=== list")
items = []
print("list append", items.append(1), items)
print("list append more", items.append(2), items)
print("list extend list", items.extend([3, 4]), items)
print("list extend tuple", items.extend((5,)), items)
items = [1, 2, 3]
print("list insert mid", items.insert(1, 9), items)
print("list insert neg", items.insert(-1, 8), items)
print("list insert high", items.insert(100, 7), items)
items = [10, 20, 30, 20]
print("list pop", items.pop(), items)
print("list pop index", items.pop(0), items)
print("list remove", items.remove(20), items)
print("list count", items.count(30), items.index(30))
print("list index bounds", [1, 2, 1, 2, 1].index(1), [1, 2, 1, 2, 1].index(1, 1), [1, 2, 1, 2, 1].index(1, 1, 4), [1, 2, 1, 2, 1].index(2, -3))
items = [3, 1, 2]
print("list reverse", items.reverse(), items)
print("list sort", items.sort(), items)
words = ["bb", "a", "ccc"]; words.sort(key=len); print("list sort key len", words)
copy = items.copy()
print("list copy", copy, copy is items, copy == items)
print("list clear", items.clear(), items, len(items))
x = [1, 2, 3]
print("list dunders", len(x), x.__len__(), 2 in x, x.__contains__(2), 4 not in x, x[0], x[-1], x[1:], x[1:3], list(iter(x)))
iterator = iter([7, 8])
print("list iter", iterator is iter(iterator), next(iterator), next(iterator))
expect("list iter stop", lambda: next(iterator))
y = [1, 2, 3]; y.__setitem__(0, 10); print("list setitem", y)
y[1:3] = [20, 30, 40]; print("list setslice", y, "getslice", y[1:4])
del y[0]; print("list delitem", y)
y.__delitem__(slice(0, 2)); print("list delslice", y)
a = [1, 2]
print("list add", a + [3], a, "mul", a * 3, a * 0, a * -1)
alias = a; a += [3]; print("list iadd", alias, a, alias is a)
a = [1, 2]; alias = a; a *= 2; print("list imul", alias, a, alias is a, a * -2)
expect("list append0", lambda: dyn_method([], "append"))
expect("list append2", lambda: dyn_method([], "append", 1, 2))
expect("list extend0", lambda: dyn_method([], "extend"))
expect("list extend int", lambda: dyn_method([], "extend", 1))
expect("list insert1", lambda: dyn_method([], "insert", 1))
expect("list insert str index", lambda: dyn_method([1], "insert", "x", 2))
expect("list pop2", lambda: dyn_method([1], "pop", 1, 2))
expect("list pop empty", lambda: [].pop())
expect("list pop oob", lambda: [1].pop(5))
expect("list pop str", lambda: dyn_method([1], "pop", "x"))
expect("list remove missing", lambda: [1, 2].remove(9))
expect("list remove0", lambda: dyn_method([], "remove"))
expect("list index missing", lambda: [1, 2].index(9))
expect("list index0", lambda: dyn_method([], "index"))
expect("list count0", lambda: dyn_method([], "count"))
expect("list sort arg", lambda: [].sort(1))
expect("list add tuple", lambda: dyn([]) + dyn((1,)))
expect("list mul str", lambda: dyn([]) * dyn("x"))
expect("list mul float", lambda: dyn([]) * dyn(1.5))
expect("list iadd int", lambda: (lambda z: z.__iadd__(1))([1]))
expect("list getitem oob", lambda: [][0])
expect("list getitem str", lambda: [1].__getitem__("x"))
expect("list setitem oob", lambda: [1].__setitem__(5, 2))
expect("list delitem oob", lambda: [].__delitem__(0))


class CustomList(list):
    def append(self, value):
        return super().append(value * 2)


custom_list = CustomList([1, 2])
print("listsub init", type(custom_list).__name__, isinstance(custom_list, list), custom_list)
custom_list.append(3); print("listsub append", custom_list)
custom_list.extend([4, 5]); custom_list.insert(0, 0)
print("listsub inherited", custom_list, custom_list.pop(), custom_list.index(4), custom_list.count(2), 4 in custom_list, len(custom_list))
custom_list.reverse(); print("listsub reverse", custom_list)
custom_list.sort(); print("listsub sort", custom_list, type(custom_list.copy()).__name__, custom_list.copy(), type(custom_list[:]).__name__, custom_list[:])
print("listsub expr types", type(custom_list + [9]).__name__, custom_list + [9], type(custom_list * 2).__name__, custom_list * 2)
custom_list.remove(4); print("listsub remove", custom_list)
custom_list.clear(); print("listsub clear", custom_list, type(custom_list).__name__)

# ===================================================================== dict
print("=== dict")
mapping = {"a": 1, "b": 2}
print("dict get", mapping.get("a"), mapping.get("z"), mapping.get("z", 9), mapping.get("b", 9), mapping.get("z", None))
print("dict contains", "a" in mapping, "z" not in mapping, mapping.__contains__("a"), "getitem", mapping.__getitem__("a"))
expect("dict getitem missing", lambda: mapping["z"])
print("dict setitem", mapping.__setitem__("c", 3), sorted(mapping.items()))
mapping["d"] = 4; print("dict setitem syntax", sorted(mapping.items()))
print("dict delitem", mapping.__delitem__("a"), sorted(mapping.items()))
del mapping["b"]; print("dict del syntax", sorted(mapping.items()))
expect("dict delitem missing", lambda: mapping.__delitem__("zz"))
expect("dict get0", lambda: mapping.get())
expect("dict get3", lambda: mapping.get("a", 1, 2))
expect("dict get unhash", lambda: mapping.get([]))
expect("dict get unhash default", lambda: mapping.get([], 5))
expect("dict contains unhash", lambda: [] in mapping)
expect("dict getitem unhash", lambda: mapping[[]])
expect("dict setitem unhash", lambda: mapping.__setitem__([], 1))
expect("dict delitem unhash", lambda: mapping.__delitem__([]))
live = {"b": 2, "a": 1, "c": 3}; keys = live.keys(); values = live.values(); entries = live.items()
print("dict views", sorted(keys), sorted(values), sorted(entries), len(keys), len(values), len(entries), "a" in keys)
live["d"] = 4; live["a"] = 10; del live["b"]
print("dict views live", sorted(keys), sorted(values), sorted(entries), len(keys), len(entries), sorted(live.items()))
mapping = {"a": 1, "b": 2, "c": 3}
print("dict pop", mapping.pop("b"), sorted(mapping.items()))
print("dict pop default", mapping.pop("z", 9), mapping.pop("z", None), sorted(mapping.items()))
expect("dict pop missing", lambda: mapping.pop("z"))
expect("dict pop0", lambda: mapping.pop())
expect("dict pop3", lambda: mapping.pop("a", 1, 2))
expect("dict pop unhash empty", lambda: {}.pop([]))
expect("dict pop unhash present", lambda: {"a": 1}.pop([]))
mapping = {"a": 1, "b": 2}
print("dict popitem", mapping.popitem(), sorted(mapping.items()))
print("dict popitem last", mapping.popitem(), sorted(mapping.items()))
expect("dict popitem empty", lambda: mapping.popitem())
mapping = {"a": 1}
print("dict setdefault existing", mapping.setdefault("a", 9), sorted(mapping.items()))
print("dict setdefault new", mapping.setdefault("b", 2), sorted(mapping.items()))
print("dict setdefault none", mapping.setdefault("c"), sorted(mapping.items()))
expect("dict setdefault arity", lambda: mapping.setdefault())
expect("dict setdefault unhash", lambda: {}.setdefault([]))
mapping = {"a": 1}
print("dict update mapping", mapping.update({"b": 2, "a": 10}), sorted(mapping.items()))
print("dict update pairs", mapping.update([("c", 3), ("d", 4)]), sorted(mapping.items()))
print("dict update kwargs", mapping.update(e=5), sorted(mapping.items()))
print("dict update none", mapping.update(), sorted(mapping.items()))
expect("dict update int", lambda: dyn_method({}, "update", 1))
expect("dict update two", lambda: dyn_method({}, "update", {}, {}))
mapping = {"a": 1, "b": [2]}; copy = mapping.copy()
print("dict copy", sorted(copy.items()), copy is mapping, copy == mapping)
copy["b"].append(3); print("dict copy shallow", mapping["b"], copy["b"])
print("dict clear", mapping.clear(), mapping, len(mapping))
print("dict fromkeys default", sorted(dict.fromkeys(["b", "a"]).items()))
print("dict fromkeys value", sorted(dict.fromkeys(("x", "y"), 0).items()), sorted(dict.fromkeys("ab", 7).items()))
expect("dict fromkeys unhash", lambda: dict.fromkeys([[]]))
expect("dict fromkeys noargs", lambda: dict.fromkeys())


class CustomDict(dict):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.seen = []

    def __getitem__(self, key):
        self.seen.append(key)
        return super().__getitem__(key)


custom_dict = CustomDict({"a": 1})
print("dictsub getitem", custom_dict["a"], custom_dict.seen)
print("dictsub get inherited", custom_dict.get("a"), custom_dict.get("z", -1), custom_dict.seen)
print("dictsub in inherited", "a" in custom_dict, "z" in custom_dict, custom_dict.seen)
expect("dictsub missing", lambda: custom_dict["z"])
custom_dict["b"] = 2
print("dictsub set and items", sorted(custom_dict.items()), sorted(custom_dict.keys()), sorted(custom_dict.values()))
print("dictsub setdefault", custom_dict.setdefault("c", 3), sorted(custom_dict.items()))
print("dictsub update", custom_dict.update({"d": 4}), sorted(custom_dict.items()), custom_dict.seen)
print("dictsub pop", custom_dict.pop("a"), sorted(custom_dict.items()))
print("dictsub copy", sorted(custom_dict.copy().items()), type(custom_dict.copy()).__name__)
from_keys = CustomDict.fromkeys(["x", "y"], 5)
print("dictsub fromkeys", sorted(from_keys.items()), type(from_keys).__name__, from_keys.seen)
print("dictsub clear", custom_dict.clear(), sorted(custom_dict.items()), custom_dict.seen)

# ===================================================================== str
print("=== str")
text = "hello WORLD"
print("str case", text.upper(), text.lower(), text.casefold(), text.capitalize(), text.title(), text.swapcase())
print("str case2", "Straße".casefold(), "ß".upper())
print("str strip", repr("  hi \t\n".strip()), repr("xxhixx".strip("x")), repr("  hi  ".lstrip()), repr("  hi  ".rstrip()), repr("xyxhiyx".strip("xy")), repr("  \t hi".lstrip(" \t")), repr("hi--".rstrip("-")))
expect("str strip int", lambda: dyn_method("a", "strip", 1))
expect("str strip args", lambda: dyn_method("a", "strip", 1, 2))
print("str split", "  a  b\tc\n".split(), "a,b,,c".split(","), "a,b,,c".split(",", 2), "a,b,,c".rsplit(",", 2), "".split(), "".split(","), " a ".split(None), " a ".split(" "))
print("str splitlines", "a\nb\r\nc\r".splitlines(), "a\nb\r\nc\r".splitlines(True), "".splitlines(), "\n".splitlines())
expect("str split int", lambda: dyn_method("a", "split", 1))
expect("str split bytes", lambda: dyn_method("a", "split", b"a"))
expect("str split empty", lambda: "a".split(""))
expect("str rsplit empty", lambda: "a".rsplit(""))
expect("str split arity", lambda: dyn_method("a", "split", "a", 1, 2))
print("str join", ",".join(["a", "b", "c"]), "".join(["xy", "z"]), "-".join(()))
expect("str join int", lambda: dyn_method(",", "join", 1))
expect("str join nonstr", lambda: ",".join(["a", 2]))
expect("str join arity", lambda: dyn_method(",", "join"))
print("str replace", repr("a-b-c".replace("-", "_")), repr("aaa".replace("a", "b", 2)), repr("abc".replace("", "-")), repr("abc".replace("x", "y")))
expect("str replace int", lambda: dyn_method("a", "replace", 1, "b"))
expect("str replace arity", lambda: dyn_method("a", "replace", "a"))
w = "abcabc"
print("str find", w.find("b"), w.find("b", 2, 5), w.find("b", -3), w.rfind("b", 0, 4), w.find("z"), w.rfind("z"))
print("str index", w.index("b"), w.index("b", 2), w.rindex("b"), w.index("b", -3))
print("str count", "aaa".count("a"), "aaa".count("a", 1, 2), "ababa".count("aba"), w.count("z"))
expect("str index missing", lambda: "abc".index("z"))
expect("str rindex missing", lambda: "abc".rindex("z"))
expect("str find int", lambda: dyn_method("abc", "find", 1))
expect("str find0", lambda: dyn_method("a", "find"))
expect("str count0", lambda: dyn_method("a", "count"))
w = "abcabc"
print("str startsends", w.startswith("abc"), w.endswith("bc"), w.startswith(("x", "ab")), w.endswith(("x", "bc")), w.startswith("b", 1), w.startswith("bc", 1, 3), w.endswith("ab", 0, 5), w.startswith(()), w.endswith(()))
expect("str startswith int", lambda: "abc".startswith(1))
expect("str startswith bounds", lambda: dyn_method("abc", "startswith", "a", "x"))
expect("str endswith int", lambda: "abc".endswith(1))
expect("str startswith tuple bad", lambda: "xyz".startswith(("a", 1)))
expect("str endswith tuple bad", lambda: "xyz".endswith(("a", 1)))
expect("str startswith0", lambda: dyn_method("abc", "startswith"))
expect("str endswith0", lambda: dyn_method("abc", "endswith"))
for sample in ("", "abc", "ABC", "a1", "123", " \t", "Title Case", "hello_1", "é"):
    print("str is", repr(sample), sample.isalnum(), sample.isalpha(), sample.isascii(), sample.isdecimal(), sample.isdigit(), sample.isidentifier(), sample.islower(), sample.isnumeric(), sample.isprintable(), sample.isspace(), sample.istitle(), sample.isupper())
expect("str isalpha arg", lambda: dyn_method("a", "isalpha", 1))
print("str pad", repr("42".zfill(5)), repr("-42".zfill(5)), repr("+42".zfill(5)), repr("abc".zfill(2)), repr("ab".center(6)), repr("ab".center(6, "*")), repr("ab".center(1)), repr("abc".center(6, "-")), repr("ab".ljust(5)), repr("ab".ljust(5, "*")), repr("ab".rjust(5)), repr("ab".rjust(5, "*")))
expect("str zfill noarg", lambda: dyn_method("a", "zfill"))
expect("str zfill str", lambda: dyn_method("a", "zfill", "x"))
expect("str center str width", lambda: dyn_method("a", "center", "x"))
expect("str center bad fill", lambda: "a".center(4, "xy"))
expect("str ljust bad fill", lambda: "a".ljust(4, "xy"))
expect("str rjust str width", lambda: dyn_method("a", "rjust", "x"))
print("str partition", "a-b-c".partition("-"), "abc".partition("-"), "a--b".partition("-"), "a-b-c".rpartition("-"), "abc".rpartition("-"))
expect("str partition int", lambda: dyn_method("a", "partition", 1))
expect("str partition empty", lambda: "a".partition(""))
expect("str rpartition empty", lambda: "a".rpartition(""))
print("str remove", repr("prefix_body".removeprefix("prefix_")), repr("prefix_body".removeprefix("x")), repr("prefix_body".removeprefix("")), repr("body_suffix".removesuffix("_suffix")), repr("abc".removesuffix("")), repr("abc".removesuffix("abc")))
expect("str removeprefix int", lambda: dyn_method("a", "removeprefix", 1))
expect("str removesuffix int", lambda: dyn_method("a", "removesuffix", 1))
expect("str removeprefix noarg", lambda: dyn_method("a", "removeprefix"))
print("str expandtabs", repr("a\tb\tc".expandtabs()), repr("a\tb\tc".expandtabs(4)), repr("a\tb".expandtabs(0)), repr("\t".expandtabs(2)), repr("ab\tc".expandtabs(3)), repr("a\tb".expandtabs(-2)))
expect("str expandtabs str", lambda: dyn_method("a", "expandtabs", "x"))
expect("str expandtabs arity", lambda: dyn_method("a", "expandtabs", 1, 2))
table = str.maketrans("ab", "xy")
print("str maketrans", sorted(table.items()))
print("str translate", "abc".translate(table), repr("abc".translate(str.maketrans({"a": "A"}))), repr("abc".translate({97: 65})))
delete_table = str.maketrans("ab", "xy", "c")
print("str maketrans delete", sorted(delete_table.items()), "abc".translate(delete_table))
expect("str maketrans mismatch", lambda: str.maketrans("ab", "x"))
expect("str maketrans types", lambda: str.maketrans(1, "x"))
expect("str translate int", lambda: "a".translate(1))
print("str encode", "héllo".encode(), "héllo".encode("utf-8"), "hé".encode("ascii", "replace"), "abc".encode("ascii"))
expect("str encode ascii error", lambda: "hé".encode("ascii"))
expect("str encode None", lambda: dyn_method("a", "encode", None))
expect("str encode arity", lambda: dyn_method("a", "encode", "utf-8", "strict", 1))
print("str format", "{} {}".format("a", 1), "{x}-{y}".format(x=1, y=2), "{1}{0}".format("a", "b"), "{{}}".format(), "{0:>5}".format("x"), "{!r}".format("hi"), "{0[1]}".format(["ab", "cd"]))
print("str format builtin", format("abc"), format("abc", ">6"), "abc".__format__("<6"), format(123, "05d"), format(3.14159, ".2f"), "{:b}".format(10))
expect("str format missing", lambda: "{}".format())
expect("str format bad spec", lambda: "{:zz}".format(1))
expect("str format builtin type", lambda: dyn_call(format, "abc", 1))
expect("str format dunder args", lambda: "abc".__format__(1, 2))
expect("str upper arg", lambda: dyn_method("a", "upper", 1))


class CustomStr(str):
    def upper(self):
        return "<" + super().upper() + ">"


custom_str = CustomStr("abc")
print("strsub", type(custom_str).__name__, isinstance(custom_str, str), repr(custom_str), custom_str.upper())
print("strsub inherited", custom_str.lower(), type(custom_str.lower()).__name__, custom_str.replace("a", "z"), custom_str.split("b"), custom_str.startswith("a"), custom_str.endswith("c"), custom_str.count("a"), repr(custom_str.encode()), type(custom_str.encode()).__name__, custom_str[:2], type(custom_str[:2]).__name__, custom_str.join(["x", "y"]))

# ===================================================================== bytes
print("=== bytes")
print("bytes decode", b"abc".decode(), b"h\xc3\xa9llo".decode("utf-8"), b"abc".decode("ascii"))
print("bytes decode errors", repr(b"\xff".decode("utf-8", "replace")), repr(b"\xff".decode("utf-8", "ignore")))
expect("bytes decode bad start", lambda: b"\xff".decode())
expect("bytes decode encoding None", lambda: dyn_method(b"a", "decode", None))
expect("bytes decode encoding int", lambda: dyn_method(b"a", "decode", 1))
expect("bytes decode arity", lambda: dyn_method(b"a", "decode", "utf-8", "strict", "x"))
print("bytes hex", b"\x00\xff".hex(), b"abc".hex(), b"".hex())
expect("bytes fromhex ok", lambda: bytes.fromhex("61 62"))
expect("bytes fromhex bad", lambda: bytes.fromhex("zz"))
expect("bytes fromhex odd", lambda: bytes.fromhex("a"))
expect("bytes fromhex int", lambda: bytes.fromhex(1))
expect("bytes fromhex arity0", lambda: bytes.fromhex())
data = b"a,b,,c"
print("bytes split", b"  a  b\tc\n".split(), data.split(b","), data.split(b",", 2), data.rsplit(b",", 2), b"".split(), b" abc ".split(None))
print("bytes splitlines", b"a\nb\r\nc\r".splitlines(), b"a\nb\r\nc\r".splitlines(True), b"".splitlines())
expect("bytes split str", lambda: dyn_method(b"a", "split", "a"))
expect("bytes split empty", lambda: b"a".split(b""))
expect("bytes split arity", lambda: dyn_method(b"a", "split", b"a", 1, 2))
print("bytes strip", repr(b"  hi \t\n".strip()), repr(b"xxhixx".strip(b"x")), repr(b"  hi  ".lstrip()), repr(b"  hi  ".rstrip()), repr(b"xyxhiyx".strip(b"xy")))
expect("bytes strip int", lambda: dyn_method(b"a", "strip", 1))
print("bytes replace", repr(b"a-b-c".replace(b"-", b"_")), repr(b"aaa".replace(b"a", b"b", 2)), repr(b"abc".replace(b"", b"-")), repr(b"abc".replace(b"x", b"y")))
expect("bytes replace int", lambda: dyn_method(b"a", "replace", 1, b"b"))
expect("bytes replace arity", lambda: dyn_method(b"a", "replace", b"a"))
data = b"abcabc"
print("bytes find", data.find(b"b"), data.find(b"b", 2, 5), data.rfind(b"b", 0, 4), data.find(b"z"), data.rfind(b"z"), dyn_method(data, "find", 98), dyn_method(data, "count", 98), data.count(b"a"))
print("bytes index", data.index(b"b"), data.index(b"b", 2), data.rindex(b"b"), b"aaa".count(b"a", 1, 2))
expect("bytes index missing", lambda: b"abc".index(b"z"))
expect("bytes rindex missing", lambda: b"abc".rindex(b"z"))
expect("bytes find str", lambda: dyn_method(b"abc", "find", "a"))
print("bytes startsends", b"abcabc".startswith(b"abc"), b"abcabc".endswith(b"bc"), b"abcabc".startswith((b"x", b"ab")), b"abcabc".endswith((b"x", b"bc")), b"abcabc".startswith(b"b", 1), b"abcabc".startswith(b"bc", 1, 3), b"abcabc".endswith(b"ab", 0, 5), b"abcabc".startswith(bytearray(b"a")), b"abc".startswith(()), b"abc".endswith(()))
expect("bytes startswith int", lambda: b"abc".startswith(1))
expect("bytes startswith str", lambda: b"abc".startswith("a"))
expect("bytes startswith tuple bad", lambda: b"xyz".startswith((b"a", 1)))
expect("bytes startswith0", lambda: dyn_method(b"abc", "startswith"))
expect("bytes endswith0", lambda: dyn_method(b"abc", "endswith"))
print("bytes case", b"Hello World".upper(), b"Hello World".lower(), b"ABC123".lower())
expect("bytes upper arg", lambda: dyn_method(b"a", "upper", 1))
print("bytes join", b",".join([b"a", b"bc"]), b"".join([]), b"-".join([bytearray(b"x"), b"yz"]))
expect("bytes join int", lambda: dyn_method(b",", "join", 1))
expect("bytes join nonbytes", lambda: b",".join([b"a", 1]))
expect("bytes join str item", lambda: b",".join([b"a", "b"]))
print("bytes partition", dyn_method(b"a-b-c", "partition", b"-"), dyn_method(b"abc", "partition", b"-"), dyn_method(b"a-b-c", "rpartition", b"-"), dyn_method(b"abc", "rpartition", b"-"))
expect("bytes partition int", lambda: dyn_method(b"a", "partition", 1))
expect("bytes partition empty", lambda: dyn_method(b"a", "partition", b""))
expect("bytes rpartition empty", lambda: dyn_method(b"a", "rpartition", b""))
print("bytes remove", repr(dyn_method(b"prefix_body", "removeprefix", b"prefix_")), repr(dyn_method(b"prefix_body", "removeprefix", b"x")), repr(dyn_method(b"prefix_body", "removeprefix", b"")), repr(dyn_method(b"body_suffix", "removesuffix", b"_suffix")), repr(dyn_method(b"abc", "removesuffix", b"")), repr(dyn_method(b"abc", "removesuffix", b"abc")))
expect("bytes removeprefix int", lambda: dyn_method(b"a", "removeprefix", 1))
expect("bytes removeprefix str", lambda: dyn_method(b"a", "removeprefix", "a"))
print("bytes expandtabs", repr(b"a\tb\tc".expandtabs()), repr(b"a\tb\tc".expandtabs(4)), repr(b"a\tb".expandtabs(0)), repr(b"ab\tc".expandtabs(3)))
expect("bytes expandtabs str", lambda: dyn_method(b"a", "expandtabs", "x"))
translation = bytes.maketrans(b"ab", b"xy")
print("bytes maketrans", len(translation), translation[97], translation[98], translation[120])
print("bytes translate", dyn_method(b"abc", "translate", translation), dyn_method(b"abc", "translate", None, b"b"), dyn_method(b"abc", "translate", translation, b"b"))
expect("bytes maketrans mismatch", lambda: bytes.maketrans(b"ab", b"x"))
expect("bytes translate int", lambda: dyn_method(b"a", "translate", 1))
print("bytes dunders", len(b"abc"), b"abc"[0], b"abc"[-1], b"abc"[1:], b"abc"[0:2], 98 in b"abc", b"b" in b"abc", b"z" in b"abc")
expect("bytes getitem str", lambda: b"a".__getitem__("x"))
expect("bytes getitem oob", lambda: b"a"[5])
expect("bytes contains str", lambda: dyn("a") in dyn(b"abc"))
expect("bytes contains big", lambda: 300 in b"abc")
print("bytes add", b"a" + b"b", b"a" + bytearray(b"b"))
print("bytes mul", b"ab" * 3, b"ab" * 0, b"ab" * -1, 2 * b"ab")
expect("bytes add str", lambda: dyn(b"a") + dyn("b"))
expect("bytes mul str", lambda: dyn(b"a") * dyn("x"))


class BytesSub(bytes):
    def upper(self):
        return b"<" + super().upper() + b">"


custom_bytes = BytesSub(b"abc")
print("bytessub", type(custom_bytes).__name__, isinstance(custom_bytes, bytes), repr(custom_bytes), custom_bytes.upper())
print("bytessub inherited", custom_bytes.lower(), type(custom_bytes.lower()).__name__, custom_bytes.split(b"b"), custom_bytes.startswith(b"a"), custom_bytes.endswith(b"c"), custom_bytes.find(b"b"), custom_bytes.decode(), custom_bytes.strip(), custom_bytes.replace(b"a", b"z"), b"-".join([custom_bytes, b"x"]), custom_bytes + b"x", type(custom_bytes + b"x").__name__, custom_bytes[:2], type(custom_bytes[:2]).__name__)

# ===================================================================== bytearray
print("=== bytearray")
buffer = bytearray(b"ab")
print("ba append", buffer.append(67), bytes(buffer), len(buffer))
expect("ba append -1", lambda: bytearray().append(-1))
expect("ba append 256", lambda: bytearray().append(256))
expect("ba append str", lambda: bytearray().append("x"))
expect("ba append float", lambda: bytearray().append(1.5))
expect("ba append0", lambda: bytearray().append())
buffer = bytearray(b"ab")
print("ba extend bytes", buffer.extend(b"cd"), bytes(buffer))
print("ba extend bytearray", buffer.extend(bytearray(b"ef")), bytes(buffer))
print("ba extend list", buffer.extend([65, 66]), bytes(buffer))
bself = bytearray(b"xy"); print("ba extend self", bself.extend(bself), bytes(bself))
expect("ba extend int", lambda: bytearray().extend(1))
expect("ba extend str", lambda: bytearray().extend("abc"))
expect("ba extend bad list", lambda: bytearray().extend([1, 300]))
expect("ba extend0", lambda: bytearray().extend())
buffer = bytearray(b"abc")
print("ba insert mid", buffer.insert(1, 88), bytes(buffer))
print("ba insert neg", buffer.insert(-1, 89), bytes(buffer))
print("ba insert high", buffer.insert(100, 90), bytes(buffer))
expect("ba insert 300", lambda: bytearray().insert(0, 300))
expect("ba insert str value", lambda: bytearray().insert(0, "x"))
expect("ba insert1", lambda: bytearray().insert(1))
buffer = bytearray(b"abc")
print("ba pop", buffer.pop(), bytes(buffer))
print("ba pop index", buffer.pop(0), bytes(buffer), buffer.pop(-1), bytes(buffer))
expect("ba pop empty", lambda: bytearray().pop())
expect("ba pop oob", lambda: bytearray(b"ab").pop(5))
expect("ba pop str", lambda: bytearray(b"ab").pop("x"))
expect("ba pop2", lambda: bytearray(b"ab").pop(1, 2))
buffer = bytearray(b"abac")
print("ba remove", buffer.remove(97), bytes(buffer))
expect("ba remove missing", lambda: bytearray(b"ab").remove(99))
expect("ba remove bad", lambda: bytearray(b"ab").remove(300))
expect("ba remove0", lambda: bytearray(b"ab").remove())
buffer = bytearray(b"abc")
print("ba clear", buffer.clear(), bytes(buffer), len(buffer))
expect("ba clear arg", lambda: bytearray(b"ab").clear(1))
buffer = bytearray(b"abcd")
print("ba reverse", buffer.reverse(), bytes(buffer))
expect("ba reverse arg", lambda: bytearray(b"ab").reverse(1))
buffer = bytearray(b"abcdef")
print("ba resize shrink", buffer.resize(3), bytes(buffer), len(buffer))
print("ba resize grow", buffer.resize(5), bytes(buffer), len(buffer))
print("ba resize zero", buffer.resize(0), bytes(buffer), len(buffer))
expect("ba resize negative", lambda: bytearray(b"ab").resize(-1))
expect("ba resize str", lambda: bytearray(b"ab").resize("x"))
expect("ba resize0", lambda: bytearray(b"ab").resize())
print("ba fromhex", dyn_call(bytes, bytearray.fromhex("61 62")), type(bytearray.fromhex("61")).__name__)
expect("ba fromhex bad", lambda: bytearray.fromhex("zz"))
expect("ba fromhex odd", lambda: bytearray.fromhex("a"))
expect("ba decode bad", lambda: bytearray(b"\xff").decode())
print("ba decode", bytearray(b"h\xc3\xa9llo").decode(), bytearray(b"abc").decode("ascii"))
buffer = bytearray(b"a,b,c"); parts = buffer.split(b",")
print("ba split", bytes(parts[0]), bytes(parts[1]), bytes(parts[2]), type(parts).__name__, type(parts[0]).__name__, bytes(buffer.rsplit(b",", 1)[0]))
print("ba strip", bytes(bytearray(b"  hi  ").strip()), bytes(bytearray(b"xxhixx").strip(b"x")), bytes(bytearray(b"hi--").rstrip(b"-")))
print("ba replace", bytes(buffer.replace(b",", b"-")), bytes(buffer.replace(b",", b"-", 1)), type(buffer.replace(b",", b"-")).__name__)
print("ba case", bytes(bytearray(b"Hello").upper()), bytes(bytearray(b"Hello").lower()), type(bytearray(b"Hello").upper()).__name__)
print("ba search", bytearray(b"abcabc").find(b"b"), bytearray(b"abcabc").rfind(b"b"), bytearray(b"abcabc").find(98), bytearray(b"abcabc").count(b"a"), bytearray(b"abcabc").index(b"b"), bytearray(b"abc").startswith(b"a"), bytearray(b"abc").endswith(b"c"), bytearray(b"abc").startswith(b"b", 1))
expect("ba split str", lambda: bytearray(b"a,b").split("x"))
expect("ba find str", lambda: bytearray(b"abc").find("a"))
expect("ba index missing", lambda: bytearray(b"abc").index(b"z"))
buffer = bytearray(b"ab"); alias = buffer; buffer += b"cd"
print("ba iadd", bytes(buffer), alias is buffer, type(buffer).__name__)
buffer = bytearray(b"ab"); result = buffer.__iadd__(bytearray(b"cd"))
print("ba iadd method", bytes(result), result is buffer, type(result).__name__, bytes(buffer))
expect("ba iadd int", lambda: bytearray(b"ab").__iadd__(1))
expect("ba iadd str", lambda: bytearray(b"ab").__iadd__("cd"))
buffer = bytearray(b"ab"); result = buffer.__imul__(2)
print("ba imul", bytes(buffer), result is buffer, type(result).__name__, bytes(result))
buffer = bytearray(b"ab"); alias = buffer; buffer *= 3
print("ba imul stmt", bytes(buffer), alias is buffer)
buffer = bytearray(b"ab"); print("ba imul zero", bytes(buffer.__imul__(0)), bytes(buffer), type(buffer).__name__)
buffer = bytearray(b"ab"); print("ba imul neg", bytes(buffer.__imul__(-1)), bytes(buffer))
expect("ba imul str", lambda: bytearray(b"ab").__imul__("x"))
print("=== bytearray buffer exports")
buffer = bytearray(b"abcd"); view = memoryview(buffer)
print("ba export", bytes(view), len(view), view.readonly)
expect("ba export resize shrink", lambda: buffer.resize(2))
expect("ba export resize grow", lambda: buffer.resize(6))
expect("ba export pop", lambda: buffer.pop())
print("ba export state", bytes(buffer), bytes(view), len(buffer))
view.release()
expect("ba after release resize", lambda: buffer.resize(2))
print("ba after release", bytes(buffer), len(buffer))
class CustomByteArray(bytearray):
    def append(self, value):
        super().append(value)
        super().append(value)
custom_ba = CustomByteArray(b"ab")
print("basub init", type(custom_ba).__name__, isinstance(custom_ba, bytearray), bytes(custom_ba))
custom_ba.append(67); print("basub append", bytes(custom_ba), type(custom_ba).__name__)
custom_ba.extend(b"de"); custom_ba.insert(0, 88)
print("basub inherited", bytes(custom_ba), custom_ba.pop(), custom_ba.index(67), custom_ba.count(67), type(custom_ba.copy()).__name__, type(custom_ba[:]).__name__, type(custom_ba + b"x").__name__, type(custom_ba * 2).__name__, type(CustomByteArray.fromhex("61")).__name__)
print("basub resize", custom_ba.resize(2), bytes(custom_ba), len(custom_ba))
print("basub more", custom_ba.decode(), custom_ba.upper(), type(custom_ba.upper()).__name__, custom_ba.startswith(b"X"), custom_ba.endswith(b"a"))

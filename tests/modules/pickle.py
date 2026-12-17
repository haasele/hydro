import io
import pickle

values = [None, True, 1, -5, 2.5, "text", b"bytes", [1, 2], (3, 4), {"a": 1}, {1, 2}]
for value in values:
    for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
        data = pickle.dumps(value, protocol=protocol)
        assert pickle.loads(data) == value
print("roundtrip ok")
print(pickle.HIGHEST_PROTOCOL)
print(repr(pickle.dumps(1, protocol=0)))
print(repr(pickle.dumps("a", protocol=0)))
print(repr(pickle.dumps(None, protocol=0)))
print(repr(pickle.dumps([1, 2], protocol=0)))
print(repr(pickle.dumps((1,), protocol=0)))
print(pickle.loads(pickle.dumps({1: "a"}, protocol=4)))
print(len(pickle.dumps([1, 2, 3], protocol=0)) > 0)


class Point:
    def __init__(self, x, y):
        self.x, self.y = x, y

    def __eq__(self, other):
        return isinstance(other, Point) and (self.x, self.y) == (other.x, other.y)


p = pickle.loads(pickle.dumps(Point(1, 2)))
print(type(p).__name__, p == Point(1, 2))

print(pickle.loads(pickle.dumps([Point(1, 2)], protocol=2))[0].y)

buf = io.BytesIO()
pickle.dump({"k": [1, 2]}, buf)
buf.seek(0)
print(pickle.load(buf))

buf = io.BytesIO()
pickle.dump([1], buf, protocol=0)
buf.seek(0)
print(pickle.load(buf))
print(pickle.Pickler(buf).dump({"z": 1}) is None)
buf.seek(0)
print(pickle.Unpickler(buf).load())
print(pickle.DEFAULT_PROTOCOL)
print(pickle.HIGHEST_PROTOCOL >= 5)

try:
    pickle.loads(b"not a pickle")
except pickle.UnpicklingError as exc:
    print(type(exc).__name__)
try:
    pickle.dumps(lambda: 1)
except (pickle.PicklingError, AttributeError) as exc:
    print(type(exc).__name__)
try:
    pickle.loads(b"")
except EOFError as exc:
    print(type(exc).__name__)
print(pickle.loads(pickle.dumps(frozenset([1, 2]))) == frozenset([1, 2]))
print(pickle.loads(pickle.dumps(bytearray(b"ab"))) == bytearray(b"ab"))
print(pickle.loads(pickle.dumps(complex(1, 2))) == complex(1, 2))

import _pickle
print(pickle.Pickler is _pickle.Pickler)
print(pickle.Unpickler is _pickle.Unpickler)
print(pickle.dumps is _pickle.dumps)
print(pickle.loads is _pickle.loads)
print(pickle.PicklingError is _pickle.PicklingError)
print(pickle.UnpicklingError is _pickle.UnpicklingError)
print(pickle.PickleBuffer is _pickle.PickleBuffer)

class HasPersistent(pickle.Pickler):
    def persistent_id(self, obj):
        if obj == "magic":
            return "PID"
        return None

class LoadsPersistent(pickle.Unpickler):
    def persistent_load(self, pid):
        return {"pid": pid}

persist_buf = io.BytesIO()
HasPersistent(persist_buf, protocol=2).dump(["magic", 1])
persist_data = persist_buf.getvalue()
print(persist_data.hex())
print(LoadsPersistent(io.BytesIO(persist_data)).load())

deep = []
deep.append(deep)
loaded_deep = pickle.loads(pickle.dumps(deep, protocol=5))
print(loaded_deep is loaded_deep[0])

import copyreg

class Box:
    def __init__(self, value):
        self.value = value

def box_reduce(box):
    return (Box, (box.value,))

copyreg.pickle(Box, box_reduce)
print(pickle.loads(pickle.dumps(Box(12), protocol=2)).value)
print(pickle.loads(pickle.dumps(Box(12), protocol=4)).value)
del copyreg.dispatch_table[Box]

class WithState:
    def __init__(self, n):
        self.n = n
    def __getstate__(self):
        return {"n": self.n + 1}
    def __setstate__(self, state):
        self.n = state["n"] * 2

print(pickle.loads(pickle.dumps(WithState(3))).n)

class ReduceNode:
    def __init__(self, label):
        self.label = label
    def __reduce__(self):
        return (ReduceNode, (self.label,))

print(pickle.loads(pickle.dumps(ReduceNode("r"), protocol=3)).label)

pbufs = []
pbdata = pickle.dumps(pickle.PickleBuffer(b"abcdef"), protocol=5, buffer_callback=pbufs.append)
print(pbdata.hex(), len(pbufs), bytes(pbufs[0]).hex())
print(pickle.loads(pbdata, buffers=[b"abcdef"]))

class TableBox:
    def __init__(self, value):
        self.value = value

def table_reduce(box):
    return (TableBox, (box.value * 2,))

class TablePickler(pickle.Pickler):
    dispatch_table = {TableBox: table_reduce}

tbuf = io.BytesIO()
TablePickler(tbuf, protocol=4).dump([TableBox(7)])
tdata = tbuf.getvalue()
print(tdata.hex())
print(pickle.loads(tdata)[0].value)

try:
    pickle.loads(pickle.dumps([1, 2], protocol=4)[:-1])
except Exception as exc:
    print(type(exc).__name__, exc)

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

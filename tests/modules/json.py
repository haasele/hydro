import json


def show(value):
    print(repr(value))


values = [
    None, True, False, 0, -17, 3.5, "text", [1, 2, 3],
    {"a": 1, "b": [True, None], "c": {"d": "e"}},
]
for value in values:
    encoded = json.dumps(value)
    print(encoded)
    assert json.loads(encoded) == value

print(json.dumps({"b": 1, "a": 2}, sort_keys=True))
print(json.dumps([1, 2], separators=(",", ":")))
print(json.dumps({"a": 1}, indent=2))
print(json.dumps("é", ensure_ascii=True))
print(json.dumps("é", ensure_ascii=False))
print(json.dumps(float("inf"), allow_nan=True))
print(json.dumps({"x": 1}, default=lambda o: "custom"))

try:
    json.dumps(float("inf"), allow_nan=False)
except ValueError as exc:
    print(type(exc).__name__, str(exc))


class Point:
    def __init__(self, x, y):
        self.x, self.y = x, y


class Encoder(json.JSONEncoder):
    def default(self, obj):
        if isinstance(obj, Point):
            return {"x": obj.x, "y": obj.y}
        return super().default(obj)


print(json.dumps(Point(1, 2), cls=Encoder))
print(json.loads('{"x": 1.5}', parse_float=lambda s: ("f", s)))
print(json.loads('{"n": 10}', parse_int=lambda s: ("i", s)))
print(json.loads('{"n": 10}', parse_constant=lambda s: ("c", s)))
print(json.loads('{"a": 1, "b": 2}', object_pairs_hook=list))
print(json.loads("[1, 2, 3]", parse_int=str))

for bad in ["", "{", "[1,]", "nul", '{"a": 1}x']:
    try:
        json.loads(bad)
    except json.JSONDecodeError as exc:
        print("decode", exc.msg, exc.pos, exc.lineno, exc.colno)

print(json.loads("null"), json.loads("true"), json.loads("-0"))

raw = b'{"k": [1, 2]}'
print(json.loads(raw))
print(json.dumps(json.loads('{"a": 1}'), cls=Encoder))
print(json.JSONDecoder().decode('"str"'))
print(json.JSONEncoder().encode([[[]]]))
print(json.dumps({"nested": {"list": [1, {"deep": None}]}}, indent=None))
print(json.dumps([], indent=1))
print(json.dumps({}, indent=1))

try:
    json.dumps(object())
except TypeError as exc:
    print(type(exc).__name__, str(exc))

try:
    json.loads(123)
except TypeError as exc:
    print(type(exc).__name__, str(exc))

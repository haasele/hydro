import attrs
from attr import asdict, astuple, evolve, fields, has, validators


@attrs.define
class Point:
    x: int = attrs.field(validator=validators.instance_of(int))
    y: int = attrs.field(default=0, validator=validators.ge(0))
    label: str = attrs.field(default="origin", converter=str)
    tags: list = attrs.field(factory=list)

    @property
    def norm2(self):
        return self.x * self.x + self.y * self.y


p = Point(3, 4, "corner", ["a"])
print("repr", p)
print("norm", p.norm2)
print("dict", asdict(p))
print("tuple", astuple(p))
print("evolve", evolve(p, y=10, tags=["b"]))
print("fields", [f.name for f in fields(Point)])
print("has", has(Point), has(int))

try:
    Point("bad", 1)
except TypeError as exc:
    print("type_error", type(exc).__name__)

try:
    Point(1, -1)
except ValueError as exc:
    print("value_error", type(exc).__name__)


@attrs.frozen
class Frozen:
    value: int


f = Frozen(5)
print("frozen", f, hash(f))
try:
    f.value = 6
except attrs.exceptions.FrozenInstanceError as exc:
    print("frozen_error", type(exc).__name__)

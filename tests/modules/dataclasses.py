import dataclasses
from dataclasses import dataclass, field, asdict, astuple, replace, fields, InitVar, KW_ONLY


@dataclass
class Point:
    x: int
    y: int = 0


p = Point(1, 2)
print(p, p.x, p.y, p == Point(1, 2), p == Point(1, 3))
print(Point(1))


@dataclass(order=True)
class Ranked:
    score: int
    name: str = ""


print(Ranked(1) < Ranked(2), sorted([Ranked(2), Ranked(1)]))


@dataclass
class Bag:
    items: list = field(default_factory=list)
    name: str = "bag"


b1, b2 = Bag(), Bag()
b1.items.append(1)
print(b1, b2, b1.items is not b2.items)


@dataclass(frozen=True)
class Frozen:
    a: int


f = Frozen(3)
print(f, hash(f) == hash(Frozen(3)))
try:
    f.a = 4
except dataclasses.FrozenInstanceError as exc:
    print(type(exc).__name__)


@dataclass
class WithInit:
    x: int
    y: InitVar[int]
    total: int = field(init=False)

    def __post_init__(self, y):
        self.total = self.x + y


print(WithInit(1, 2))


@dataclass
class Child(Point):
    z: int = 0


print(Child(1, 2, 3), Child(1, 2, 3) == Child(1, 2, 3))
print(asdict(Point(1, 2)))
print(astuple(Point(1, 2)))
print(replace(Point(1, 2), y=9))
print([f.name for f in fields(Point)])
print(fields(Point)[0].type)

Dynamic = dataclasses.make_dataclass("Dynamic", [("a", int), ("b", str, field(default="x"))])
print(Dynamic(1), Dynamic(1, "y"))


@dataclass
class Kw:
    a: int
    _: KW_ONLY
    b: int = 0


print(Kw(1, b=2))
print(dataclasses.is_dataclass(Point), dataclasses.is_dataclass(Point(1)))
print(dataclasses.fields(Point)[1].default)
print(Point.__dataclass_params__.frozen if hasattr(Point, "__dataclass_params__") else "no params")
try:
    Point()
except TypeError as exc:
    print(type(exc).__name__)


@dataclass
class Slotted:
    __slots__ = ("a",)
    a: int


print(Slotted(5), hasattr(Slotted(5), "__dict__"))
print(dataclasses.MISSING is not None)
print(dataclasses.FrozenInstanceError.__name__)

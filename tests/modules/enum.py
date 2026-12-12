import enum


class Color(enum.Enum):
    RED = 1
    GREEN = 2
    BLUE = 3


print(list(Color))
print(len(Color))
print(Color.RED, repr(Color.RED), Color.RED.name, Color.RED.value)
print(Color(1), Color["GREEN"])
print(Color.RED is Color.RED)
print(Color.RED == 1, Color.RED == Color.RED)
print(Color.RED in Color)
print(1 in Color)
print(Color.__members__)
print(Color.RED.__class__.__name__)


class Alias(enum.Enum):
    A = 1
    B = 1
    C = 2


print(list(Alias), Alias.B is Alias.A, Alias(1))
print(Alias.A.name, Alias.B.name)
print(list(Alias.__members__))


class Auto(enum.Enum):
    A = enum.auto()
    B = enum.auto()
    C = enum.auto()


print([m.value for m in Auto])


class Number(enum.IntEnum):
    ONE = 1
    TWO = 2


print(Number.ONE + 1, isinstance(Number.ONE, int), Number(2))
print(Number.ONE < Number.TWO)


class Perm(enum.Flag):
    R = 1
    W = 2
    X = 4


print(Perm.R | Perm.W, (Perm.R | Perm.W).value)
print(Perm.R in (Perm.R | Perm.W))
print(Perm(3), list(Perm))
print(Perm.R | Perm.W | Perm.X == Perm(7))


class Bits(enum.IntFlag):
    A = 1
    B = 2


print(Bits.A | Bits.B, (Bits.A | Bits.B).value, int(Bits.A | Bits.B))


class Str(enum.StrEnum):
    A = "a"
    B = "b"


print(Str.A, str(Str.A), Str("a"), Str.A.upper())

try:
    Color(99)
except ValueError as exc:
    print(type(exc).__name__)
try:
    Color["NOPE"]
except KeyError as exc:
    print(type(exc).__name__)
try:
    Color.RED.value = 9
except (AttributeError, TypeError) as exc:
    print(type(exc).__name__)


class WithDoc(enum.Enum):
    X = 1


print(WithDoc.X.value, WithDoc.X.name)
print(hash(Color.RED) == hash(Color(1)))
print(Color.__members__["RED"])
print(enum.Enum.__members__ if hasattr(enum.Enum, "__members__") else "none")
print(enum.unique.__name__)


@enum.unique
class Unique(enum.Enum):
    A = 1
    B = 2


print(list(Unique))
try:
    @enum.unique
    class Dup(enum.Enum):
        A = 1
        B = 1
except ValueError as exc:
    print("dup", type(exc).__name__)

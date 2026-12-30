from typing import NamedTuple


class Point(NamedTuple):
    x: int
    y: int = 2
    label: str = "p"


class Named(Point):
    __slots__ = ()

    def __new__(cls, x=0, y=None):
        return super().__new__(cls, x, y or 9, label="named")

    def total(self):
        return self.x + self.y


class Plain(Point):
    def twice(self):
        return self.x * 2


p = Point(1)
print(p, p.x, p.y, p.label, Point(1, 3, label="q"), Point(y=5, x=4))
n = Named()
print(n.x, n.y, n.label, n.total(), type(n).__name__, isinstance(n, Point))
print(Named(3, 4).total(), Plain(4).twice(), Plain(4, y=1).y)
print(p._replace(x=7), Point._make([1, 2, "m"]), p._asdict(), p == Point(1))
print(n._replace(x=5).x, Named._make([1, 2, "m"]).label)
x, y, label = p
print(x, y, label)
print("__init__" in Point.__dict__)
C = [Point][0]
for call in (lambda: C(), lambda: C(1, 2, "a", 4), lambda: C(1, z=2)):
    try:
        print(call())
    except TypeError:
        print("TypeError")
print(len(p), p[0], p[-1], p[1:], list(p), tuple(p), 2 in p)
try:
    p[3]
except IndexError as error:
    print(error)

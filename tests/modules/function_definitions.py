"""Every run of a `def` creates a function with its own defaults and attributes."""

made = []
for i in range(3):

    def h(a=i, b=[]):
        b.append(a)
        return a, len(b)

    made.append(h)
print([f() for f in made], len({id(f) for f in made}))


def order(x):
    print("eval", x)
    return x


same = []
for i in range(2):

    def g(a=order(i)):
        return a

    same.append(g)
print([f() for f in same])


def outer():
    out = []
    for i in range(3):

        def h(a=i):
            return a

        out.append(h)
    return out


print([f() for f in outer()], [f() for f in outer()])
plain = []
for i in range(3):

    def p():
        return 1

    p.n = i
    plain.append(p)
print([f.n for f in plain], plain[0] is plain[1])
ls = []
for i in range(3):
    ls.append(lambda x=i: x)
print([f() for f in ls])


def ident():
    def q():
        return 1

    return q


print(ident() is ident())
a = ident()
a.z = 1
print(hasattr(ident(), "z"))


def reg(f):
    seen.append(f)
    return f


seen = []
for i in range(3):

    @reg
    def dec(a=i, b=[]):
        b.append(a)
        return a, len(b)


print([f() for f in seen], reg is reg, hasattr(reg, "z"))
for i in range(2):
    if i >= 0:

        def cond(a=i):
            return a

        seen.append(cond)
print([f() for f in seen[3:]])


def rec(n):
    return n and rec(n - 1)


print(rec(3), rec is rec)


class N:
    def __init__(self):
        pass


class M:
    pass


def h(a=N()):
    return a


print(h.__defaults__[0] is None)


def h(a=N()):
    return a


print(h.__defaults__[0] is None, h() is None)
for i in range(2):

    def k(a=N()):
        return a

    print(k.__defaults__[0] is None, k() is None)


def f():
    def k(a=N()):
        return a

    print(k.__defaults__[0] is None, k() is None)


f()
z = lambda a=N(): a
print(z() is None)


def two(a=N(), *, b=N()):
    return a, b


print(two()[0] is None, two()[1] is None)


class T(tuple):
    def __init__(self, *a):
        self.q = 1


def t(a=T((1,))):
    return a


print(t(), t.__defaults__)
from collections import OrderedDict
from fractions import Fraction
import dataclasses, datetime, threading


class P:
    def __init__(self, a, b=2, *c, k=N()):
        self.v = (a, b, c, k is None)


class U:
    def m(self, a=P(1), b=P(1, 3, 4, k=5)):
        return a.v, b.v

    @staticmethod
    def s(a=P(7)):
        return a.v


print(U().m(), U.s())


def many(
    a=[P(1)],
    b={"x": P(2)},
    c=P(1).v,
    d=Fraction(1, 2),
    e=datetime.timedelta(1),
    g=threading.Lock(),
    h=OrderedDict(a=1),
    i=P,
):
    return a[0].v, b["x"].v, c, d, e, g is None, h, i is P


print(many())


@dataclasses.dataclass
class D:
    x: int = 1


def dd(a=D(), b=D(x=3), c=D(4)):
    return a, b, c


print(dd())


async def co(a=P(3)):
    return a.v


def ge(a=P(4)):
    yield a.v


print(list(ge()))
import asyncio

print(asyncio.run(co()))


out = []
for i in range(3):

    def p():
        return 1

    p.n = i
    out.append(p)
print([f.n for f in out], [vars(f) for f in out])
for i in range(3):

    def p2():
        return 1

    setattr(p2, "n", i)
    out.append(p2)
print([getattr(f, "n") for f in out[3:]])


def plain(value, offset=1):
    return value + offset


def two(a, b):
    return a * b


def other():
    return None


pair = (3, 4)
c = plain.__code__


def t(name, f):
    try:
        print(name, f(*pair))
    except Exception as e:
        print(name, e)


other.__code__ = two.__code__
t("two", other)
other.__code__ = c
t("plain", other)
g = other
print(g is other, g.__code__ is c, g.__code__.co_argcount)


def mk():
    def inner():
        return None

    return inner


h = mk()
h.__code__ = c
t("inner", h)
print(plain.__defaults__, h.__defaults__)
try:
    h(1)
except TypeError as e:
    print("needs both")

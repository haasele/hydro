"""Attributes of exceptions that Python code adds or lists."""

import sys


def fail(e):
    raise e


def a():
    try:
        fail(ValueError("v"))
    except ValueError as c:
        c.y = 5
        print("fn arg", c.y)


def b():
    try:
        raise ValueError("v")
    except ValueError as c:
        c.y = 5
        print("direct", c.y)


def c1():
    e = ValueError("v")
    try:
        raise e
    except ValueError as c:
        c.y = 5
        print("local", c.y, c is e, e.y)


def d():
    try:
        int("x")
    except ValueError as c:
        c.y = 5
        print("builtin", c.y)
        z = c
    print(z.y, sys.exc_info())


def g():
    try:
        raise ValueError
    except ValueError as c:
        c.y = 5
        try:
            raise
        except ValueError as d:
            print("bare", d.y, d is c)


def gen():
    try:
        yield 1
    except ValueError as c:
        c.y = 1
        print("gen", c.y)


def h():
    x = gen()
    next(x)
    try:
        x.throw(ValueError("q"))
    except StopIteration as s:
        s.k = 1
        print("stop", s.k)


def i():
    try:
        {}["k"]
    except (KeyError, ValueError) as c:
        c.y = 5
        print("tuple", c.y)
    try:
        open("/nonexistent")
    except OSError as c:
        c.y = 5
        print("os", c.y, c.errno)
    try:
        1 // 0
    except Exception as c:
        c.y = 5
        print("base", c.y)


def run(f):
    try:
        f()
    except Exception as e:
        print(f.__name__, type(e), e)


for f in (a, b, c1, d, g, h, i):
    run(f)
e = ValueError("v")
try:
    e.y = 5
    print(e.y, e.__dict__, vars(e), hasattr(e, "y"), "y" in dir(e))
except Exception as x:
    print(type(x), x)


class C(ValueError):
    pass


e = C("v")
e.y = 5
print(e.y, e.__dict__, vars(e), hasattr(e, "y"), "y" in dir(e))
del e.y
print(hasattr(e, "y"))
e = ValueError("v")
print(e.__dict__)
try:
    del e.zz
except AttributeError as x:
    print(x)
try:
    e.zz
except AttributeError as x:
    print(x)
import pickle, copy

e.add_note("n")
print(e.__dict__)
import traceback

e = AttributeError("m")
e.name = "n"
print(e.name, e.__dict__)
e = SyntaxError("m")
e.lineno = 4
print(e.lineno, e.__dict__)
e = ValueError("v")
e.a = 1
e.__dict__["b"] = 2
print(e.b, vars(e))
e.__dict__ = {"c": 3}
print(e.c, hasattr(e, "a"))
del e.c
print(vars(e))
try:
    e.__dict__ = 1
except TypeError as x:
    print(x)
e.k = [1]
f = copy.copy(e)
print(f.k is e.k, f.args)
print(pickle.loads(pickle.dumps(e)).k)


class D(ValueError):
    pass


e = D("d")
e.add_note("x")
print(e.__notes__, vars(e))
del e.__notes__
print(hasattr(e, "__notes__"))
e = ValueError(1)
e.add_note("x")
e.add_note("y")
print(e.__notes__, traceback.format_exception_only(e))
del e.__notes__
print(hasattr(e, "__notes__"))
g = ExceptionGroup("g", [ValueError(1), KeyError(2)])
g.add_note("gn")
a, b = g.split(ValueError)
print(a.__notes__, b.__notes__, a.__notes__ is g.__notes__)


class Base:
    pass


class Derived(Base):
    x = 1


for cls in (Derived, OSError, ValueError):
    print(
        [
            name
            for name in dir(cls)
            if name in ("__name__", "__class__", "__qualname__", "args", "x")
        ]
    )
print(sorted(set(dir(ValueError("x"))) ^ set(dir(ValueError))))

import functools

print(functools.reduce(lambda a, b: a + b, [1, 2, 3, 4]))
print(functools.reduce(lambda a, b: a + b, [1, 2, 3], 10))
print(functools.reduce(lambda a, b: a * b, [], 5))
try:
    functools.reduce(lambda a, b: a + b, [])
except TypeError as exc:
    print(type(exc).__name__, str(exc))

add5 = functools.partial(lambda a, b: a + b, 5)
print(add5(3), add5(b=4))
print(add5.func(1, 2), add5.args, add5.keywords)
print(functools.partial(pow, 2)(5))


def base(x, y):
    return x * y


p = functools.partial(base, y=3)
print(p(4))
print(functools.partial(lambda: 7)())

calls = []


@functools.lru_cache(maxsize=None)
def square(n):
    calls.append(n)
    return n * n


print(square(3), square(3), square(4), calls)
print(square.cache_info())
square.cache_clear()
print(square.cache_info())

@functools.lru_cache(maxsize=2)
def dbl(n):
    return n * 2


for i in [1, 2, 3, 1]:
    dbl(i)
print(dbl.cache_info())

@functools.cache
def cube(n):
    return n ** 3


print(cube(2), cube(2), cube.cache_info())


def deco(fn):
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        return fn(*args, **kwargs)

    return wrapper


@deco
def named(a, b=1):
    """documentation"""
    return a + b


print(named.__name__, named.__doc__, named(2, b=3))


class C:
    def __init__(self):
        self.total = 0

    @functools.cached_property
    def value(self):
        self.total += 1
        return self.total * 10


c = C()
print(c.value, c.value, c.total)

print(functools.cmp_to_key(lambda a, b: (a > b) - (a < b))(3) <
      functools.cmp_to_key(lambda a, b: (a > b) - (a < b))(5))
print(sorted([3, 1, 2], key=functools.cmp_to_key(lambda a, b: b - a)))


@functools.singledispatch
def describe(value):
    return "object"


@describe.register(int)
def _(value):
    return "int"


@describe.register(str)
def _(value):
    return "str"


print(describe(1), describe("x"), describe(1.5))
print(int in describe.registry, str in describe.registry)

print(functools.total_ordering.__name__)


@functools.total_ordering
class V:
    def __init__(self, n):
        self.n = n

    def __eq__(self, other):
        return self.n == other.n

    def __lt__(self, other):
        return self.n < other.n


print(V(1) <= V(2), V(2) >= V(2), V(1) > V(2), V(1) != V(1))
print(functools.reduce(lambda a, b: a + b, "abc"))
print(functools.reduce(max, [3, 1, 4, 1, 5]))
try:
    functools.partial(1)
except TypeError as exc:
    print(type(exc).__name__)

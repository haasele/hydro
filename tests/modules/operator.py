import operator

print(operator.add(1, 2), operator.sub(5, 3), operator.mul(4, 6))
print(operator.truediv(7, 2), operator.floordiv(7, 2), operator.mod(7, 3))
print(operator.pow(2, 5), operator.neg(4), operator.pos(-4), operator.abs(-9))
print(operator.lt(1, 2), operator.le(2, 2), operator.eq(1, 1), operator.ne(1, 2))
print(operator.gt(3, 1), operator.ge(1, 3))
print(operator.and_(6, 3), operator.or_(6, 3), operator.xor(6, 3))
print(operator.invert(5), operator.lshift(1, 4), operator.rshift(16, 2))
print(operator.not_(0), operator.not_(1), operator.truth([]), operator.truth([0]))

getter = operator.itemgetter(1)
print(getter([10, 20, 30]))
print(operator.itemgetter(0, 2)([10, 20, 30]))
print(operator.itemgetter("k")({"k": 5}))
get = operator.attrgetter("real")
print(get(3))
print(operator.attrgetter("__class__.__name__")(1))
print(operator.methodcaller("upper")("abc"))
print(operator.methodcaller("replace", "a", "b")("banana"))
print(operator.methodcaller("get", "missing", 0)({}))
print(operator.contains({"a": 1}, "a"))
print(operator.contains("abc", "b"))
print(operator.index(5), operator.length_hint([1, 2, 3]))
print(operator.is_("a", "a"), operator.is_not("a", "b"))
print(operator.concat("ab", "cd"), operator.concat([1], [2]))
print(operator.countOf([1, 2, 1], 1))
print(operator.indexOf([1, 2, 3], 2))

x = [1]
print(operator.iadd(x, [2]), x)
y = 5
print(operator.iadd(y, 3), y)
z = {"a": 1}
d = {}
operator.setitem(d, "k", 9)
print(d)
print(operator.getitem(d, "k"))
print(operator.delitem(d, "k"), d)

try:
    operator.index("x")
except TypeError as exc:
    print(type(exc).__name__)
try:
    operator.truediv(1, 0)
except ZeroDivisionError as exc:
    print(type(exc).__name__)
try:
    operator.itemgetter(5)([1])
except IndexError as exc:
    print(type(exc).__name__)
try:
    operator.attrgetter("nope")(object())
except AttributeError as exc:
    print(type(exc).__name__)
print(operator.add("a", "b"))
print(operator.eq(1, True))
print(operator.length_hint(iter([1, 2])))
print(operator.length_hint([1, 2], 99))

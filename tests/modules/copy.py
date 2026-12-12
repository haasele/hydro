import copy


class Point:
    def __init__(self, x, y):
        self.x, self.y = x, y

    def __eq__(self, other):
        return isinstance(other, Point) and (self.x, self.y) == (other.x, other.y)


p = Point(1, 2)
q = copy.copy(p)
print(q is p, q == p)
print(copy.deepcopy([1, [2, [3]]]))
nested = {"a": [1, 2], "b": {"c": 3}}
shallow = copy.copy(nested)
deep = copy.deepcopy(nested)
print(shallow == nested, shallow is nested, shallow["a"] is nested["a"], deep["a"] is nested["a"])

lst = [[1], [2]]
print(copy.copy(lst)[0] is lst[0], copy.deepcopy(lst)[0] is lst[0])


class WithCopy:
    def __init__(self, value):
        self.value = value

    def __copy__(self):
        return WithCopy(self.value + 1)

    def __deepcopy__(self, memo):
        return WithCopy(self.value * 2)


print(copy.copy(WithCopy(3)).value, copy.deepcopy(WithCopy(3)).value)

memo = {}
original = [1]
memo[id(original)] = "sentinel"
print(copy.deepcopy(original, memo) == original)

recursive = []
recursive.append(recursive)
copied = copy.deepcopy(recursive)
print(copied is copied[0], copied is recursive)

print(copy.copy(1), copy.copy("x"), copy.copy((1, 2)), copy.copy(None))
print(copy.copy({1, 2}) == {1, 2})
print(copy.deepcopy({1: [2, 3]}) == {1: [2, 3]})


class Slots:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a, self.b = a, b


s = copy.deepcopy(Slots(1, 2))
print(s.a, s.b)
print(copy.copy([].__class__) is list)
print(type(copy.deepcopy(Point(1, 2))) is Point)

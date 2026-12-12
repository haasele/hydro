import bisect

data = [1, 3, 3, 5, 7]
print(bisect.bisect_left(data, 3))
print(bisect.bisect_right(data, 3))
print(bisect.bisect(data, 4))
print(bisect.bisect_left(data, 0), bisect.bisect_right(data, 9))
print(bisect.bisect_left(data, 3, 2), bisect.bisect_right(data, 3, 0, 2))
items = [1, 4, 7]
bisect.insort(items, 5)
print(items)
bisect.insort_left(items, 4)
print(items)
bisect.insort_right(items, 4)
print(items)
b = []
bisect.insort(b, 2)
bisect.insort(b, 1)
bisect.insort(b, 3)
print(b)
print(bisect.bisect_left([], 1))
print(bisect.bisect_left(["a", "c"], "b"))
print(bisect.bisect_left([(1, "a"), (2, "b")], (1, "z")))
try:
    bisect.bisect_left([1, 2], "x")
except TypeError as exc:
    print(type(exc).__name__)
try:
    bisect.insort_left([1, 2], "x")
except TypeError as exc:
    print(type(exc).__name__)
print(bisect.bisect_left([0, 0, 0], 0, lo=1, hi=2))

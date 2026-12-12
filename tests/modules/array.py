import array

a = array.array("i", [1, 2, 3])
print(a)
print(a.typecode, a.itemsize, len(a))
print(a[0], a[-1], a[1:])
a.append(4)
a.extend([5, 6])
print(a.tolist())
a.insert(0, 0)
print(a.tolist())
print(a.pop(), a.tolist())
a.remove(3)
print(a.tolist())
print(a.count(4), a.index(4))
a.reverse()
print(a.tolist())
print(a.tobytes().hex())
b = array.array("i")
b.frombytes(a.tobytes())
print(b.tolist() == a.tolist())
print(a.tobytes() == b.tobytes())
b = array.array("H", [1, 2, 3])
print(b.itemsize, b.tolist(), b.tobytes().hex())
b.byteswap()
print(b.tolist())
d = array.array("d", [1.5, -2.0])
print(d.tolist(), d.itemsize)
f = array.array("f", [1.5])
print(f.tolist())
c = array.array("b", [-1, 0, 127])
print(c.tolist(), c.typecode)
u = array.array("u", "hé")
print(u.tolist(), len(u))
print(array.array("i").tolist())
print(array.array("i", range(3)).tolist())
print(a[:2].tolist())
a[0] = 9
a[1:3] = array.array("i", [7, 8])
print(a.tolist())
del a[0]
print(a.tolist())
try:
    array.array("x")
except ValueError as exc:
    print(type(exc).__name__)
try:
    array.array("i", [2**40])
except OverflowError as exc:
    print(type(exc).__name__)
try:
    array.array("i", [1])[5]
except IndexError as exc:
    print(type(exc).__name__)
try:
    array.array("i").pop()
except IndexError as exc:
    print(type(exc).__name__)
print(array.array("B", [255])[0])
print(array.array("q", [-1]).tolist())
print(array.array("i", [1]).__class__.__name__)

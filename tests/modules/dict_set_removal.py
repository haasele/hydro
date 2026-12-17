"""Differential dict/set removal behavior for P22: insertion order of live
elements across deletions and reinsertions, O(1) tombstone removal with
periodic compaction, deterministic views/pop/popitem/clear/copy/update, and
iterator mutation errors."""

import weakref


# --- Dict: deletion of first/middle/last preserves live insertion order
print("-- dict deletion order")
d = {}
for index, key in enumerate(["a", "b", "c", "d", "e"]):
    d[key] = index
print(list(d), list(d.keys()), list(d.values()), list(d.items()), repr(d))
del d["a"]
print(list(d.items()), repr(d))
del d["c"]
print(list(d), list(d.values()))
del d["e"]
print(list(d.items()), len(d))
# Reinsert after delete moves the key to the end; overwrite keeps its slot.
d["a"] = 10
print(list(d.items()))
d["d"] = 30
print(list(d.items()))
print(d.pop("b"), list(d.items()))
print(d.pop("nope", -1))
d["mid"] = 40
print(d.popitem(), list(d.items()))

# --- Dict copy/update/views/clear
print("-- dict copy update views")
base = {"x": 1, "y": 2, "z": 3}
dup = base.copy()
print(dup == base, dup is base, list(dup.items()))
base.update({"y": 20, "w": 4})
print(list(base.items()), list(dup.items()))
keys_view = base.keys()
values_view = base.values()
items_view = base.items()
print(len(keys_view), "x" in keys_view, "w" in keys_view, "q" in keys_view)
print(list(keys_view), list(values_view), list(items_view))
print(len(keys_view), len(values_view), len(items_view))
base.clear()
print(len(base), bool(base), repr(base), len(keys_view), list(keys_view))

# --- Dict: large delete loop crossing the compaction threshold
print("-- dict large deletion")
big = {}
for i in range(200):
    big[i] = i * 10
removed = [i for i in range(200) if i % 5 in (0, 1, 2)]
delete_order = removed[::2] + removed[1::2][::-1]
for key in delete_order:
    del big[key]
expected_keys = [i for i in range(200) if i % 5 in (3, 4)]
print(len(big), list(big) == expected_keys, list(big))
print(0 in big, 3 in big, 198 in big, 199 in big)
for key in removed[:20]:
    big[key] = -key
print(len(big), list(big)[-20:], big[removed[0]] == -removed[0], big[removed[19]] == -removed[19])

# --- Set: no multi-element repr/iteration is ever printed
print("-- set deletion membership")
s = {1, 2, 3, 4, 5}
print(len(s), 3 in s, 6 in s, s == {5, 4, 3, 2, 1}, sorted(s))
s.discard(3)
print(len(s), 3 in s, s == {1, 2, 4, 5}, sorted(s))
s.remove(1)
print(len(s), 1 in s, s == {2, 4, 5}, sorted(s))
s.discard(5)
print(len(s), 5 in s, s == {2, 4}, sorted(s))
s.add(4)
print(len(s), sorted(s), s == {2, 4})
s.add(5)
s.add(1)
print(len(s), s == {1, 2, 4, 5}, sorted(s))
s.discard(99)
print(len(s), sorted(s))

# --- Singleton pop after removals
u = {1, 2, 3}
u.discard(1)
u.discard(2)
print(len(u), u.pop(), len(u), sorted(u))

# --- Set clear/copy/update
c = set()
c.update([3, 1, 2])
c.update({5, 4})
print(len(c), sorted(c), 4 in c, 6 in c)
cp = c.copy()
print(cp == c, cp is c, sorted(cp))
c.clear()
print(len(c), bool(c), sorted(c), len(cp), sorted(cp))

# --- Set algebra results sorted
a = {1, 2, 3}
b = {2, 3, 4}
print(sorted(a | b), sorted(a & b), sorted(a - b), sorted(a ^ b))
print(
    sorted(a.union(b)),
    sorted(a.intersection(b)),
    sorted(a.difference(b)),
    sorted(a.symmetric_difference(b)),
)
a.discard(1)
a.add(5)
print(sorted(a), a == {2, 3, 5})

# --- Set: large discard loop crossing the compaction threshold
print("-- set large deletion")
big_set = set(range(200))
for value in delete_order:
    big_set.discard(value)
expected_set = set(expected_keys)
print(
    len(big_set),
    big_set == expected_set,
    sorted(big_set)[:5],
    sorted(big_set)[-5:],
)
print(0 in big_set, 3 in big_set, 198 in big_set, 199 in big_set)
readd = removed[:20]
for value in readd:
    big_set.add(value)
print(
    len(big_set),
    big_set == expected_set.union(readd),
    sorted(big_set)[:5],
    sorted(big_set)[-5:],
)

# --- Iteration while mutating: size change errors, overwrite is safe
print("-- iteration mutation")
sm = {1, 2, 3}
set_iter = iter(sm)
next(set_iter)
sm.add(4)
try:
    next(set_iter)
    print("no-error")
except RuntimeError as exc:
    print(type(exc).__name__, str(exc))

dm = {"a": 1, "b": 2, "c": 3}
dict_iter = iter(dm)
print(next(dict_iter))
dm["z"] = 4
try:
    next(dict_iter)
    print("no-error")
except RuntimeError as exc:
    print(type(exc).__name__, str(exc))

dov = {"a": 1, "b": 2, "c": 3}
item_iter = iter(dov.items())
print(next(item_iter))
dov["b"] = 20
print(list(item_iter))

key_iter = iter(dov.keys())
print(next(key_iter))
dov["a"] = 100
print(list(key_iter), list(dov.items()))

# --- WeakSet basic membership after discards
print("-- weakset")
ws = weakref.WeakSet()


class T:
    pass


objs = []
for _ in range(10):
    objs.append(T())
for obj in objs:
    ws.add(obj)
print(len(ws), [obj in ws for obj in objs])
for obj in objs[::2]:
    ws.discard(obj)
print(len(ws), [obj in ws for obj in objs])
ws.clear()
print(len(ws), objs[0] in ws)

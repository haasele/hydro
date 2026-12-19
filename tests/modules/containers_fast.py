"""Differential semantics for fast containers and builtin introspection.

The script is self-contained and prints only deterministic output so it can be
compared byte-for-byte against CPython.
"""

import sys

# Running from tests/modules puts sibling test scripts (copy.py, pickle.py,
# collections.py, heapq.py, ...) on sys.path and they would shadow stdlib.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import abc
import collections
import functools
import heapq


def exception_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, "error", type(exc).__name__)
    else:
        print(label, "no-error")


def exception_text(label, fn):
    try:
        value = fn()
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "value", repr(value))


def sorted_items(mapping):
    return sorted(mapping.items(), key=lambda item: repr(item[0]))


# ===========================================================================
# collections.deque
# ===========================================================================

d = collections.deque([1, 2, 3])
d.append(4)
d.appendleft(0)
print("deque ops initial", list(d), len(d))
print("deque ops ends", d.pop(), d.popleft(), list(d))
exception_text("deque empty pop", lambda: collections.deque().pop())
exception_text("deque empty popleft", lambda: collections.deque().popleft())

d = collections.deque([1, 2])
d.extend([3, 4])
print("deque extend", list(d))
d = collections.deque([1, 2])
d.extendleft([3, 4])
print("deque extendleft", list(d))

for index in (-10, -3, -1, 0, 1, 2, 10):
    d = collections.deque([1, 2, 3])
    d.insert(index, 9)
    print("deque insert", index, list(d))
exception_text(
    "deque insert bounded full",
    lambda: collections.deque([1, 2], maxlen=2).insert(0, 9),
)
exception_text(
    "deque insert maxlen0",
    lambda: collections.deque(maxlen=0).insert(0, 9),
)

d = collections.deque([1, 2, 1, 2, 1])
print("deque count", d.count(1), d.count(2), d.count(9), collections.deque().count(1))
print(
    "deque index",
    d.index(1),
    d.index(2, 2),
    d.index(1, 1, 4),
    d.index(2, -3, -1),
    d.index(1, -2),
)
exception_text("deque index missing", lambda: d.index(9))
exception_text("deque index missing bounds", lambda: d.index(9, 1, 3))
exception_text("deque remove missing", lambda: d.remove(9))
removed = collections.deque([1, 2, 1, 3])
removed.remove(1)
print("deque remove first", list(removed))

r = collections.deque([1, 2, 3, 4])
r.rotate()
print("deque rotate default", list(r))
for shift in (1, 2, 5, -1, -2, -5, 0, 1000, -1000):
    r = collections.deque([1, 2, 3, 4])
    r.rotate(shift)
    print("deque rotate", shift, list(r))
r = collections.deque()
r.rotate(3)
print("deque rotate empty", list(r))

bounded = collections.deque([1, 2, 3], maxlen=3)
print("deque bounded initial", list(bounded), bounded.maxlen)
bounded.append(4)
print("deque bounded append", list(bounded), bounded.maxlen)
bounded.appendleft(0)
print("deque bounded appendleft", list(bounded), bounded.maxlen)
bounded.extend([5, 6, 7, 8])
print("deque bounded extend", list(bounded), bounded.maxlen)
bounded.extendleft([1, 2])
print("deque bounded extendleft", list(bounded), bounded.maxlen)
bounded.rotate(1)
print("deque bounded rotate", list(bounded), bounded.maxlen)

zero = collections.deque(maxlen=0)
zero.append(1)
zero.appendleft(2)
zero.extend([3, 4])
zero.extendleft([5, 6])
zero.rotate(2)
zero.reverse()
print("deque maxlen0 ops", list(zero), zero.maxlen, len(zero), zero.count(1))
zero.clear()
print("deque maxlen0 clear", list(zero), zero.maxlen)

exception_type(
    "deque maxlen set",
    lambda: setattr(collections.deque([1]), "maxlen", 2),
)
exception_type(
    "deque maxlen del",
    lambda: delattr(collections.deque([1]), "maxlen"),
)
exception_text("deque getitem high", lambda: collections.deque([1, 2])[2])
exception_text("deque getitem low", lambda: collections.deque([1, 2])[-3])
exception_text("deque getitem str", lambda: collections.deque([1, 2])["x"])
exception_text("deque getitem slice", lambda: collections.deque([1, 2, 3])[1:2])
exception_text(
    "deque setitem high",
    lambda: collections.deque([1, 2]).__setitem__(2, 9),
)
exception_text(
    "deque setitem low",
    lambda: collections.deque([1, 2]).__setitem__(-3, 9),
)
exception_text(
    "deque setitem slice",
    lambda: collections.deque([1, 2, 3]).__setitem__(slice(1, 2), [9]),
)
exception_text(
    "deque delitem high",
    lambda: collections.deque([1, 2]).__delitem__(2),
)
exception_text(
    "deque delitem low",
    lambda: collections.deque([1, 2]).__delitem__(-3),
)
exception_text(
    "deque delitem slice",
    lambda: collections.deque([1, 2, 3]).__delitem__(slice(1, 2)),
)

d = collections.deque([1, 2, 3, 4])
del d[1]
del d[-1]
print("deque delitem valid", list(d))
d[1] = 20
print("deque setitem valid", list(d))

d = collections.deque([1, 2, 3], maxlen=5)
copied = d.copy()
print(
    "deque copy",
    list(copied),
    copied.maxlen,
    copied is d,
    type(copied).__name__,
)
d.clear()
print("deque clear/copy independent", list(d), d.maxlen, list(copied))
rev = collections.deque([1, 2, 3, 4])
print("deque reverse return", rev.reverse(), list(rev))
empty_rev = collections.deque()
print("deque reverse empty", empty_rev.reverse(), list(empty_rev))

a = collections.deque([1, 2])
b = collections.deque([1, 2])
c = collections.deque([1, 3])
print(
    "deque compare",
    a == b,
    a != b,
    a == c,
    a != c,
    a < c,
    a <= c,
    a > c,
    a >= c,
    a <= b,
    a >= b,
    collections.deque([1, 2], maxlen=2) == collections.deque([1, 2]),
)
print("deque compare nondeque", a == [1, 2], a != [1, 2], a == (1, 2))
exception_type("deque compare list lt", lambda: a < [1, 2])
exception_type("deque compare tuple ge", lambda: a >= (1, 2))

add_result = collections.deque([1, 2], maxlen=3) + collections.deque([3, 4])
print("deque add", list(add_result), add_result.maxlen)
add_unbounded = collections.deque([1, 2]) + collections.deque([3, 4])
print("deque add unbounded", list(add_unbounded), add_unbounded.maxlen)
exception_type("deque add list", lambda: collections.deque([1]) + [2])
exception_type("deque add reflected list", lambda: [0] + collections.deque([1]))

for factor in (0, 1, 2, -1, 3):
    mul_result = collections.deque([1, 2], maxlen=3) * factor
    print("deque mul bounded", factor, list(mul_result), mul_result.maxlen)
    rmul_result = factor * collections.deque([1, 2], maxlen=3)
    print("deque rmul bounded", factor, list(rmul_result), rmul_result.maxlen)
print(
    "deque mul unbounded",
    list(collections.deque([1, 2]) * 2),
    list(collections.deque([1, 2]) * 0),
)
exception_type("deque mul str", lambda: collections.deque([1]) * "x")

aug = collections.deque([1, 2], maxlen=3)
alias = aug
aug += [3, 4, 5]
print("deque iadd", list(aug), aug.maxlen, alias is aug)

d = collections.deque([1, 2, 3])
print("deque iter", list(d), list(reversed(d)), tuple(d), sum(d))
it = iter(d)
print("deque iter next", next(it), next(it), next(it))
exception_text("deque iter exhausted", lambda: next(it))
rit = reversed(d)
print("deque reversed next", next(rit), next(rit), next(rit))
exception_text("deque reversed exhausted", lambda: next(rit))


def mutation_probe(label, reverse, mutate):
    d = collections.deque([1, 2, 3, 4])
    it = reversed(d) if reverse else iter(d)
    first = next(it)
    mutate(d)
    try:
        value = next(it)
    except RuntimeError as exc:
        print(label, "error", first, type(exc).__name__, str(exc))
    else:
        print(label, "value", first, value)


mutation_probe("deque mut fwd append", False, lambda x: x.append(9))
mutation_probe("deque mut fwd popleft", False, lambda x: x.popleft())
mutation_probe("deque mut rev append", True, lambda x: x.append(9))
mutation_probe("deque mut rev pop", True, lambda x: x.pop())

d = collections.deque([1, 2, 3])
it = iter(d)
d.append(4)
exception_text("deque mut before first next", lambda: next(it))


class PlainDeque(collections.deque):
    pass


class LoggingDeque(collections.deque):
    def __init__(self, iterable=(), maxlen=None):
        super().__init__(iterable, maxlen)
        self.extra = "kept"
        self.log = []

    def append(self, value):
        self.log.append(value)
        super().append(value)


plain = PlainDeque([1, 2], maxlen=3)
plain.append(3)
plain.appendleft(0)
print(
    "deque subclass plain",
    list(plain),
    plain.maxlen,
    plain.popleft(),
    plain.pop(),
    list(plain),
)
print("deque subclass plain repr", repr(PlainDeque([1, 2], maxlen=3)))

logged = LoggingDeque([1, 2], maxlen=4)
logged.append(3)
logged.appendleft(0)
print(
    "deque subclass override",
    list(logged),
    logged.maxlen,
    logged.extra,
    logged.log,
)
logged.extra = "changed"
print("deque subclass state", logged.extra, hasattr(logged, "extra"))
print(
    "deque subclass operators",
    type(PlainDeque([1]) + collections.deque([2])).__name__,
    type(PlainDeque([1]) * 2).__name__,
    PlainDeque([1, 2]) == collections.deque([1, 2]),
)

print("deque repr empty", repr(collections.deque()))
print("deque repr values", repr(collections.deque([1, "two", [3, 4]])))
print("deque repr bounded", repr(collections.deque([1, 2], maxlen=4)))
print("deque repr maxlen0", repr(collections.deque(maxlen=0)))
print("deque repr nested", repr(collections.deque([collections.deque([1]), 2])))


# ===========================================================================
# collections.Counter
# ===========================================================================

c_from_str = collections.Counter("abracadabra")
print("counter from str", sorted_items(c_from_str), c_from_str["a"], c_from_str["z"])
c_from_list = collections.Counter(["a", "b", "a"])
print("counter from list", sorted_items(c_from_list))
c_from_map = collections.Counter({"x": 2, "y": -1, "z": 0})
print("counter from mapping", sorted_items(c_from_map), c_from_map["missing"])
c_from_kwargs = collections.Counter(a=2, b=-1)
print("counter from kwargs", sorted_items(c_from_kwargs))
print("counter empty", sorted_items(collections.Counter()))
print("counter repr", repr(collections.Counter({"a": 2, "b": 0, "c": -1})))

print("counter missing does not insert", "missing" in c_from_list, c_from_list["missing"])

c = collections.Counter("aab")
c.update("abc")
print("counter update iterable", sorted_items(c))
c.update({"a": 2, "d": 1})
print("counter update mapping", sorted_items(c))
c.update(e=3)
print("counter update kwargs", sorted_items(c))
c.subtract("a")
print("counter subtract iterable", sorted_items(c))
c.subtract({"b": 3, "e": 1})
print("counter subtract mapping", sorted_items(c))
c.subtract(f=1)
print("counter subtract kwargs", sorted_items(c))

e = collections.Counter("aab")
e["negative"] = -2
e["zero"] = 0
e["positive"] = 2
print("counter elements", sorted(e.elements()))
print("counter total", collections.Counter("aab").total())
print("counter total negative", collections.Counter({"a": 2, "b": -1}).total())
print("counter total empty", collections.Counter().total())

ordered = collections.Counter({"a": 4, "b": 3, "c": 2, "d": 1})
print("counter most_common all", ordered.most_common())
print("counter most_common 2", ordered.most_common(2))
print("counter most_common 0", ordered.most_common(0))
print("counter most_common over", ordered.most_common(10))
tied = collections.Counter(["x", "y", "x", "y", "z"])
print("counter most_common tied", tied.most_common())
print("counter most_common tied sorted", sorted(tied.most_common()))

ca = collections.Counter({"a": 1, "b": 2, "c": 0, "d": -1, "e": 3})
cb = collections.Counter({"a": 2, "b": 2, "c": 2, "d": 2, "f": 1})
print("counter add", sorted_items(ca + cb))
print("counter sub", sorted_items(ca - cb))
print("counter and", sorted_items(ca & cb))
print("counter or", sorted_items(ca | cb))
print("counter pos", sorted_items(+ca))
print("counter neg", sorted_items(-ca))
print("counter add zero-neg", sorted_items(
    collections.Counter({"a": 1, "b": -1}) + collections.Counter({"a": 2, "b": 2})
))
print("counter sub drops", sorted_items(
    collections.Counter({"a": 1, "b": 2}) - collections.Counter({"a": 1, "b": 3})
))

print(
    "counter equality",
    collections.Counter({"a": 1, "b": 2}) == collections.Counter({"a": 1, "b": 2}),
    collections.Counter({"a": 1, "b": 2}) == collections.Counter({"a": 1, "b": 3}),
    collections.Counter({"a": 1}) == {"a": 1},
    collections.Counter({"a": 1}) == {"a": 1, "b": 0},
    collections.Counter({"a": 1, "b": 0}) == collections.Counter({"a": 1}),
    collections.Counter({"a": 1}) != {"a": 1},
)

d = collections.Counter({"a": 2, "b": 3, "c": 1})
del d["a"]
print("counter del", sorted_items(d))
print("counter pop", d.pop("b"), sorted_items(d))
print("counter pop default", d.pop("missing", 99), sorted_items(d))
exception_text("counter pop missing", lambda: d.pop("missing"))
print(
    "counter setdefault",
    d.setdefault("d", 5),
    d.setdefault("d", 7),
    sorted_items(d),
)
print("counter get", d.get("c"), d.get("missing"), d.get("missing", 8))
copy_source = collections.Counter({"p": 2, "q": 1})
copy_of = copy_source.copy()
print(
    "counter copy",
    type(copy_of).__name__,
    sorted_items(copy_of),
    copy_of is copy_source,
    copy_of == copy_source,
)
copy_source.clear()
print("counter clear", type(copy_source).__name__, sorted_items(copy_source), sorted_items(copy_of))
popitem_counter = collections.Counter({"first": 1, "second": 2})
print("counter popitem", popitem_counter.popitem(), sorted_items(popitem_counter))

exception_text(
    "counter fromkeys",
    lambda: collections.Counter.fromkeys(["a", "b"]),
)

nonint = collections.Counter({"a": 1.5, "b": 2.5})
print("counter nonint", nonint["a"], nonint["missing"], sorted_items(nonint), nonint.total())
str_count = collections.Counter({"a": "x"})
print("counter str count", str_count["a"], str_count["missing"], sorted_items(str_count))
aug_missing = collections.Counter({"a": 2})
aug_missing["missing"] += 1
print("counter aug missing", sorted_items(aug_missing))


# ===========================================================================
# collections.defaultdict
# ===========================================================================

dd_list = collections.defaultdict(list)
dd_list["x"].append(1)
dd_list["x"].append(2)
print("defaultdict list", dd_list["x"], dd_list["y"], sorted_items(dd_list))
print("defaultdict repr", repr(dd_list))
print("defaultdict repr empty", repr(collections.defaultdict(list)))
dd_int = collections.defaultdict(int)
print("defaultdict int missing", dd_int["m"], sorted_items(dd_int))
dd_int["count"] += 2
print("defaultdict int aug", dd_int["count"], sorted_items(dd_int))
dd_set = collections.defaultdict(set)
dd_set["a"].add(2)
dd_set["a"].add(1)
print(
    "defaultdict set",
    sorted(dd_set["a"]),
    dd_set["empty"] == set(),
    sorted((key, sorted(value)) for key, value in dd_set.items()),
)


class Factory:
    def __init__(self):
        self.calls = 0

    def __call__(self):
        self.calls += 1
        return self.calls * 10


factory = Factory()
dd_custom = collections.defaultdict(factory)
print("defaultdict custom", dd_custom["a"], dd_custom["b"], dd_custom["a"], factory.calls)
dd_custom["existing"] = 99
print("defaultdict custom existing", dd_custom["existing"], factory.calls, sorted_items(dd_custom))

factories = collections.defaultdict(list)
print("defaultdict factory get", factories.default_factory is list)
factories.default_factory = int
print("defaultdict factory set", factories.default_factory is int)
print("defaultdict factory int result", factories["n"])
factories["manual"] = 7
print("defaultdict factory int items", sorted_items(factories))
del factories.default_factory
print("defaultdict factory del", factories.default_factory)
exception_text("defaultdict none missing", lambda: factories["gone"])
factories.default_factory = set
print("defaultdict factory reset", factories.default_factory is set, factories["fresh"] == set())

none_dd = collections.defaultdict(None)
print("defaultdict explicit none", none_dd.default_factory)
exception_text("defaultdict explicit none missing", lambda: none_dd["absent"])
exception_text(
    "defaultdict default none missing",
    lambda: collections.defaultdict()["absent"],
)

info = collections.defaultdict(list, {"a": [1], "b": [2]})
print(
    "defaultdict get/in/iter",
    info.get("a"),
    info.get("missing"),
    info.get("missing", 9),
    "missing" in info,
    "a" in info,
    list(info),
    sorted_items(info),
)
print(
    "defaultdict equality",
    info == {"a": [1], "b": [2]},
    {"a": [1], "b": [2]} == info,
    info == {"a": [1]},
)
print("defaultdict repr populated", repr(collections.defaultdict(list, {"x": [1]})))

constructed_map = collections.defaultdict(list, {"a": [1]}, b=[2])
print("defaultdict construct macro", sorted_items(constructed_map), constructed_map.default_factory is list)
constructed_pairs = collections.defaultdict(int, [("x", 1), ("y", 2)])
print("defaultdict construct pairs", sorted_items(constructed_pairs))
constructed_kwargs = collections.defaultdict(int, a=5, b=6)
print("defaultdict construct kwargs", sorted_items(constructed_kwargs))


class LoggingDefaultDict(collections.defaultdict):
    def __init__(self):
        super().__init__(list)
        self.missing_calls = []

    def __missing__(self, key):
        self.missing_calls.append(key)
        value = ["computed", key]
        self[key] = value
        return value


sub_default = LoggingDefaultDict()
first = sub_default["k"]
print("defaultdict subclass missing", first, sorted_items(sub_default), sub_default.missing_calls)
print("defaultdict subclass existing", sub_default["k"], sub_default.missing_calls)


class SuperDefaultDict(collections.defaultdict):
    def __init__(self):
        super().__init__(list)
        self.missing_calls = []

    def __missing__(self, key):
        self.missing_calls.append(key)
        return super().__missing__(key)


super_default = SuperDefaultDict()
print("defaultdict subclass super missing", super_default["s"], sorted_items(super_default), super_default.missing_calls)


class NoStoreDefaultDict(collections.defaultdict):
    def __init__(self):
        super().__init__(list)
        self.missing_calls = 0

    def __missing__(self, key):
        self.missing_calls += 1
        return ("nostore", key, self.missing_calls)


nostore = NoStoreDefaultDict()
print("defaultdict subclass nostore first", nostore["n"], sorted_items(nostore), nostore.missing_calls)
print("defaultdict subclass nostore second", nostore["n"], sorted_items(nostore), nostore.missing_calls)

dd_mut = collections.defaultdict(list, [("b", 1), ("a", 2)])
it = iter(dd_mut)
print("defaultdict iter first", next(it))
dd_mut["c"] = 3
exception_text("defaultdict mutation", lambda: next(it))

dd_update = collections.defaultdict(list, [("b", 1), ("a", 2)])
it2 = iter(dd_update)
print("defaultdict update existing first", next(it2))
dd_update["b"] = [9]
print("defaultdict update existing rest", next(it2), list(it2))

copy_src = collections.defaultdict(list, {"x": [1]})
copy_dd = copy_src.copy()
print(
    "defaultdict copy",
    type(copy_dd).__name__,
    copy_dd == copy_src,
    copy_dd is copy_src,
    copy_dd.default_factory is list,
    copy_dd["x"] is copy_src["x"],
)
copy_dd["new"].append(2)
copy_src["own"].append(3)
print("defaultdict copy independent", sorted_items(copy_src), sorted_items(copy_dd))


# ===========================================================================
# heapq
# ===========================================================================

def min_heap_ok(heap):
    return all(heap[(index - 1) // 2] <= heap[index] for index in range(1, len(heap)))


def max_heap_ok(heap):
    return all(heap[(index - 1) // 2] >= heap[index] for index in range(1, len(heap)))


def drain_min(heap):
    out = []
    while heap:
        out.append(heapq.heappop(heap))
    return out


def drain_max(heap):
    out = []
    while heap:
        out.append(heapq.heappop_max(heap))
    return out


h = [5, 1, 3, 2]
print("heapify return", heapq.heapify(h) is None, min_heap_ok(h), len(h))
print("heapify drain", drain_min(h))

h = []
for value in [5, 1, 3, 2]:
    print("heappush return", heapq.heappush(h, value) is None)
print("heappush property", min_heap_ok(h), drain_min(h))

h = [3, 1, 2]
heapq.heapify(h)
print("heapreplace return", heapq.heapreplace(h, 0), min_heap_ok(h), drain_min(h))

h = [3, 1, 2]
heapq.heapify(h)
print("heappushpop smaller", heapq.heappushpop(h, 0), min_heap_ok(h), drain_min(h))
h = [3, 1, 2]
heapq.heapify(h)
print("heappushpop larger", heapq.heappushpop(h, 9), min_heap_ok(h), drain_min(h))
print("heappushpop empty", heapq.heappushpop([], 7))
exception_type("heappop empty", lambda: heapq.heappop([]))
exception_type("heapreplace empty", lambda: heapq.heapreplace([], 1))

h = [5, 1, 3, 2]
print("heapify_max return", heapq.heapify_max(h) is None, max_heap_ok(h), len(h))
print("heapify_max drain", drain_max(h))

h = []
for value in [5, 1, 3, 2]:
    print("heappush_max return", heapq.heappush_max(h, value) is None)
print("heappush_max property", max_heap_ok(h), drain_max(h))

h = [3, 1, 2]
heapq.heapify_max(h)
print("heapreplace_max return", heapq.heapreplace_max(h, 0), max_heap_ok(h), drain_max(h))

h = []
heapq.heappush_max(h, 2)
heapq.heappush_max(h, 8)
print("heappushpop_max smaller", heapq.heappushpop_max(h, 5), max_heap_ok(h), drain_max(h))
h = []
heapq.heappush_max(h, 2)
heapq.heappush_max(h, 8)
print("heappushpop_max larger", heapq.heappushpop_max(h, 9), max_heap_ok(h), drain_max(h))
print("heappushpop_max empty", heapq.heappushpop_max([], 7))
exception_type("heappop_max empty", lambda: heapq.heappop_max([]))
exception_type("heapreplace_max empty", lambda: heapq.heapreplace_max([], 1))

for label, values in (
    ("ints", [5, 1, 3, 2, 4]),
    ("floats", [2.5, -1.5, 3.25, 0.0]),
    ("strs", ["pear", "apple", "orange", "banana"]),
    ("tuple ints", [(2, 1), (1, 3), (2, 0)]),
    ("tuple strs", [("b", "x"), ("a", "z"), ("b", "a")]),
    ("tuple floats", [(1.5, 2.5), (1.5, 1.0), (0.5, 9.0)]),
    ("mixed numeric bool", [5, 1.5, 2, False, 4.25, True]),
):
    heap = values[:]
    heapq.heapify(heap)
    print("heap min", label, min_heap_ok(heap), drain_min(heap))
    max_heap = values[:]
    heapq.heapify_max(max_heap)
    print("heap max", label, max_heap_ok(max_heap), drain_max(max_heap))

print("nlargest", heapq.nlargest(3, [5, 1, 9, 3, 7]))
print("nsmallest", heapq.nsmallest(3, [5, 1, 9, 3, 7]))
print("nlargest zero/over", heapq.nlargest(0, [1, 2]), heapq.nlargest(5, [1, 2]))
print("nsmallest zero/over", heapq.nsmallest(0, [1, 2]), heapq.nsmallest(5, [1, 2]))
print("nlargest empty", heapq.nlargest(3, []), heapq.nsmallest(3, []))
print("nlargest key", heapq.nlargest(2, ["a", "bbb", "cc", "dddd"], key=len))
print("nsmallest key", heapq.nsmallest(2, ["a", "bbb", "cc", "dddd"], key=len))
print("nsmallest key neg", heapq.nsmallest(2, [3, 1, 2], key=lambda x: -x))
print("nlargest tuples", heapq.nlargest(3, [(1, "a"), (2, "b"), (2, "a"), (1, "b")]))
print("nsmallest tuples", heapq.nsmallest(3, [(1, "a"), (2, "b"), (2, "a"), (1, "b")]))
tie_words = ["aa", "bb", "c", "dd", "e"]
print("nlargest key tie sorted", sorted(heapq.nlargest(3, tie_words, key=len)))
print("nsmallest key tie sorted", sorted(heapq.nsmallest(2, tie_words, key=len)))

print("merge basic", list(heapq.merge([1, 3, 5], [2, 4, 6])))
print("merge three", list(heapq.merge([1, 3, 5], [2, 4, 6, 7], [0])))
print("merge reverse", list(heapq.merge([5, 3, 1], [6, 4, 2], reverse=True)))
print("merge key", list(heapq.merge(["a", "c"], ["b"], key=lambda s: s.upper())))
print("merge empty", list(heapq.merge()))

exception_type("heapify uncomparable", lambda: heapq.heapify([1, "x"]))
exception_type("heappush uncomparable", lambda: heapq.heappush(["a"], 1))
exception_type("heappush_max uncomparable", lambda: heapq.heappush_max([1], "x"))
exception_type(
    "heapify tuple uncomparable",
    lambda: heapq.heapify([(1, 2), (1, "x")]),
)


# ===========================================================================
# Builtin introspection: isinstance / issubclass
# ===========================================================================

class Animal:
    pass


class Mammal(Animal):
    pass


class Dog(Mammal):
    pass


print(
    "isinstance chain",
    isinstance(Dog(), Dog),
    isinstance(Dog(), Mammal),
    isinstance(Dog(), Animal),
    isinstance(Dog(), object),
    isinstance(Animal(), Dog),
)
print(
    "isinstance tuple",
    isinstance(1, (str, int)),
    isinstance("x", (int, (str, float))),
    isinstance(1, ()),
    isinstance(1, (str, float)),
)
print(
    "isinstance none",
    isinstance(None, type(None)),
    isinstance(0, type(None)),
    isinstance(Dog(), (Dog, int)),
)
print(
    "isinstance builtins",
    isinstance(1, int),
    isinstance(True, int),
    isinstance("x", str),
    isinstance([], (list, tuple)),
    isinstance({}, dict),
    isinstance(1.0, float),
    isinstance(b"x", bytes),
)
print(
    "isinstance exceptions",
    isinstance(KeyError(), LookupError),
    isinstance(KeyError(), Exception),
    isinstance(KeyError(), BaseException),
    isinstance(ValueError(), LookupError),
)
exception_text("isinstance invalid int target", lambda: isinstance(1, 2))
exception_text("isinstance invalid none target", lambda: isinstance(1, None))
exception_text("isinstance invalid tuple target", lambda: isinstance(1, (str, 2)))
print("isinstance partial tuple", isinstance(1, (int, None)))


class Marker(abc.ABC):
    pass


class Registered:
    pass


class RegisteredSub(Registered):
    pass


Marker.register(Registered)
print(
    "abc isinstance",
    isinstance(Registered(), Marker),
    isinstance(RegisteredSub(), Marker),
    isinstance(object(), Marker),
)
print(
    "abc issubclass",
    issubclass(Registered, Marker),
    issubclass(RegisteredSub, Marker),
    issubclass(str, Marker),
    issubclass(int, Marker),
)


class PositiveMeta(type):
    def __instancecheck__(cls, instance):
        return isinstance(instance, int) and instance > 0


class Positive(metaclass=PositiveMeta):
    pass


print(
    "metaclass instancecheck",
    isinstance(3, Positive),
    isinstance(0, Positive),
    isinstance(-1, Positive),
    isinstance("3", Positive),
    isinstance(True, Positive),
)

print(
    "issubclass basic",
    issubclass(Dog, Animal),
    issubclass(Mammal, Mammal),
    issubclass(Animal, Dog),
    issubclass(bool, int),
    issubclass(int, object),
)
print(
    "issubclass tuple",
    issubclass(bool, (str, int)),
    issubclass(KeyError, (LookupError,)),
    issubclass(str, (int, (float, str))),
    issubclass(int, ()),
)
exception_text("issubclass arg1 nonclass", lambda: issubclass(1, int))
exception_text("issubclass arg2 int", lambda: issubclass(int, 2))
exception_text("issubclass arg2 none", lambda: issubclass(int, None))
exception_text("issubclass arg2 bad tuple", lambda: issubclass(int, (str, None)))
print("issubclass match before bad tuple", issubclass(int, (int, None)))


# ===========================================================================
# Builtin introspection: getattr / hasattr / setattr
# ===========================================================================

class Plain:
    pass


plain = Plain()
plain.value = 10
print(
    "getattr basic",
    getattr(plain, "value"),
    getattr(plain, "value", 99),
    getattr(plain, "missing", 42),
)
exception_text("getattr missing", lambda: getattr(plain, "missing"))
dynamic_name = "value"
dynamic_missing = "missing"
print(
    "getattr dynamic",
    getattr(plain, dynamic_name),
    getattr(plain, dynamic_missing, "dynamic-default"),
)
bad_name = [2][0]
exception_text("getattr nonstring", lambda: getattr(plain, bad_name))
exception_text("getattr nonstring default", lambda: getattr(plain, bad_name, 0))


class GetattrTarget:
    def __init__(self):
        self.value = 10

    @property
    def prop(self):
        return 7

    @property
    def prop_missing(self):
        raise AttributeError("prop missing")

    @property
    def prop_error(self):
        raise ValueError("prop error")

    def method(self):
        return 5

    def __getattr__(self, name):
        if name == "fallback":
            return 20
        if name == "fallback_missing":
            raise AttributeError("fallback missing")
        if name == "fallback_error":
            raise KeyError("fallback error")
        raise AttributeError("unknown attribute " + name)


target = GetattrTarget()
print(
    "getattr property/fallback",
    getattr(target, "prop"),
    getattr(target, "value"),
    getattr(target, "method")(),
    getattr(target, "fallback"),
    getattr(target, "missing", "default-through-getattr"),
)
exception_text("getattr property missing", lambda: getattr(target, "prop_missing"))
print(
    "getattr property missing default",
    getattr(target, "prop_missing", "prop-default"),
)
exception_text("getattr property error default", lambda: getattr(target, "prop_error", "default"))
exception_text("getattr fallback missing", lambda: getattr(target, "fallback_missing"))
print(
    "getattr fallback missing default",
    getattr(target, "fallback_missing", "fallback-default"),
)
exception_text("getattr fallback error default", lambda: getattr(target, "fallback_error", "default"))
exception_text("getattr unknown", lambda: getattr(target, "unknown"))


class GetattributeTarget:
    def __getattribute__(self, name):
        if name == "hidden":
            raise AttributeError("hidden attribute")
        return "value:" + name


hook = GetattributeTarget()
print(
    "getattr getattribute",
    getattr(hook, "shown"),
    getattr(hook, "hidden", "hidden-default"),
)
exception_text("getattr getattribute missing", lambda: getattr(hook, "hidden"))

print(
    "hasattr basic",
    hasattr(plain, "value"),
    hasattr(plain, "missing"),
    hasattr(target, "fallback"),
    hasattr(target, "prop"),
)
dyn_has = "value"
print("hasattr dynamic", hasattr(plain, dyn_has), hasattr(plain, "dynamic_missing"))
exception_text("hasattr nonstring", lambda: hasattr(plain, bad_name))
print(
    "hasattr property/fallback",
    hasattr(target, "prop_missing"),
    hasattr(target, "fallback_missing"),
)
exception_text("hasattr property error", lambda: hasattr(target, "prop_error"))
exception_text("hasattr fallback error", lambda: hasattr(target, "fallback_error"))


class SetTarget:
    def __init__(self):
        self._x = 0

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, value):
        self._x = value * 2

    @property
    def readonly(self):
        return 1


set_target = SetTarget()
print("setattr property setter return", setattr(set_target, "x", 5), set_target.x)
setattr(set_target, "new", 7)
print("setattr new", set_target.new, hasattr(set_target, "new"))
setattr(set_target, "new", 8)
print("setattr existing", set_target.new)
print("setattr class", setattr(Plain, "tag", 9), Plain.tag, Plain().tag)
exception_text("setattr readonly property", lambda: setattr(set_target, "readonly", 2))
exception_text("setattr immutable class", lambda: setattr(int, "x", 1))
exception_text("setattr class assignment", lambda: setattr(1, "__class__", str))
exception_text("setattr nonstring", lambda: setattr(set_target, bad_name, 3))
exception_text("setattr nonstring value ok", lambda: setattr(set_target, "x", 3))


# ===========================================================================
# Builtin introspection: len / callable
# ===========================================================================

print(
    "len containers",
    len([1, 2, 3]),
    len((1,)),
    len("abcd"),
    len({"a": 1, "b": 2}),
    len({1, 2, 3}),
    len(range(5)),
    len(b"abc"),
    len(bytearray(b"xy")),
)


class BaseLen:
    def __len__(self):
        return 3


class SubLen(BaseLen):
    def __len__(self):
        return 5


class InheritLen(BaseLen):
    pass


print("len custom", len(BaseLen()), len(SubLen()), len(InheritLen()))


class NegativeLen:
    def __len__(self):
        return -1


class StringLen:
    def __len__(self):
        return "x"


class FloatLen:
    def __len__(self):
        return 2.0


exception_text("len negative", lambda: len(NegativeLen()))
exception_text("len nonint str", lambda: len(StringLen()))
exception_text("len nonint float", lambda: len(FloatLen()))
exception_text("len nonsized object", lambda: len(object()))
exception_text("len nonsized int", lambda: len(1))
print("len empty", len([]), len(()), len(""), len({}), len(set()), len(range(0)))


def plain_function():
    return 1


class CallableClass:
    def __call__(self):
        return "called"


class BaseCallable:
    def __call__(self):
        return "base-called"


class InheritCallable(BaseCallable):
    pass


class NotCallable:
    pass


partial_function = functools.partial(plain_function)
print(
    "callable values",
    callable(plain_function),
    callable(lambda: 1),
    callable(CallableClass),
    callable(CallableClass()),
    callable(InheritCallable()),
    callable(len),
    callable([].append),
    callable(type),
    callable(collections),
    callable(NotCallable()),
    callable(NotCallable),
    callable(1),
    callable("x"),
    callable(None),
    callable(partial_function),
)
print(
    "callable invoke",
    CallableClass()(),
    InheritCallable()(),
    partial_function(),
)


# ===========================================================================
# Repeated container/attribute workload (also exercises GC paths externally)
# ===========================================================================

workload_total = 0
for step in range(25):
    work_deque = collections.deque(maxlen=5)
    for inner in range(step % 7 + 1):
        work_deque.append(inner + step)
        if inner % 2:
            work_deque.appendleft(-inner)
    work_deque.rotate(step % 3)
    workload_total += sum(work_deque)

    work_counter = collections.Counter([str(value % 4) for value in work_deque])
    work_counter.update({"extra": step % 2})
    workload_total += work_counter.total()

    work_default = collections.defaultdict(list)
    for value in work_deque:
        work_default[value % 3].append(value)
    workload_total += len(work_default)

    work_heap = list(work_deque)
    heapq.heapify(work_heap)
    while work_heap:
        workload_total += heapq.heappop(work_heap)

    work_lookup = collections.defaultdict(int, {"a": 1, "b": 2})
    work_lookup["a"] += 1
    workload_total += len(work_lookup)
    workload_total += int(hasattr(work_deque, "maxlen"))
    workload_total += int(callable(work_deque))
    workload_total += int(isinstance(work_counter, dict))
    workload_total += len(str(work_lookup.default_factory is int))

print("workload total", workload_total)

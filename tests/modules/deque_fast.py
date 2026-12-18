"""Differential semantics for the fast native ``collections.deque`` path.

The script prints deterministic output only: no addresses, ids, or reprs of
internal iterator objects. Under CPython 3.14.9 it is the expected baseline;
Hydro must match its stdout byte-for-byte.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# copy.py and pickle.py are test scripts; drop it and avoid static imports so
# stdlib modules import instead of the siblings.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import collections
import importlib
copy = importlib.import_module("co" + "py")
pickle = importlib.import_module("pic" + "kle")


class PlainDeque(collections.deque):
    pass


class InitDeque(collections.deque):
    def __init__(self, iterable=(), maxlen=None):
        super().__init__(iterable, maxlen)
        self.tag = "super"
        self.extra = 123


class NoSuperDeque(collections.deque):
    def __init__(self):
        self.tag = "nosuper"


def exception_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__)
    else:
        print(label, "no-error")


def exception_text(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__, str(exc))
    else:
        print(label, "no-error")


def setitem_at_bad_index(index):
    d = collections.deque([1, 2])
    d[index] = 9


def delete_at_bad_index(index):
    d = collections.deque([1, 2])
    del d[index]


def getitem_slice():
    return collections.deque([1, 2, 3])[1:2]


def delete_slice():
    d = collections.deque([1, 2, 3])
    del d[1:2]


def setitem_slice():
    d = collections.deque([1, 2, 3])
    d[1:2] = [9]


def report_reduce(label, d):
    r = d.__reduce__()
    print(label, "callable", r[0] is collections.deque, r[0].__name__)
    print(label, "args", r[1])
    print(label, "state-none", r[2] is None)
    print(label, "items", list(r[3]))


def mutation_probe(label, reverse, mutate):
    d = collections.deque([1, 2, 3, 4])
    it = reversed(d) if reverse else iter(d)
    print(label, "first", next(it))
    mutate(d)
    try:
        print(label, "next", next(it))
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))


# --- repr: empty, bounded/unbounded, nested, self-reference -----------------
print("repr empty", repr(collections.deque()))
print("repr empty bounded", repr(collections.deque(maxlen=3)))
print("repr values", repr(collections.deque([1, "two", [3, 4]])))
print("repr bounded", repr(collections.deque([1, 2, 3], maxlen=5)))
print("repr maxlen0", repr(collections.deque(maxlen=0)))
print("repr nested", repr(collections.deque([collections.deque([1]), 2])))
self_ref = collections.deque([1, 2])
self_ref.append(self_ref)
print("repr self", repr(self_ref))
bounded_self = collections.deque([1], maxlen=2)
bounded_self.appendleft(bounded_self)
print("repr bounded self", repr(bounded_self))

# --- equality and ordering, including nested deques and non-deques ----------
a = collections.deque([1, 2])
b = collections.deque([1, 2])
c = collections.deque([1, 3])
print("cmp eq", a == b, a != b, a == c, a != c)
print("cmp eq bounded", collections.deque([1, 2], maxlen=2) == collections.deque([1, 2]))
print(
    "cmp eq nondeque",
    a == [1, 2],
    a != [1, 2],
    [1, 2] == a,
    a == (1, 2),
    a == range(2),
    a == "12",
    a == None,
)
short = collections.deque([1])
longer = collections.deque([1, 2])
empty = collections.deque()
print("cmp order", a < c, a <= c, a > c, a >= c, a < b, a <= b, a > b, a >= b)
print(
    "cmp order prefix",
    short < longer,
    short <= longer,
    longer > short,
    longer >= short,
    empty < short,
    empty <= empty,
    empty > empty,
    empty >= empty,
)
nested_left = collections.deque([collections.deque([1, 2]), [3]])
nested_right = collections.deque([collections.deque([1, 2]), [3]])
nested_other = collections.deque([collections.deque([1, 4]), [3]])
print(
    "cmp nested",
    nested_left == nested_right,
    nested_left != nested_right,
    nested_left == nested_other,
    nested_left < nested_other,
    nested_left == collections.deque([[1, 2], [3]]),
)
exception_type("cmp list lt", lambda: a < [1, 2])
exception_type("cmp list le", lambda: a <= [1, 2])
exception_type("cmp list gt", lambda: a > [1, 2])
exception_type("cmp list ge", lambda: a >= [1, 2])
exception_type("cmp tuple lt", lambda: a < (1, 2))
exception_type("cmp reflected gt", lambda: [1, 2] > a)

# --- copy, deepcopy, pickle and __reduce__ ----------------------------------
base = collections.deque([1, [2, 3], {"k": "v"}], maxlen=4)
shallow = copy.copy(base)
via_method = base.copy()
deep = copy.deepcopy(base)
print(
    "copy shallow",
    list(shallow),
    shallow.maxlen,
    shallow is base,
    shallow[1] is base[1],
    shallow[2] is base[2],
)
print(
    "copy method",
    list(via_method),
    via_method.maxlen,
    via_method is base,
    via_method[1] is base[1],
)
print(
    "deepcopy",
    list(deep),
    deep.maxlen,
    deep is base,
    deep[1] is base[1],
    deep[1] == base[1],
    deep[2] is base[2],
    deep == base,
)

nested = collections.deque([[1], {"a": [2]}], maxlen=3)
nested_shallow = copy.copy(nested)
nested_deep = copy.deepcopy(nested)
print(
    "copy nested",
    list(nested_shallow),
    nested_shallow.maxlen,
    nested_shallow is nested,
    nested_shallow[0] is nested[0],
    nested_shallow[1] is nested[1],
)
print(
    "deepcopy nested",
    list(nested_deep),
    nested_deep.maxlen,
    nested_deep is nested,
    nested_deep[0] is nested[0],
    nested_deep[0] == nested[0],
    nested_deep[1] is nested[1],
    nested_deep[1]["a"] is nested[1]["a"],
)
nested_shallow[0].append(9)
print("copy nested shared", list(nested), list(nested_shallow))
nested_deep[0].append(8)
print("deepcopy nested separate", list(nested), list(nested_deep))

plain = PlainDeque([1, [2]], maxlen=3)
plain_shallow = copy.copy(plain)
plain_method = plain.copy()
plain_deep = copy.deepcopy(plain)
print(
    "subclass copy types",
    type(plain_shallow).__name__,
    type(plain_method).__name__,
    type(plain_deep).__name__,
)
print(
    "subclass copy values",
    list(plain_shallow),
    plain_shallow.maxlen,
    list(plain_method),
    plain_method.maxlen,
    list(plain_deep),
    plain_deep.maxlen,
)
print(
    "subclass copy identity",
    plain_shallow is plain,
    plain_method is plain,
    plain_deep is plain,
    plain_shallow[1] is plain[1],
    plain_method[1] is plain[1],
    plain_deep[1] is plain[1],
    plain_deep[1] == plain[1],
)

for protocol in (0, 2, 4):
    for label, original in (
        ("pickle unbounded", collections.deque([1, "two", [3]])),
        ("pickle bounded", collections.deque([1, 2, 3], maxlen=2)),
        ("pickle maxlen0", collections.deque(maxlen=0)),
        ("pickle subclass unbounded", PlainDeque([1, 2])),
        ("pickle subclass bounded", PlainDeque([1, 2], maxlen=3)),
    ):
        loaded = pickle.loads(pickle.dumps(original, protocol))
        print(
            label,
            protocol,
            type(loaded).__name__,
            list(loaded),
            loaded.maxlen,
            loaded == original,
            loaded is original,
        )

report_reduce("reduce unbounded", collections.deque([1, 2]))
report_reduce("reduce bounded", collections.deque([1, 2], maxlen=3))
report_reduce("reduce maxlen0", collections.deque(maxlen=0))
report_reduce("reduce subclass unbounded", PlainDeque([1, 2]))
report_reduce("reduce subclass bounded", PlainDeque([1, 2], maxlen=4))

# --- maxlen, attributes, and custom subclass initializers --------------------
plain_attr = PlainDeque([1, 2, 3], maxlen=5)
print(
    "maxlen values",
    collections.deque([1, 2, 3]).maxlen,
    collections.deque([1, 2], maxlen=4).maxlen,
    collections.deque(maxlen=0).maxlen,
    plain_attr.maxlen,
)
exception_type("maxlen set deque", lambda: setattr(collections.deque([1]), "maxlen", 2))
exception_type("maxlen del deque", lambda: delattr(collections.deque([1]), "maxlen"))
exception_type("maxlen set subclass", lambda: setattr(plain_attr, "maxlen", 2))
exception_type("maxlen del subclass", lambda: delattr(plain_attr, "maxlen"))
exception_type("attr set deque", lambda: setattr(collections.deque([1]), "extra", 1))
exception_type("attr del deque missing", lambda: delattr(collections.deque([1]), "missing"))
plain_attr.extra = "kept"
plain_attr.append(4)
print("subclass extra", plain_attr.extra, plain_attr.maxlen, list(plain_attr), len(plain_attr))
print("subclass popleft", plain_attr.popleft(), plain_attr.extra, plain_attr.maxlen, list(plain_attr))
delattr(plain_attr, "extra")
print("subclass extra deleted", hasattr(plain_attr, "extra"))

initialized = InitDeque([1, 2], maxlen=3)
print(
    "init super initial",
    type(initialized).__name__,
    list(initialized),
    initialized.maxlen,
    initialized.tag,
    initialized.extra,
)
initialized.append(3)
initialized.appendleft(0)
print(
    "init super append",
    list(initialized),
    len(initialized),
    initialized.maxlen,
    initialized.tag,
    initialized.extra,
)
print("init super popleft", initialized.popleft(), list(initialized), initialized.maxlen)

no_super = NoSuperDeque()
print(
    "init no-super initial",
    type(no_super).__name__,
    list(no_super),
    len(no_super),
    no_super.maxlen,
    no_super.tag,
)
no_super.append(5)
no_super.appendleft(1)
print(
    "init no-super append",
    list(no_super),
    len(no_super),
    no_super.maxlen,
    no_super.tag,
)
print("init no-super popleft", no_super.popleft(), list(no_super), len(no_super), no_super.maxlen)

# --- bounded eviction, insert, rotate, clear ---------------------------------
bounded = collections.deque([1, 2, 3], maxlen=3)
bounded.append(4)
print("bounded append", list(bounded), bounded.maxlen)
bounded.appendleft(0)
print("bounded appendleft", list(bounded), bounded.maxlen)
bounded.extend([5, 6, 7])
print("bounded extend", list(bounded), bounded.maxlen)
bounded.extendleft([8, 9, 10])
print("bounded extendleft", list(bounded), bounded.maxlen)
bounded.rotate(1)
print("bounded rotate", list(bounded), bounded.maxlen)
bounded.rotate(-2)
print("bounded rotate neg", list(bounded), bounded.maxlen)
bounded.clear()
print("bounded clear", list(bounded), bounded.maxlen)

zero = collections.deque(maxlen=0)
zero.append(1)
zero.appendleft(2)
zero.extend([3, 4])
zero.extendleft([5, 6])
zero.rotate(3)
zero.reverse()
print("maxlen0 ops", list(zero), zero.maxlen, len(zero), zero.count(1), 1 in zero)
zero.clear()
print("maxlen0 clear", list(zero), zero.maxlen)

for index in (-10, -3, -1, 0, 1, 2, 10):
    d = collections.deque([1, 2, 3])
    d.insert(index, 9)
    print("insert", index, list(d))

bounded_insert = collections.deque([1, 2], maxlen=3)
bounded_insert.insert(-1, 9)
print("bounded insert ok", list(bounded_insert), bounded_insert.maxlen)

r = collections.deque([1, 2, 3])
r.rotate()
print("rotate default", list(r))
for shift in (1, 2, -1, -6, 0, 1000, -1000):
    r = collections.deque([1, 2, 3, 4])
    r.rotate(shift)
    print("rotate", shift, list(r))
r = collections.deque()
r.rotate(5)
print("rotate empty", list(r))
r = collections.deque([1])
r.rotate(5)
print("rotate single", list(r))
r = collections.deque([1, 2, 3], maxlen=3)
r.rotate(1)
print("rotate bounded", list(r), r.maxlen)

r = collections.deque([1, 2, 3, 4])
print("reverse", r.reverse(), list(r))
r = collections.deque()
print("reverse empty", r.reverse(), list(r))
r = collections.deque([7])
print("reverse single", r.reverse(), list(r))
r = collections.deque([1, 2, 3], maxlen=3)
print("reverse bounded", r.reverse(), list(r), r.maxlen)

# --- error messages: IndexError/ValueError and slicing TypeError -------------
exception_text("error popleft empty", lambda: collections.deque().popleft())
exception_text("error pop empty", lambda: collections.deque().pop())
exception_text("error getitem high", lambda: collections.deque([1, 2])[2])
exception_text("error getitem low", lambda: collections.deque([1, 2])[-3])
exception_text("error setitem high", lambda: setitem_at_bad_index(2))
exception_text("error setitem low", lambda: setitem_at_bad_index(-3))
exception_text("error delitem high", lambda: delete_at_bad_index(2))
exception_text("error delitem low", lambda: delete_at_bad_index(-3))
exception_text("error remove missing", lambda: collections.deque([1, 2]).remove(9))
exception_text("error index missing", lambda: collections.deque([1, 2]).index(9))
exception_text("error index missing bounds", lambda: collections.deque([1, 2]).index(9, 1, 2))
exception_text("error insert full 0", lambda: collections.deque([1, 2], maxlen=2).insert(0, 9))
exception_text("error insert full end", lambda: collections.deque([1, 2], maxlen=2).insert(9, 9))
exception_text("error insert full maxlen0", lambda: collections.deque(maxlen=0).insert(0, 9))
exception_text("error slicing getitem", getitem_slice)
exception_text("error slicing delitem", delete_slice)
exception_text("error slicing setitem", setitem_slice)

# --- contains/count/index/remove/extend/pop/setitem/delitem/clear ------------
d = collections.deque([1, 2, 1, 2, 1])
print(
    "ops contains",
    2 in d,
    9 in d,
    d.__contains__(1),
    d.__contains__(9),
    9 in collections.deque(),
)
print("ops count", d.count(1), d.count(2), d.count(9), collections.deque().count(1))
print(
    "ops index",
    d.index(1),
    d.index(2),
    d.index(1, 2),
    d.index(1, -4),
    d.index(1, -4, -1),
    d.index(2, 2),
    d.index(1, 0, 100),
)
exception_text("ops index missing", lambda: d.index(9))
exception_text("ops index missing bounds", lambda: d.index(9, 1, 3))
exception_text("ops index empty range", lambda: d.index(1, 4, 2))

d = collections.deque([1, 2, 1, 3])
print("ops remove", d.remove(1), list(d))

d = collections.deque([1, 2, 3])
print("ops pop popleft", d.pop(), d.popleft(), list(d))
d = collections.deque([1, 2, 3], maxlen=3)
print("ops pop bounded", d.pop(), list(d), d.maxlen)
d.appendleft(0)
print("ops appendleft bounded", list(d), d.maxlen)

d = collections.deque([1, 2, 3, 4])
d[1] = 20
d[-1] = 40
print("ops setitem", list(d))
del d[0]
print("ops delitem first", list(d))
del d[-2]
print("ops delitem negative", list(d))
d = collections.deque([1, 2])
d.appendleft(0)
d.popleft()
d[0] = 9
print("ops setitem after popleft", list(d))

d = collections.deque([1, 2])
d.extend([3, 4])
print("ops extend", list(d))
d = collections.deque([1, 2])
d.extendleft([3, 4])
print("ops extendleft", list(d))
d = collections.deque([1, 2])
d.extend(d)
print("ops extend self", list(d))
d = collections.deque([1, 2])
d.extendleft(d)
print("ops extendleft self", list(d))
for maxlen in (2, 3, 5):
    d = collections.deque([1, 2], maxlen=maxlen)
    d.extend(d)
    print("ops extend self bounded", maxlen, list(d), d.maxlen)
for maxlen in (2, 3, 5):
    d = collections.deque([1, 2], maxlen=maxlen)
    d.extendleft(d)
    print("ops extendleft self bounded", maxlen, list(d), d.maxlen)

d = collections.deque([1, 2])
alias = d
d += collections.deque([3, 4])
print("ops iadd", list(d), alias is d)
d = collections.deque([1, 2], maxlen=3)
d += [3, 4, 5]
print("ops iadd bounded", list(d), d.maxlen)
d = collections.deque([1])
d.__iadd__([2])
print("ops __iadd__", list(d))

d = collections.deque([1, 2])
print(
    "ops add",
    list(d + collections.deque([3, 4])),
    (d + collections.deque([3, 4])).maxlen,
)
bd = collections.deque([1, 2], maxlen=2)
add_bounded = bd + collections.deque([3, 4])
print("ops add bounded", list(add_bounded), add_bounded.maxlen)
print(
    "ops mul",
    list(d * 3),
    list(3 * d),
    list(d * 0),
    list(d * -2),
    (d * 2).maxlen,
)
mul_bounded = collections.deque([1, 2], maxlen=3) * 3
print("ops mul bounded", list(mul_bounded), mul_bounded.maxlen)
exception_type("ops add nondeque", lambda: collections.deque([1]) + [2])
exception_type("ops mul nonint", lambda: collections.deque([1]) * "x")

sub = PlainDeque([1, 2], maxlen=3)
sub_add = sub + collections.deque([3, 4])
sub_radd = collections.deque([0]) + sub
sub_mul = sub * 2
sub_rmul = 2 * sub
print("subclass add", type(sub_add).__name__, list(sub_add), sub_add.maxlen)
print("subclass radd", type(sub_radd).__name__, list(sub_radd), sub_radd.maxlen)
print(
    "subclass mul",
    type(sub_mul).__name__,
    list(sub_mul),
    sub_mul.maxlen,
    type(sub_rmul).__name__,
    list(sub_rmul),
    sub_rmul.maxlen,
)
sub += collections.deque([5])
print("subclass iadd", type(sub).__name__, list(sub), sub.maxlen)

# --- iteration, unpacking, exhaustion, nested iteration ---------------------
d = collections.deque([1, 2, 3])
print("iter list", list(d), list(reversed(d)), tuple(d), sum(d))
print("iter sum empty", sum(collections.deque()))
x, y, z = collections.deque([4, 5, 6])
print("iter unpack", x, y, z)

nested_deques = collections.deque(
    [collections.deque([1, 2]), collections.deque([3]), collections.deque()]
)
print("iter nested", [list(inner) for inner in nested_deques])
flat = []
for inner in nested_deques:
    for item in inner:
        flat.append(item)
print("iter nested flat", flat)

it = iter(d)
print("iter next", next(it), next(it), next(it))
exception_type("iter exhausted", lambda: next(it))
exception_type("iter exhausted again", lambda: next(it))
print("iter exhausted list", list(it))

rit = reversed(d)
print("iter reversed next", next(rit), next(rit), next(rit))
exception_type("iter reversed exhausted", lambda: next(rit))
print("iter reversed exhausted list", list(rit))

bounded_iter = collections.deque([1, 2, 3], maxlen=3)
print(
    "iter bounded",
    list(bounded_iter),
    list(reversed(bounded_iter)),
    [item for item in bounded_iter],
)

# --- mutation during iteration ----------------------------------------------
mutation_probe("mut fwd append", False, lambda x: x.append(9))
mutation_probe("mut fwd appendleft", False, lambda x: x.appendleft(9))
mutation_probe("mut fwd popleft", False, lambda x: x.popleft())
mutation_probe("mut fwd pop", False, lambda x: x.pop())
mutation_probe("mut fwd extend", False, lambda x: x.extend([9]))
mutation_probe("mut fwd extendleft", False, lambda x: x.extendleft([9]))
mutation_probe("mut fwd clear", False, lambda x: x.clear())
mutation_probe("mut fwd rotate", False, lambda x: x.rotate(1))
mutation_probe("mut fwd remove", False, lambda x: x.remove(2))
mutation_probe("mut fwd insert", False, lambda x: x.insert(0, 9))
mutation_probe("mut fwd delitem", False, lambda x: x.__delitem__(0))

mutation_probe("mut rev append", True, lambda x: x.append(9))
mutation_probe("mut rev popleft", True, lambda x: x.popleft())
mutation_probe("mut rev clear", True, lambda x: x.clear())
mutation_probe("mut rev rotate", True, lambda x: x.rotate(1))

# CPython's state counter does not change for same-size setitem or reverse.
d = collections.deque([10, 20, 30])
it = iter(d)
print("mut setitem first", next(it))
d[0] = 99
print("mut setitem next", next(it), list(it))
d = collections.deque([1, 2, 3])
it = reversed(d)
print("mut reverse first", next(it))
d.reverse()
print("mut reverse next", next(it), list(it))

# Mutation after iterator creation but before the first next().
d = collections.deque([1, 2, 3])
it = iter(d)
d.append(4)
exception_text("mut before first next", lambda: next(it))
d = collections.deque([1, 2, 3])
it = reversed(d)
d.popleft()
exception_text("mut reversed before first next", lambda: next(it))

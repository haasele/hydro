"""Deterministic differential coverage for P37 instance attribute storage.

The output consists only of stable values, type names, and CPython-defined
diagnostics for the few exact-message requirements.  No addresses, ids,
timings, thread names, or scheduling-dependent ordering are printed.
"""

import sys

# When run directly from tests/modules, sibling module tests would shadow
# stdlib modules imported below.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import copy
import dataclasses
import gc
import pickle
import threading
import weakref


# ============================================================ 1. construction
print("== construction ==")


class EmptyClass:
    pass


class TwoAttrs:
    def __init__(self):
        self.alpha = 1
        self.beta = 2


class SixAttrs:
    def __init__(self):
        self.a1 = 1
        self.a2 = 2
        self.a3 = 3
        self.a4 = 4
        self.a5 = 5
        self.a6 = 6


class SevenPlusAttrs:
    def __init__(self):
        self.k9 = 9
        self.k1 = 1
        self.k8 = 8
        self.k2 = 2
        self.k7 = 7
        self.k3 = 3
        self.k6 = 6
        self.k4 = 4
        self.k5 = 5


empty = EmptyClass()
assert len(vars(empty)) == 0
print("construction-empty", list(vars(empty).items()))

two = TwoAttrs()
assert (two.alpha, two.beta) == (1, 2)
assert list(vars(two)) == ["alpha", "beta"]
print("construction-two", list(vars(two).items()))

six = SixAttrs()
assert [getattr(six, "a%d" % i) for i in range(1, 7)] == [1, 2, 3, 4, 5, 6]
assert list(vars(six)) == ["a1", "a2", "a3", "a4", "a5", "a6"]
print("construction-six", list(vars(six).items()))

seven = SevenPlusAttrs()
assert len(vars(seven)) == 9
assert list(vars(seven).items()) == [
    ("k9", 9),
    ("k1", 1),
    ("k8", 8),
    ("k2", 2),
    ("k7", 7),
    ("k3", 3),
    ("k6", 6),
    ("k4", 4),
    ("k5", 5),
]
print("construction-seven", len(vars(seven)), list(vars(seven).keys()))
print("construction-seven-values", [seven.k9, seven.k1, seven.k8, seven.k5])


# ============================================================= 2. __slots__
print("== slots ==")


class SlotBase:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class SlotChild(SlotBase):
    __slots__ = ("c",)

    def __init__(self, a, b, c):
        super().__init__(a, b)
        self.c = c


class SlotChildOpen(SlotBase):
    pass


class SlotWithDict:
    __slots__ = ("x", "__dict__")


sb = SlotBase(1, 2)
assert (sb.a, sb.b) == (1, 2)
assert not hasattr(sb, "__dict__")
sb.a = 10
sb.b = 20
print("slots-set", sb.a, sb.b)

del sb.a
print("slots-del", hasattr(sb, "a"), hasattr(sb, "b"))
assert not hasattr(sb, "a") and sb.b == 20
try:
    del sb.a
except AttributeError as exc:
    print("slots-del-unset", type(exc).__name__)

unset = SlotBase.__new__(SlotBase)
assert not hasattr(unset, "a") and not hasattr(unset, "b")
print("slots-unset", hasattr(unset, "a"), hasattr(unset, "b"))
unset.a = 5
print("slots-unset-after-set", unset.a, hasattr(unset, "b"))

try:
    sb.unknown_slot_attr = 1
except AttributeError as exc:
    print("slots-unknown-assign", type(exc).__name__, hasattr(sb, "unknown_slot_attr"))
assert not hasattr(sb, "unknown_slot_attr")

swd = SlotWithDict()
swd.x = 3
swd.dynamic = 4
assert swd.x == 3 and swd.dynamic == 4
print("slots-with-dict", swd.x, list(vars(swd).items()), hasattr(swd, "__dict__"))
del swd.dynamic
assert not hasattr(swd, "dynamic")
swd.another = 6
print("slots-with-dict-dynamic", list(vars(swd).items()))
del swd.x
assert not hasattr(swd, "x") and swd.another == 6
print("slots-with-dict-del-slot", hasattr(swd, "x"), swd.another)

sc = SlotChild(1, 2, 3)
assert (sc.a, sc.b, sc.c) == (1, 2, 3)
assert not hasattr(sc, "__dict__")
sc.a = 11
print("slots-child", sc.a, sc.b, sc.c, hasattr(sc, "__dict__"))

so = SlotChildOpen(5, 6)
so.extra = 7
assert (so.a, so.b, so.extra) == (5, 6, 7)
print("slots-child-open", so.a, so.b, sorted(vars(so).items()), hasattr(so, "__dict__"))


# ====================================================== 3. attr ops and order
print("== attribute-order ==")


class Ordered:
    pass


o = Ordered()
o.second = 2
o.first = 1
o.third = 3
assert [o.second, o.first, o.third] == [2, 1, 3]
print("order-initial", list(vars(o).items()))

del o.first
o.first = 10
assert list(vars(o).keys()) == ["second", "third", "first"]
print("order-del-readd", list(vars(o).items()))

o.second = 22
assert list(vars(o).keys()) == ["second", "third", "first"]
assert o.second == 22
print("order-overwrite", list(vars(o).items()))

x = Ordered()
x.p = 1
x.q = 2
x.r = 3
y = Ordered()
y.r = 3
y.q = 2
y.p = 1
assert list(vars(x)) == ["p", "q", "r"]
assert list(vars(y)) == ["r", "q", "p"]
print("order-two-instances", list(vars(x)), list(vars(y)))

try:
    del x.missing
except AttributeError as exc:
    print("missing-delete", type(exc).__name__, str(exc))

del x.q
assert not hasattr(x, "q")
x.q = 20
assert list(vars(x).keys()) == ["p", "r", "q"]
print("order-delete-missing-then-readd", list(vars(x).items()))


class ManyOrder:
    pass


m = ManyOrder()
many_names = ["k9", "k1", "k8", "k2", "k7", "k3", "k6", "k4", "k5"]
for value, name in enumerate(many_names):
    setattr(m, name, value)
assert list(vars(m)) == many_names
print("order-spill-initial", list(vars(m).keys()))
print("order-spill-values", [m.k9, m.k1, m.k8, m.k2, m.k7, m.k3, m.k6, m.k4, m.k5])

del m.k8
m.k8 = 88
expected_after = [n for n in many_names if n != "k8"] + ["k8"]
assert list(vars(m)) == expected_after
print("order-spill-del-readd", list(vars(m).keys()))
assert m.k8 == 88 and m.k9 == 0

m.k1 = 111
assert list(vars(m)) == expected_after
print("order-spill-overwrite", m.k1, list(vars(m).keys()))
del m.k9
del m.k1
m.k1 = 100
m.k9 = 900
expected_after2 = [n for n in expected_after if n not in ("k9", "k1")] + ["k1", "k9"]
assert list(vars(m)) == expected_after2
print("order-spill-second-del-readd", list(vars(m).keys()))


# ========================================================= 4. __dict__ behavior
print("== dict-behavior ==")


class Materialize:
    pass


# Materialization after attributes.
ma = Materialize()
ma.one = 1
ma.two = 2
da = ma.__dict__
assert da is ma.__dict__
assert list(da.items()) == [("one", 1), ("two", 2)]
print("dict-after", da is ma.__dict__, list(vars(ma).items()))

da["three"] = 3
da["one"] = 11
assert ma.one == 11 and ma.three == 3
assert list(vars(ma).items()) == [("one", 11), ("two", 2), ("three", 3)]
print("dict-direct-mutation", ma.one, ma.three, list(vars(ma).items()))

del da["two"]
assert not hasattr(ma, "two")
print("dict-direct-delete", hasattr(ma, "two"), list(vars(ma).keys()))

# Object.__dict__ assignment keeps the exact mapping.
replacement = {"rx": 7, "ry": 8}


class Assigned:
    pass


assign_obj = Assigned()
assign_obj.__dict__ = replacement
assert assign_obj.__dict__ is replacement
assert assign_obj.rx == 7 and assign_obj.ry == 8
print("dict-assign", assign_obj.__dict__ is replacement, list(vars(assign_obj).items()))

# Materialization before attributes.
mb = Materialize()
empty_dict = mb.__dict__
assert isinstance(empty_dict, dict) and len(empty_dict) == 0
print("dict-before-empty", type(empty_dict).__name__, len(empty_dict))
mb.a = 1
mb.b = 2
assert empty_dict is mb.__dict__
assert list(vars(mb).items()) == [("a", 1), ("b", 2)]
print("dict-before", empty_dict is mb.__dict__, list(vars(mb).items()), mb.a)
empty_dict["c"] = 3
assert mb.c == 3
print("dict-before-direct", mb.c, list(vars(mb).keys()))

# Deleting __dict__ removes the instance attributes and yields a fresh mapping.
old_dict = mb.__dict__
del mb.__dict__
fresh_dict = mb.__dict__
assert old_dict is not fresh_dict
assert fresh_dict == {}
assert not hasattr(mb, "a") and not hasattr(mb, "c")
print("dict-delete", old_dict is fresh_dict, len(fresh_dict), list(vars(mb).items()))


class DirSubject:
    class_attr = "cv"

    def method(self):
        return "m"


ds = DirSubject()
ds.zeta = 1
ds.alpha = 2
assert list(vars(ds).items()) == [("zeta", 1), ("alpha", 2)]
print("vars-dir", list(vars(ds).items()))
print("dir-public", [n for n in dir(ds) if not n.startswith("__")])
print("dir-dunder", "__dict__" in dir(ds), "__class__" in dir(ds))

slot_vars = SlotBase(1, 2)
try:
    vars(slot_vars)
except TypeError as exc:
    print("vars-slotted", type(exc).__name__)
assert not hasattr(slot_vars, "__dict__")
print("dir-slotted", [n for n in dir(slot_vars) if not n.startswith("__")])
print("dir-slotted-dunder", "__dict__" in dir(slot_vars), "__slots__" in dir(slot_vars))


# ============================================================ 5. descriptors
print("== descriptors ==")


class DataDescriptor:
    def __init__(self, name):
        self.name = name
        self.ops = []

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        self.ops.append("get")
        d = object.__getattribute__(obj, "__dict__")
        return d.get("_value", "unset")

    def __set__(self, obj, value):
        self.ops.append("set:" + type(value).__name__)
        d = object.__getattribute__(obj, "__dict__")
        d["_value"] = value

    def __delete__(self, obj):
        self.ops.append("delete")
        d = object.__getattribute__(obj, "__dict__")
        if "_value" in d:
            del d["_value"]
        else:
            raise AttributeError(self.name)


class NonDataDescriptor:
    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        return "nondata"


class DescriptorHolder:
    data = DataDescriptor("data")
    plain = NonDataDescriptor()


data_desc = DescriptorHolder.__dict__["data"]
assert DescriptorHolder.data is data_desc
print("descriptor-class-access", type(DescriptorHolder.data).__name__)
print("descriptor-nondata-class-access", type(DescriptorHolder.plain).__name__)

hd = DescriptorHolder()
assert hd.data == "unset"
print("descriptor-initial", hd.data, list(vars(hd).items()))

hd.data = 5
assert hd.data == 5
assert "data" not in vars(hd)
assert vars(hd)["_value"] == 5
print("descriptor-data-set", hd.data, list(vars(hd).items()))

# A data descriptor overrides the same-named instance dictionary entry.
hd.__dict__["data"] = 99
assert hd.data == 5
assert vars(hd)["data"] == 99
print("descriptor-data-overrides-dict", hd.data, vars(hd)["data"], list(vars(hd).items()))

del hd.data
assert hd.data == "unset"
assert vars(hd)["data"] == 99
print("descriptor-delete", hd.data, vars(hd)["data"])
try:
    del hd.data
except AttributeError as exc:
    print("descriptor-delete-unset", type(exc).__name__)
print("descriptor-ops", tuple(data_desc.ops))

# A non-data descriptor is shadowed by an instance attribute.
hn = DescriptorHolder()
assert hn.plain == "nondata"
print("descriptor-nondata-get", hn.plain, list(vars(hn).items()))
hn.plain = "instance"
assert hn.plain == "instance"
assert vars(hn)["plain"] == "instance"
print("descriptor-nondata-shadowed", hn.plain, list(vars(hn).items()))
del hn.plain
assert hn.plain == "nondata"
assert "plain" not in vars(hn)
print("descriptor-nondata-restored", hn.plain, list(vars(hn).items()))


class ClassShadow:
    shared = "class-value"
    untouched = 3


cs = ClassShadow()
assert cs.shared == "class-value"
print("class-shadow-initial", cs.shared, ClassShadow.shared, list(vars(cs).items()))
cs.shared = "instance-value"
assert cs.shared == "instance-value" and ClassShadow.shared == "class-value"
print("class-shadow-instance", cs.shared, ClassShadow.shared, list(vars(cs).items()))
del cs.shared
assert cs.shared == "class-value" and "shared" not in vars(cs)
print("class-shadow-delete", cs.shared, hasattr(cs, "shared"), list(vars(cs).items()))


class Hooked:
    class_attr = "hooked-class"

    def __init__(self):
        object.__setattr__(self, "_log", [])
        object.__setattr__(self, "real", 1)

    def __getattribute__(self, name):
        if name == "_log":
            return object.__getattribute__(self, name)
        log = object.__getattribute__(self, "_log")
        if name == "magic":
            log.append("ga:magic")
            return "magic-value"
        log.append("ga:" + name)
        return object.__getattribute__(self, name)

    def __getattr__(self, name):
        log = object.__getattribute__(self, "_log")
        log.append("getattr:" + name)
        if name == "dyn":
            return 41
        raise AttributeError(name)

    def __setattr__(self, name, value):
        log = object.__getattribute__(self, "_log")
        log.append("set:" + name)
        object.__setattr__(self, name, value)

    def __delattr__(self, name):
        log = object.__getattribute__(self, "_log")
        log.append("del:" + name)
        object.__delattr__(self, name)


h = Hooked()
assert h.real == 1
assert h.magic == "magic-value"
assert h.dyn == 41
assert h.class_attr == "hooked-class"
try:
    getattr(h, "absent")
except AttributeError as exc:
    print("hooks-getattr-missing", type(exc).__name__)

h.y = 2
assert h.y == 2
del h.y
assert not hasattr(h, "y")
try:
    del h.y
except AttributeError as exc:
    print("hooks-delattr-missing", type(exc).__name__)

# object-level bypass must not invoke the custom hooks.
object.__setattr__(h, "direct", 7)
assert h.direct == 7
object.__delattr__(h, "direct")
assert not hasattr(h, "direct")
h.z = 9
assert h.z == 9
del h.z
assert not hasattr(h, "z")

assert "set:direct" not in h._log
assert "del:direct" not in h._log
assert "ga:magic" in h._log
assert "getattr:dyn" in h._log
assert "set:y" in h._log and "del:y" in h._log
assert list(object.__getattribute__(h, "__dict__").keys()) == ["_log", "real"]
print("hooks-log", tuple(h._log))
print("hooks-dict", list(object.__getattribute__(h, "__dict__").keys()), h.real)


# =================================================== 6. copy and deepcopy/pickle
print("== copy-pickle ==")


class CopyPlain:
    pass


class CopySlots:
    __slots__ = ("a", "b", "data")

    def __init__(self, a, b, data):
        self.a = a
        self.b = b
        self.data = data


class CopySlotsDict:
    __slots__ = ("a", "__dict__")


class CopyAlias:
    pass


orig = CopyPlain()
orig.first = 1
orig.items = [10, [20, 30]]
orig.last = "end"
assert list(vars(orig)) == ["first", "items", "last"]

shallow = copy.copy(orig)
assert shallow is not orig
assert type(shallow) is CopyPlain
assert shallow.first == 1 and shallow.last == "end"
assert shallow.items is orig.items
assert list(vars(shallow)) == ["first", "items", "last"]
print("copy-plain", shallow is orig, shallow.items is orig.items, list(vars(shallow).items()))

deep = copy.deepcopy(orig)
assert deep is not orig
assert deep is not shallow
assert deep.items == orig.items
assert deep.items is not orig.items
assert deep.items[1] is not orig.items[1]
assert list(vars(deep)) == ["first", "items", "last"]
print(
    "deepcopy-plain",
    deep is orig,
    deep.items is orig.items,
    deep.items[1] is orig.items[1],
    list(vars(deep).items()),
)

shallow.items.append(40)
assert orig.items[-1] == 40 and deep.items != orig.items
print("copy-plain-independence", orig.items, deep.items)

rt = pickle.loads(pickle.dumps(orig))
assert rt is not orig
assert type(rt) is CopyPlain
assert rt.items == orig.items
assert rt.items is not orig.items
assert list(vars(rt)) == ["first", "items", "last"]
print("pickle-plain", rt is orig, rt.items is orig.items, list(vars(rt).items()))

# Alias identity semantics.
inner = [1, 2]
alias = CopyAlias()
alias.first = inner
alias.second = inner
alias.label = "alias"
alias_shallow = copy.copy(alias)
alias_deep = copy.deepcopy(alias)
alias_pickle = pickle.loads(pickle.dumps(alias))
assert alias_shallow.first is inner and alias_shallow.second is inner
assert alias_deep.first is alias_deep.second
assert alias_deep.first is not inner
assert alias_pickle.first is alias_pickle.second
assert alias_pickle.first is not inner
assert list(vars(alias_shallow)) == ["first", "second", "label"]
assert list(vars(alias_deep)) == ["first", "second", "label"]
assert list(vars(alias_pickle)) == ["first", "second", "label"]
print(
    "identity-copy",
    alias_shallow.first is inner,
    alias_shallow.second is inner,
    alias_deep.first is alias_deep.second,
    alias_pickle.first is alias_pickle.second,
)

slot_data = [1, [2]]
slot_obj = CopySlots(5, "b", slot_data)
assert not hasattr(slot_obj, "__dict__")
slot_shallow = copy.copy(slot_obj)
slot_deep = copy.deepcopy(slot_obj)
slot_pickle = pickle.loads(pickle.dumps(slot_obj))
assert type(slot_shallow) is CopySlots
assert type(slot_deep) is CopySlots
assert type(slot_pickle) is CopySlots
assert (slot_shallow.a, slot_shallow.b) == (5, "b")
assert (slot_deep.a, slot_deep.b) == (5, "b")
assert (slot_pickle.a, slot_pickle.b) == (5, "b")
assert slot_shallow.data is slot_data
assert slot_deep.data is not slot_data
assert slot_pickle.data is not slot_data
assert slot_deep.data == slot_data and slot_pickle.data == slot_data
assert slot_deep.data[1] is not slot_data[1]
assert not hasattr(slot_shallow, "__dict__")
assert not hasattr(slot_deep, "__dict__")
assert not hasattr(slot_pickle, "__dict__")
print(
    "copy-slotted",
    slot_shallow.data is slot_data,
    slot_deep.data is slot_data,
    slot_pickle.data is slot_data,
    slot_pickle.data,
    hasattr(slot_pickle, "__dict__"),
)

sdo = CopySlotsDict()
sdo.a = 7
sdo.extra = "x"
sdo.number = 11
assert list(vars(sdo).items()) == [("extra", "x"), ("number", 11)]
sd_shallow = copy.copy(sdo)
sd_deep = copy.deepcopy(sdo)
sd_pickle = pickle.loads(pickle.dumps(sdo))
assert (sd_shallow.a, sd_shallow.extra, sd_shallow.number) == (7, "x", 11)
assert (sd_deep.a, sd_deep.extra, sd_deep.number) == (7, "x", 11)
assert (sd_pickle.a, sd_pickle.extra, sd_pickle.number) == (7, "x", 11)
assert list(vars(sd_shallow).items()) == [("extra", "x"), ("number", 11)]
assert list(vars(sd_deep).items()) == [("extra", "x"), ("number", 11)]
assert list(vars(sd_pickle).items()) == [("extra", "x"), ("number", 11)]
print(
    "copy-slots-dict",
    sd_shallow.a,
    sd_shallow.extra,
    list(vars(sd_shallow).items()),
    sd_pickle.a,
    list(vars(sd_pickle).items()),
)


# ============================================================== 7. weakrefs
print("== weakrefs ==")


def check_weakrefs():
    class WeakTarget:
        pass

    class CycleNode:
        pass

    events = []

    def on_dead(ref):
        events.append(ref() is None)

    wt = WeakTarget()
    wt.a = 1
    wt.b = 2
    wr = weakref.ref(wt, on_dead)
    assert wr() is wt
    print("weakref-alive", wr() is wt, len(events))
    del wt
    gc.collect()
    assert wr() is None
    assert len(events) == 1
    assert events[0] is True
    print("weakref-dead", wr() is None, len(events), events[0])

    cycle_events = []

    def on_cycle_dead(ref):
        cycle_events.append(ref() is None)

    node = CycleNode()
    node.self = node
    node.tag = "cycle"
    node_ref = weakref.ref(node, on_cycle_dead)
    assert node_ref() is node
    del node
    gc.collect()
    assert node_ref() is None
    assert len(cycle_events) == 1
    assert cycle_events[0] is True
    print("cycle-collected", node_ref() is None, len(cycle_events), cycle_events[0])


check_weakrefs()


# ======================================================= 8. builtin subclasses
print("== builtin-subclasses ==")


class MyInt(int):
    pass


class MyList(list):
    pass


class MyDict(dict):
    pass


class MyStr(str):
    pass


class MyError(Exception):
    def __init__(self, message="boom"):
        super().__init__(message)
        self.kind = "default"


mi = MyInt(7)
mi.tag = "int-attr"
assert isinstance(mi, MyInt) and isinstance(mi, int)
assert mi == 7 and int(mi) == 7
assert mi + 1 == 8 and type(mi + 1) is int
assert mi * 3 == 21 and mi.bit_length() == 3
assert mi.tag == "int-attr" and list(vars(mi).items()) == [("tag", "int-attr")]
mi.tag = "int-attr-2"
del mi.tag
assert not hasattr(mi, "tag")
mi.tag = "int-attr-3"
print("myint", type(mi).__name__, mi, mi + 1, mi * 3, mi.tag, isinstance(mi, int))
mi_sh = copy.copy(mi)
mi_dp = copy.deepcopy(mi)
mi_pk = pickle.loads(pickle.dumps(mi))
assert type(mi_sh) is MyInt and type(mi_dp) is MyInt and type(mi_pk) is MyInt
assert mi_sh == 7 and mi_dp == 7 and mi_pk == 7
assert mi_sh.tag == mi.tag and mi_dp.tag == mi.tag and mi_pk.tag == mi.tag
print("myint-roundtrip", type(mi_sh).__name__, mi_sh, mi_sh.tag, type(mi_pk).__name__, mi_pk, mi_pk.tag)

ml = MyList([3, 1, 2])
ml.append(9)
ml.tag = "list-attr"
assert isinstance(ml, MyList) and isinstance(ml, list)
assert len(ml) == 4 and sum(ml) == 15 and ml[0] == 3 and ml[-1] == 9
assert list(ml[1:3]) == [1, 2] and type(ml[1:3]) is list
assert ml + [4] == [3, 1, 2, 9, 4] and type(ml + [4]) is list
assert ml.tag == "list-attr"
print("mylist", type(ml).__name__, len(ml), sum(ml), ml.tag, type(ml[1:3]).__name__, isinstance(ml, list))
ml_nested = MyList([1, [2]])
ml_nested.tag = "nested"
ml_sh = copy.copy(ml_nested)
ml_dp = copy.deepcopy(ml_nested)
ml_pk = pickle.loads(pickle.dumps(ml_nested))
assert type(ml_sh) is MyList and type(ml_dp) is MyList and type(ml_pk) is MyList
assert ml_sh[1] is ml_nested[1]
assert ml_dp[1] is not ml_nested[1] and ml_dp == ml_nested
assert ml_pk[1] is not ml_nested[1] and ml_pk == ml_nested
assert ml_sh.tag == "nested" and ml_dp.tag == "nested" and ml_pk.tag == "nested"
print("mylist-roundtrip", ml_sh[1] is ml_nested[1], ml_dp[1] is ml_nested[1], ml_pk[1] is ml_nested[1], ml_pk, ml_pk.tag)

md = MyDict(a=1)
md["b"] = 2
md.tag = "dict-attr"
assert isinstance(md, MyDict) and isinstance(md, dict)
assert len(md) == 2 and md["a"] == 1 and md.get("b") == 2 and md.get("zzz", "d") == "d"
assert sorted(md.keys()) == ["a", "b"] and sorted(md.items()) == [("a", 1), ("b", 2)]
assert md.copy() == {"a": 1, "b": 2} and type(md.copy()) is dict
assert md.tag == "dict-attr"
print("mydict", type(md).__name__, len(md), sorted(md.items()), md.tag, type(md.copy()).__name__)
md_sh = copy.copy(md)
md_dp = copy.deepcopy(md)
md_pk = pickle.loads(pickle.dumps(md))
assert type(md_sh) is MyDict and type(md_dp) is MyDict and type(md_pk) is MyDict
assert md_sh == md and md_dp == md and md_pk == md
assert md_sh.tag == "dict-attr" and md_dp.tag == "dict-attr" and md_pk.tag == "dict-attr"
print("mydict-roundtrip", type(md_sh).__name__, md_sh.tag, type(md_pk).__name__, sorted(md_pk.items()), md_pk.tag)

ms = MyStr("Hello")
ms.tag = "str-attr"
assert isinstance(ms, MyStr) and isinstance(ms, str)
assert len(ms) == 5 and ms.upper() == "HELLO" and type(ms.upper()) is str
assert ms.startswith("He") and ms[1:3] == "el" and type(ms[1:3]) is str
assert ms == "Hello" and ms.tag == "str-attr"
print("mystr", type(ms).__name__, ms, len(ms), ms.upper(), ms[1:3], ms.tag, type(ms.upper()).__name__)
ms_sh = copy.copy(ms)
ms_dp = copy.deepcopy(ms)
ms_pk = pickle.loads(pickle.dumps(ms))
assert type(ms_sh) is MyStr and type(ms_dp) is MyStr and type(ms_pk) is MyStr
assert ms_sh == "Hello" and ms_dp == "Hello" and ms_pk == "Hello"
assert ms_sh.tag == "str-attr" and ms_dp.tag == "str-attr" and ms_pk.tag == "str-attr"
print("mystr-roundtrip", type(ms_sh).__name__, str(ms_sh), ms_sh.tag, type(ms_pk).__name__, str(ms_pk), ms_pk.tag)

me = MyError("bad")
me.code = "E1"
me.tag = "err-attr"
me.extra = [1]
assert isinstance(me, MyError) and isinstance(me, Exception)
assert me.args == ("bad",) and str(me) == "bad" and repr(me) == "MyError('bad')"
assert me.kind == "default" and me.code == "E1" and me.tag == "err-attr" and me.extra == [1]
caught = None
try:
    raise me
except MyError as exc:
    caught = exc
assert caught is me and caught.code == "E1"
print("myerror", type(me).__name__, str(me), repr(me), me.args, me.kind, me.code, me.tag, isinstance(me, Exception))
me_sh = copy.copy(me)
me_dp = copy.deepcopy(me)
me_pk = pickle.loads(pickle.dumps(me))
assert type(me_sh) is MyError and type(me_dp) is MyError and type(me_pk) is MyError
assert str(me_sh) == "bad" and str(me_dp) == "bad" and str(me_pk) == "bad"
assert (me_sh.code, me_sh.tag, me_sh.extra) == ("E1", "err-attr", [1])
assert (me_dp.code, me_dp.tag, me_dp.extra) == ("E1", "err-attr", [1])
assert (me_pk.code, me_pk.tag, me_pk.extra) == ("E1", "err-attr", [1])
assert me_dp.extra is not me.extra and me_pk.extra is not me.extra
assert me_pk.args == me.args
print(
    "myerror-roundtrip",
    type(me_sh).__name__,
    str(me_sh),
    me_sh.code,
    type(me_dp).__name__,
    me_dp.extra is me.extra,
    type(me_pk).__name__,
    str(me_pk),
    me_pk.code,
    me_pk.extra is me.extra,
)


# ======================================================= 9. __class__ assignment
print("== class-assignment ==")


class CompatA:
    pass


class CompatB:
    pass


class CompatSlotsA:
    __slots__ = ("x", "y")


class CompatSlotsB:
    __slots__ = ("x", "y")


class PlainLayout:
    pass


class SlotsLayout:
    __slots__ = ("x",)


ca = CompatA()
ca.x = 1
ca.y = 2
ca.__class__ = CompatB
assert type(ca) is CompatB
assert isinstance(ca, CompatB) and not isinstance(ca, CompatA)
assert (ca.x, ca.y) == (1, 2)
assert list(vars(ca).items()) == [("x", 1), ("y", 2)]
print(
    "class-plain-compatible",
    type(ca).__name__,
    isinstance(ca, CompatB),
    isinstance(ca, CompatA),
    list(vars(ca).items()),
)

sa = CompatSlotsA()
sa.x = 10
sa.y = 20
sa.__class__ = CompatSlotsB
assert type(sa) is CompatSlotsB
assert isinstance(sa, CompatSlotsB) and not isinstance(sa, CompatSlotsA)
assert (sa.x, sa.y) == (10, 20)
assert not hasattr(sa, "__dict__")
print(
    "class-slots-compatible",
    type(sa).__name__,
    isinstance(sa, CompatSlotsB),
    isinstance(sa, CompatSlotsA),
    sa.x,
    sa.y,
    hasattr(sa, "__dict__"),
)

bad = PlainLayout()
bad.x = 5
try:
    bad.__class__ = SlotsLayout
except TypeError as exc:
    print("class-incompatible", type(exc).__name__, str(exc))
assert type(bad) is PlainLayout
assert isinstance(bad, PlainLayout) and not isinstance(bad, SlotsLayout)
assert bad.x == 5
print("class-incompatible-preserved", type(bad).__name__, isinstance(bad, PlainLayout), bad.x)


# ============================================================ 10. dataclasses
print("== dataclasses ==")


@dataclasses.dataclass
class DCPoint:
    x: int
    y: int = 0


@dataclasses.dataclass(frozen=True)
class FrozenSlotted:
    __slots__ = ("x", "y")
    x: int
    y: str


@dataclasses.dataclass
class MutableSlotted:
    __slots__ = ("a", "b")
    a: int
    b: int


dp = DCPoint(1, 2)
assert (dp.x, dp.y) == (1, 2)
assert list(vars(dp).items()) == [("x", 1), ("y", 2)]
assert dp == DCPoint(1, 2) and dp != DCPoint(2, 1)
assert dataclasses.asdict(dp) == {"x": 1, "y": 2}
assert [field.name for field in dataclasses.fields(DCPoint)] == ["x", "y"]
assert dataclasses.replace(dp, y=9) == DCPoint(1, 9)
print("dataclass-regular", repr(dp), list(vars(dp).items()), dp == DCPoint(1, 2), dp != DCPoint(2, 1))
print("dataclass-regular-asdict", dataclasses.asdict(dp), [f.name for f in dataclasses.fields(DCPoint)])
print("dataclass-regular-replace", repr(dataclasses.replace(dp, y=9)))

fp = FrozenSlotted(3, "z")
assert (fp.x, fp.y) == (3, "z")
assert fp == FrozenSlotted(3, "z")
assert not hasattr(fp, "__dict__")
assert dataclasses.asdict(fp) == {"x": 3, "y": "z"}
assert [field.name for field in dataclasses.fields(FrozenSlotted)] == ["x", "y"]
assert dataclasses.replace(fp, y="w") == FrozenSlotted(3, "w")
assert hash(fp) == hash(FrozenSlotted(3, "z"))
try:
    fp.x = 4
except dataclasses.FrozenInstanceError as exc:
    print("dataclass-frozen-error", type(exc).__name__)
assert fp.x == 3
try:
    fp.new_field = 1
except (dataclasses.FrozenInstanceError, AttributeError) as exc:
    print("dataclass-frozen-new-attr", type(exc).__name__)
assert not hasattr(fp, "new_field")
print(
    "dataclass-frozen-slotted",
    repr(fp),
    dataclasses.asdict(fp),
    [f.name for f in dataclasses.fields(FrozenSlotted)],
    hasattr(fp, "__dict__"),
    hash(fp) == hash(FrozenSlotted(3, "z")),
)
print("dataclass-frozen-replace", repr(dataclasses.replace(fp, y="w")))

msp = MutableSlotted(5, 6)
assert (msp.a, msp.b) == (5, 6)
assert msp == MutableSlotted(5, 6)
assert not hasattr(msp, "__dict__")
assert [f.name for f in dataclasses.fields(MutableSlotted)] == ["a", "b"]
assert dataclasses.asdict(msp) == {"a": 5, "b": 6}
msp.a = 7
msp.b = 8
assert (msp.a, msp.b) == (7, 8) and msp == MutableSlotted(7, 8)
print("dataclass-slotted", repr(msp), list(dataclasses.asdict(msp).items()), hasattr(msp, "__dict__"))
try:
    msp.extra = 1
except AttributeError as exc:
    print("dataclass-slotted-new-attr", type(exc).__name__)
assert not hasattr(msp, "extra")
print("dataclass-slotted-replace", repr(dataclasses.replace(msp, b=10)), msp.a, msp.b)


# ====================================================== 11. threaded stress
print("== threaded-stress ==")


class SharedStress:
    pass


class GrowingStress:
    pass


class AllocStress:
    pass


WORKERS = 4
ITERATIONS = 2000
# Precomputed values avoid per-iteration large-int allocations in the hot loop.
VALUES = (list(range(256)) * 8)[:ITERATIONS]
FINAL_VALUE = VALUES[-1]
WORKER_NAMES = ["worker_attr_%d" % i for i in range(WORKERS)]
GROW_NAMES = ["g%d" % i for i in range(9)]

shared = SharedStress()
errors = []
worker_results = [None] * WORKERS


def stress_worker(idx):
    try:
        own = WORKER_NAMES[idx]
        for step in VALUES:
            setattr(shared, own, step)
            seen = getattr(shared, own)
            if seen != step:
                errors.append(("shared-mismatch", idx, step, seen))
                return
        local = GrowingStress()
        for step in VALUES:
            for name in GROW_NAMES:
                setattr(local, name, step)
        for name in GROW_NAMES:
            if getattr(local, name) != FINAL_VALUE:
                errors.append(("local-value", idx, name))
                return
        if list(vars(local)) != GROW_NAMES:
            errors.append(("local-order", idx))
            return
        worker_results[idx] = local
    except BaseException as exc:
        errors.append((idx, type(exc).__name__, str(exc)))


threads = []
for i in range(WORKERS):
    t = threading.Thread(target=stress_worker, args=(i,), name="stress-%d" % i)
    threads.append(t)
for t in threads:
    t.start()
for t in threads:
    t.join()

shared_keys = sorted(vars(shared).keys())
shared_values = [getattr(shared, name) for name in WORKER_NAMES]
all_local_ok = True
for i in range(WORKERS):
    local = worker_results[i]
    if local is None:
        all_local_ok = False
        continue
    if list(vars(local)) != GROW_NAMES:
        all_local_ok = False
    for name in GROW_NAMES:
        if getattr(local, name) != FINAL_VALUE:
            all_local_ok = False

assert not errors, errors[:4]
assert shared_keys == sorted(WORKER_NAMES)
assert shared_values == [FINAL_VALUE] * WORKERS
assert all_local_ok
assert all(not t.is_alive() for t in threads)

print("stress-shared", shared_keys, shared_values, len(vars(shared)))
print(
    "stress-local",
    WORKERS,
    all_local_ok,
    [list(vars(worker_results[i])) == GROW_NAMES for i in range(WORKERS)],
    [getattr(worker_results[i], "g8") for i in range(WORKERS)],
)
print("stress-thread-state", [t.is_alive() for t in threads], len(errors))

# Allocation/GC loop after join; also exercises storage on fresh instances.
allocation_ok = True
for cycle in range(200):
    first = AllocStress()
    first.alpha = cycle
    first.payload = [cycle, cycle + 1]
    second = AllocStress()
    second.beta = cycle
    second.mapping = {"cycle": cycle, "items": [cycle]}
    if first.alpha != cycle or second.beta != cycle:
        allocation_ok = False
    if first.payload[0] != cycle or second.mapping["cycle"] != cycle:
        allocation_ok = False
    if list(vars(first)) != ["alpha", "payload"]:
        allocation_ok = False
    if list(vars(second)) != ["beta", "mapping"]:
        allocation_ok = False

assert allocation_ok
print("stress-allocation", allocation_ok, 200)

print("== done ==")

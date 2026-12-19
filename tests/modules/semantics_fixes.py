import sys
import collections
import pathlib


def show(label, thunk):
    try:
        value = thunk()
        print(label + ": " + str(value))
    except Exception as exc:
        print(label + ": ERR " + type(exc).__name__)


# ---------------------------------------------------------------------------
# 1. Zero-argument super() in metaclasses
# ---------------------------------------------------------------------------

class Meta(type):
    def __call__(cls, *a, **k):
        return super().__call__(*a, **k)


class C(metaclass=Meta):
    def __init__(self, x):
        self.x = x


show("meta_exact_C3x", lambda: C(3).x)


class BaseCallMeta(type):
    def __call__(cls, *args, **kwargs):
        obj = super().__call__(*args, **kwargs)
        obj.tags.append("BaseCallMeta")
        return obj


class SubCallMeta(BaseCallMeta):
    def __call__(cls, *args, **kwargs):
        obj = super().__call__(*args, **kwargs)
        obj.tags.append("SubCallMeta")
        return obj


class CChain(metaclass=SubCallMeta):
    def __init__(self, x=0, y=0):
        self.x = x
        self.y = y
        self.tags = []


def probe_call_chain():
    obj = CChain(2, y=5)
    return (CChain.__name__, type(obj).__name__, obj.x, obj.y, tuple(obj.tags))


show("meta_call_chain", probe_call_chain)


class BaseInheritedCallMeta(type):
    def __call__(cls, *args, **kwargs):
        obj = super().__call__(*args, **kwargs)
        obj.inherited_tag = "inherited-ok"
        return obj


class SubNoCallMeta(BaseInheritedCallMeta):
    pass


class CInherited(metaclass=SubNoCallMeta):
    def __init__(self, y=7, z=8):
        self.y = y
        self.z = z


def probe_inherited_call():
    obj = CInherited(10, z=11)
    return (obj.y, obj.z, obj.inherited_tag, type(obj).__name__)


show("meta_call_inherited", probe_inherited_call)


class ArgsCallMeta(type):
    def __call__(cls, *args, **kwargs):
        return super().__call__(*args, **kwargs)


class CArgs(metaclass=ArgsCallMeta):
    def __init__(self, a, b=10, c=20):
        self.a = a
        self.b = b
        self.c = c


def probe_call_args():
    o1 = CArgs(1, 2, 3)
    o2 = CArgs(4, b=5)
    o3 = CArgs(*(6,), **{"b": 7, "c": 8})
    o4 = CArgs(*[9], c=11)
    return (
        (o1.a, o1.b, o1.c),
        (o2.a, o2.b, o2.c),
        (o3.a, o3.b, o3.c),
        (o4.a, o4.b, o4.c),
    )


show("meta_call_args", probe_call_args)


def probe_meta_init_chain():
    class BaseInitMeta(type):
        def __init__(cls, name, bases, namespace):
            super().__init__(name, bases, namespace)
            cls.init_chain = list(getattr(cls, "init_chain", ())) + ["BaseInitMeta"]

    class SubInitMeta(BaseInitMeta):
        def __init__(cls, name, bases, namespace):
            super().__init__(name, bases, namespace)
            cls.init_chain = list(getattr(cls, "init_chain", ())) + ["SubInitMeta"]

    class CInit(metaclass=SubInitMeta):
        pass

    return (CInit.__name__, tuple(CInit.init_chain))


show("meta_init_chain", probe_meta_init_chain)


def probe_meta_new_chain():
    class BaseNewMeta(type):
        def __new__(mcls, name, bases, namespace):
            ns = namespace.copy()
            ns["new_chain"] = tuple(ns.get("new_chain", ())) + ("BaseNewMeta",)
            return super().__new__(mcls, name, bases, ns)

    class SubNewMeta(BaseNewMeta):
        def __new__(mcls, name, bases, namespace):
            ns = namespace.copy()
            ns["new_chain"] = tuple(ns.get("new_chain", ())) + ("SubNewMeta",)
            return super().__new__(mcls, name, bases, ns)

    class CNew(metaclass=SubNewMeta):
        pass

    return (CNew.__name__, CNew.new_chain)


show("meta_new_chain", probe_meta_new_chain)


def probe_local_meta_chain():
    class LocalBaseMeta(type):
        def __call__(cls, *args, **kwargs):
            obj = super().__call__(*args, **kwargs)
            obj.local_tags.append("LocalBase")
            return obj

    class LocalSubMeta(LocalBaseMeta):
        def __call__(cls, *args, **kwargs):
            obj = super().__call__(*args, **kwargs)
            obj.local_tags.append("LocalSub")
            return obj

    class LocalC(metaclass=LocalSubMeta):
        def __init__(self, v):
            self.v = v
            self.local_tags = []

    obj = LocalC(42)
    return (LocalC.__name__, type(obj).__name__, obj.v, tuple(obj.local_tags))


show("meta_local_chain", probe_local_meta_chain)


class BaseClassMethodMeta(type):
    @classmethod
    def labels(cls):
        return ("BaseLabel",)


class SubClassMethodMeta(BaseClassMethodMeta):
    @classmethod
    def labels(cls):
        return super().labels() + ("SubLabel",)


class CWithClassMethodMeta(metaclass=SubClassMethodMeta):
    pass


show("meta_classmethod_labels_meta", lambda: SubClassMethodMeta.labels())
show("meta_classmethod_labels_class", lambda: CWithClassMethodMeta.labels())


def probe_classmethod_new():
    class BaseFactoryMeta(type):
        @classmethod
        def make(cls, name):
            return super().__new__(cls, name, (), {})

    class SubFactoryMeta(BaseFactoryMeta):
        pass

    sub_cls = SubFactoryMeta.make("MadeSub")
    base_cls = BaseFactoryMeta.make("MadeBase")
    return (
        (sub_cls.__name__, type(sub_cls).__name__, type(sub_cls) is SubFactoryMeta),
        (base_cls.__name__, type(base_cls).__name__, type(base_cls) is BaseFactoryMeta),
    )


show("meta_classmethod_new", probe_classmethod_new)


def probe_static_super():
    class BaseStaticMeta(type):
        def marker(self):
            return "base-marker"

    class StaticMeta(BaseStaticMeta):
        @staticmethod
        def probe(receiver):
            return super().marker()

    results = []

    try:
        results.append(("scalar", StaticMeta.probe(42)))
    except Exception as exc:
        results.append(("scalar", "ERR " + type(exc).__name__))

    class Target(metaclass=StaticMeta):
        pass

    results.append(("target_class", StaticMeta.probe(Target)))

    return tuple(results)


show("meta_staticmethod_super", probe_static_super)


class MidTuple(tuple):
    pass


class LeafTuple(MidTuple):
    def __new__(cls, x):
        return super().__new__(cls, x)

    def __init__(self, x):
        self.total = sum(x)


def probe_custom_new_super():
    obj = LeafTuple([1, 2, 3])
    return (
        LeafTuple.__name__,
        type(obj).__name__,
        tuple(obj),
        obj.total,
        isinstance(obj, MidTuple),
        isinstance(obj, tuple),
    )


show("meta_custom_new_super", probe_custom_new_super)


# ---------------------------------------------------------------------------
# 2. User classes named like native classes
# ---------------------------------------------------------------------------

class socket:
    def __init__(self, v=0):
        self.v = v
        self.extra = "socket"


class deque:
    def __init__(self, v=0):
        self.v = v
        self.extra = "deque"


class Counter:
    def __init__(self, v=0):
        self.v = v
        self.extra = "Counter"


class dict:
    kind = "user-dict"

    def __init__(self, v=0):
        self.v = v
        self.extra = "dict"

    def describe(self):
        return self.kind + ":" + str(self.v)


class Lock:
    def __init__(self, v=0):
        self.v = v
        self.extra = "Lock"


class Path:
    def __init__(self, v=0):
        self.v = v
        self.extra = "Path"


def summarize_named_instance(cls, obj):
    try:
        items = tuple(sorted(vars(obj).items()))
        var_info = (len(items), items)
    except Exception as exc:
        var_info = ("ERR", type(exc).__name__)
    return (cls.__name__, type(obj).__name__, getattr(obj, "v", None), var_info)


def probe_named_class(cls):
    return tuple(
        summarize_named_instance(cls, obj)
        for obj in (cls(3), cls(v=4), cls())
    )


show("named_socket_calls", lambda: probe_named_class(socket))
show("named_deque_calls", lambda: probe_named_class(deque))
show("named_Counter_calls", lambda: probe_named_class(Counter))
show("named_dict_calls", lambda: probe_named_class(dict))
show("named_Lock_calls", lambda: probe_named_class(Lock))
show("named_Path_calls", lambda: probe_named_class(Path))


def probe_user_dict_extras():
    obj = dict(11)
    return (
        dict.__name__,
        dict.kind,
        getattr(obj, "kind", None),
        obj.describe(),
        tuple(sorted(vars(obj).items())),
    )


show("named_dict_extras", probe_user_dict_extras)


def probe_socket_slots():
    class socket:
        __slots__ = ("v",)

        def __init__(self, v=0):
            self.v = v

    obj = socket(7)
    try:
        var_info = (len(vars(obj)), tuple(sorted(vars(obj).items())))
    except Exception as exc:
        var_info = ("ERR", type(exc).__name__)
    return (
        socket.__name__,
        type(obj).__name__,
        obj.v,
        hasattr(obj, "__dict__"),
        var_info,
    )


show("named_socket_slots", probe_socket_slots)


def probe_native_subclasses():
    class NativeDequeSub(collections.deque):
        pass

    class NativeCounterSub(collections.Counter):
        pass

    class NativePathSub(pathlib.Path):
        pass

    d = NativeDequeSub([1, 2])
    d.append(3)
    c = NativeCounterSub("aab")
    p = NativePathSub("alpha/beta")
    return (
        (type(d).__name__, list(d), isinstance(d, collections.deque)),
        (type(c).__name__, tuple(sorted(c.items())), isinstance(c, collections.Counter)),
        (type(p).__name__, p.name, p.parent.name, p.parts, isinstance(p, pathlib.Path)),
    )


show("native_subclasses", probe_native_subclasses)


# ---------------------------------------------------------------------------
# 3. Module-level function rebinding seen by earlier-defined callers
# ---------------------------------------------------------------------------

# (a) plain assignment

def helper_a(x):
    return x + 1


def caller_a(x):
    return helper_a(x)


show("rebind_a_before", lambda: caller_a(5))
helper_a = lambda x: x + 100
show("rebind_a_after", lambda: caller_a(5))


# (b) second def

def helper_b(x):
    return x + 2


def caller_b(x):
    return helper_b(x)


show("rebind_b_before", lambda: caller_b(5))


def helper_b(x):
    return x + 200


show("rebind_b_after", lambda: caller_b(5))


# (c) global write from a function invoked before the caller

def helper_c(x):
    return x + 3


def caller_c(x):
    return helper_c(x)


def rebind_c():
    global helper_c
    helper_c = lambda x: x + 300


show("rebind_c_before", lambda: caller_c(5))
rebind_c()
show("rebind_c_after", lambda: caller_c(5))


# (d) globals() mapping assignment

def helper_d(x):
    return x + 4


def caller_d(x):
    return helper_d(x)


show("rebind_d_before", lambda: caller_d(5))
globals()["helper_d"] = lambda x: x + 400
show("rebind_d_after", lambda: caller_d(5))


# (e) setattr on sys.modules[__name__]

def helper_e(x):
    return x + 5


def caller_e(x):
    return helper_e(x)


show("rebind_e_before", lambda: caller_e(5))
setattr(sys.modules[__name__], "helper_e", lambda x: x + 500)
show("rebind_e_after", lambda: caller_e(5))


# (f) decorated binding

def wrap_decorator(func):
    def wrapper(x):
        return "decorated:" + str(func(x))
    return wrapper


def caller_f(x):
    return helper_f(x)


@wrap_decorator
def helper_f(x):
    return x + 6


show("rebind_f_decorated", lambda: caller_f(5))


# (g) later reassignment of a decorated/replaced name

def caller_g(x):
    return helper_g(x)


@wrap_decorator
def helper_g(x):
    return x + 7


show("rebind_g_decorated", lambda: caller_g(5))
helper_g = lambda x: x + 700
show("rebind_g_reassigned", lambda: caller_g(5))


# (h) explicit before/after rebind

def caller_h(x):
    return helper_h(x)


def helper_h(x):
    return x + 8


show("rebind_h_before", lambda: caller_h(5))
helper_h = lambda x: x + 800
show("rebind_h_after", lambda: caller_h(5))


# (i) conditional def

FLAG_I = True


def caller_i(x):
    return helper_i(x)


def helper_i(x):
    return x + 9


show("rebind_i_before", lambda: caller_i(5))


if FLAG_I:
    def helper_i(x):
        return x + 900
else:
    def helper_i(x):
        return x + 9999


show("rebind_i_after_conditional", lambda: caller_i(5))

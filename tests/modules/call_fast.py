"""Differential coverage for cheap calls: plain and bound calls, argument
binding errors, inheritance/descriptor dispatch, frames, generators,
coroutines and tracebacks."""

import asyncio
import functools
import inspect
import sys
import traceback


def normalize_traceback(text):
    out = []
    for line in text.splitlines(True):
        if line.startswith('  File "'):
            end = line.find('", line ', 8)
            if end != -1:
                path = line[8:end]
                base = path.rsplit('/', 1)[-1]
                line = '  File "' + base + line[end:]
        # CPython 3.14 adds caret-anchor underlines; frame/line/name text stays exact.
        stripped = line.strip()
        if stripped and all(ch in '~^' for ch in stripped):
            continue
        out.append(line)
    return ''.join(out)


def print_tb(label):
    print(label)
    print(normalize_traceback(traceback.format_exc()), end="")


def expect_error(label, action):
    try:
        action()
    except Exception as exc:
        print("ERROR", label, type(exc).__name__, "|", str(exc))

def invoke(fn, *args, **kwargs):
    return fn(*args, **kwargs)


# ---------------------------------------------------------------- plain calls
def plain_add(a, b=10):
    return a + b


def plain_mixed(a, b=2, /, c=3, *args, d=4, **kw):
    return (a, b, c, args, d, list(kw.items()))


def plain_kwonly(a=1, *, b, c=3):
    return (a, b, c)


def plain_varargs(a, *rest):
    return (a, rest)


def plain_varkw(a, **kw):
    return (a, list(kw.items()))


print("plain_pos", plain_add(2, 5), plain_add(2), plain_add(b=7, a=1))
print("mixed1", plain_mixed(1))
print("mixed2", plain_mixed(1, 5, 6, 7, 8, d=9, x=10, y=11))
print("mixed_star", plain_mixed(*(1, 2), **{"d": 6, "z": 7}))
print("kwonly", plain_kwonly(b=2), plain_kwonly(5, b=6, c=7))
print("varargs", plain_varargs(1), plain_varargs(1, 2, 3))
print("varkw", plain_varkw(1), plain_varkw(1, x=2, y=3))
square = lambda x, y=2: x * y
print("lambda", square(3), square(3, 4), (lambda a, b=1: a - b)(5))


def make_adder(n):
    return lambda x: x + n


add3 = make_adder(3)
add9 = make_adder(9)
print("closure", add3(4), add9(4), add3.__code__.co_freevars,
      add3.__closure__[0].cell_contents)


def make_counter(start):
    value = start

    def bump(step=1):
        nonlocal value
        value += step
        return value

    return bump


counter = make_counter(10)
print("nonlocal", counter(), counter(5), counter())


def factorial(n):
    return 1 if n <= 1 else n * factorial(n - 1)


print("factorial", factorial(6))


def recurse_until_limit(n):
    return recurse_until_limit(n + 1)


old_recursion_limit = sys.getrecursionlimit()
sys.setrecursionlimit(80)
try:
    recurse_until_limit(0)
except RecursionError as exc:
    print("recursion", type(exc).__name__, str(exc))
finally:
    sys.setrecursionlimit(old_recursion_limit)


# --------------------------------------------------------------- method calls
class Calc:
    def __init__(self, base):
        self.base = base

    def add(self, x):
        return self.base + x

    def combine(self, a, b=2, c=3):
        return (self.base, a, b, c)

    def shape(self, a, /, b=2, *args, c=3, **kw):
        return (a, b, args, c, list(kw.items()))


calc = Calc(10)
print("method_plain", calc.add(5))
print("method_defaults", calc.combine(1), calc.combine(1, 5),
      calc.combine(1, c=9), calc.combine(1, b=7, c=8))
print("method_shapes", calc.shape(1),
      calc.shape(1, 4, 5, 6, c=7, d=8, e=9))


class Ops:
    @classmethod
    def cm(cls, x, y=2):
        return (cls.__name__, x, y)

    @staticmethod
    def sm(x, y=1):
        return x + y


class SubOps(Ops):
    pass


print("classmethod", Ops.cm(1), Ops().cm(1, 3), SubOps.cm(2))
print("staticmethod", Ops.sm(4), Ops().sm(4, 5))


class Adder:
    def __init__(self, base):
        self.base = base

    def __call__(self, x, y=1, *, extra=0):
        return self.base + x + y + extra


adder = Adder(10)
print("callable", callable(adder), adder(2), adder(2, 3, extra=4))


def scale(x, y, z=0):
    return x * y + z


p1 = functools.partial(scale, 2)
p2 = functools.partial(scale, 2, z=10)
p3 = functools.partial(scale, y=3)
pm = functools.partial(calc.combine, 4, b=5)
print("partial", p1(4), p2(5), p3(4), p1(4, 6),
      p1.func.__name__, p1.args, list(p2.keywords.items()))
print("partial_method", pm(), pm(c=9))


def deco(fn):
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        return fn(*args, **kwargs)

    return wrapper


def original_named(a, b=1):
    """documentation"""
    return a + b


named = deco(original_named)
print("wraps", named.__name__, named.__qualname__, named.__doc__,
      named.__wrapped__ is original_named, named.__wrapped__.__name__,
      named.__wrapped__.__qualname__)
print("wraps_call", named(2), named(2, b=3))


class WrappedMethod:
    @deco
    def meth(self, k, z=9):
        """method documentation"""
        return k + z


print("wraps_method", WrappedMethod.meth.__name__,
      WrappedMethod.meth.__qualname__, WrappedMethod.meth.__doc__,
      WrappedMethod.meth.__wrapped__ is WrappedMethod.__dict__["meth"].__wrapped__,
      WrappedMethod.meth.__wrapped__.__name__,
      WrappedMethod.meth.__wrapped__.__qualname__)
print("wraps_method_call", WrappedMethod().meth(3),
      WrappedMethod().meth(3, z=4))


# ---------------------------------------------------------------- inheritance
class Animal:
    def speak(self):
        return "animal"


class Dog(Animal):
    def speak(self):
        return "dog>" + super().speak()


class BaseA:
    def label(self):
        return "A"


class BaseB:
    def label(self):
        return "B"


class Left(BaseA, BaseB):
    def label(self):
        return "L>" + super().label()


class Right(BaseA, BaseB):
    def label(self):
        return "R>" + super().label()


class Diamond(Left, Right):
    def label(self):
        return "D>" + super().label()


print("super_single", Dog().speak())
print("super_multi", [c.__name__ for c in Diamond.__mro__], Diamond().label())


class DefBase:
    def who(self):
        return "base"


class DefMid(DefBase):
    def who(self):
        return "mid"

    def call_super_who(self):
        return "mid-super:" + super().who()

    def class_cell_method(self):
        return __class__

    def class_name(self):
        return __class__.__name__


class DefSub(DefMid):
    def who(self):
        return "sub"


print("defining_class", DefSub().call_super_who(), DefSub().who())
print("class_cell", DefMid.class_cell_method.__code__.co_freevars,
      len(DefMid.class_cell_method.__closure__),
      DefMid.class_cell_method.__closure__[0].cell_contents is DefMid,
      DefMid().class_name())


class PropBox:
    def __init__(self, value):
        self._value = value

    @property
    def value(self):
        return self._value

    @value.setter
    def value(self, new_value):
        self._value = new_value * 2


box = PropBox(3)
print("property_get", box.value)
box.value = 5
print("property_set", box.value, box._value)


class DataDesc:
    def __init__(self, initial):
        self.value = initial

    def __get__(self, obj, owner=None):
        if obj is None:
            return ("class", owner.__name__, self.value)
        return ("get", self.value)

    def __set__(self, obj, value):
        self.value = value * 10


class NonDataDesc:
    def __get__(self, obj, owner=None):
        if obj is None:
            return ("nd_class", owner.__name__)
        return ("nd_get",)


class DescHost:
    data = DataDesc(3)
    plain = NonDataDesc()


now = DescHost()
print("desc_class", DescHost.data, DescHost.plain)
print("desc_instance", now.data, now.plain)
now.data = 4
print("data_desc_set", now.data, DescHost.data)
now.plain = "shadow"
print("nondata_shadow", now.plain, DescHost.plain, list(now.__dict__.items()))
del now.plain
print("nondata_restored", now.plain)


set_name_log = []


class NamedDesc:
    def __set_name__(self, owner, name):
        self.owner_name = owner.__name__
        self.attr_name = name
        set_name_log.append((self.owner_name, self.attr_name))

    def __get__(self, obj, owner=None):
        if obj is None:
            return ("named_class", self.owner_name, self.attr_name)
        return ("named_instance", self.attr_name)


class NamedHost:
    field = NamedDesc()


print("set_name", set_name_log, NamedHost.field, NamedHost().field)


class AttrObj:
    def __init__(self):
        self.known = 5

    def __getattr__(self, name):
        return "getattr:" + name

    def __getattribute__(self, name):
        if name == "magic":
            return "attribute-hook"
        return object.__getattribute__(self, name)


attr = AttrObj()
print("attr_hooks", attr.known, attr.magic, attr.missing, attr.other)


meta_log = []


class Meta(type):
    def __call__(cls, *args, **kwargs):
        meta_log.append((cls.__name__, args, tuple(sorted(kwargs.items()))))
        return super().__call__(*args, **kwargs)


class MetaProduct(metaclass=Meta):
    def __init__(self, a, b=2, *, c=3):
        self.values = (a, b, c)


product = invoke(MetaProduct, 1, c=9)
print("metaclass_call", product.values, meta_log)


def trace_gen():
    first = yield 1
    second = yield first + 1
    return second * 2


g1 = trace_gen()
print("gen_created", g1.gi_frame is not None, g1.gi_frame.f_code.co_name)
print("gen_first", next(g1))
print("gen_frame1", g1.gi_frame is not None, g1.gi_frame.f_lineno)
print("gen_send1", g1.send(10))
print("gen_frame2", g1.gi_frame is not None, g1.gi_frame.f_lineno)
try:
    g1.send(3)
except StopIteration as stop:
    print("gen_stop", type(stop).__name__, stop.value,
          g1.gi_frame is None, g1.gi_running)
g2 = trace_gen()
print("gen_g2_first", next(g2), g2.gi_frame is not None)
print("gen_g2_before_close", g2.gi_frame is not None, g2.gi_frame.f_lineno)
g2.close()
print("gen_g2_after_close", g2.gi_frame is None)


async def async_inner(value):
    await asyncio.sleep(0)
    return value + 1


async def async_outer(value):
    return await async_inner(value) * 2


coro = async_outer(20)
print("coro_created", coro.cr_frame is not None, coro.cr_frame.f_code.co_name)
print("coro_result", asyncio.run(coro))
print("coro_closed", coro.cr_frame is None, coro.cr_await is None)


# --------------------------------------------------------- binding errors
def bind_simple(x, y=2):
    return x + y


def bind_two(a, b):
    return a + b


def bind_defaults(x, y=2, *, c=3, d=4):
    return (x, y, c, d)


def bind_posonly(a, /, b=2):
    return a + b


def bind_required_kw(*, req, opt=5):
    return req + opt


class BindMethods:
    def __init__(self, x, y=2):
        self.x = x

    def m(self, a, b=2):
        return a + b

    @classmethod
    def cm(cls, x):
        return x

    @staticmethod
    def sm(x):
        return x


print("bind_defaults_ok", bind_defaults(1), bind_defaults(1, 9, c=8, d=7))
expect_error("too_many_pos", lambda: invoke(bind_simple, 1, 2, 3))
expect_error("too_many_pos_kwonly1", lambda: invoke(bind_defaults, 1, 2, 3, c=9))
expect_error("too_many_pos_kwonly2", lambda: invoke(bind_defaults, 1, 2, 3, c=9, d=10))
expect_error("missing_pos", lambda: invoke(bind_simple))
expect_error("missing_pos2", lambda: invoke(bind_two))
expect_error("multiple_values", lambda: invoke(bind_simple, 1, x=2))
expect_error("unexpected_kw", lambda: invoke(bind_simple, 1, z=9))
expect_error("posonly_kw", lambda: invoke(bind_posonly, a=1))
expect_error("missing_kwonly", lambda: invoke(bind_required_kw))


class PropErr:
    @property
    def p(self):
        return 1


expect_error("class_missing", lambda: invoke(BindMethods))
expect_error("class_too_many", lambda: invoke(BindMethods, 1, 2, 3))
expect_error("class_unexpected", lambda: invoke(BindMethods, 1, z=2))
expect_error("method_missing", lambda: invoke(BindMethods(1).m))
expect_error("method_too_many", lambda: invoke(BindMethods(1).m, 1, 2, 3))
expect_error("method_unexpected", lambda: invoke(BindMethods(1).m, 1, z=2))
expect_error("classmethod_too_many", lambda: invoke(BindMethods.cm, 1, 2))
expect_error("staticmethod_missing", lambda: invoke(BindMethods.sm))
expect_error("lambda_missing", lambda: invoke(lambda q, r=1: q))
expect_error("partial_too_many", lambda: invoke(functools.partial(bind_simple, 1), 2, 3))
expect_error("prop_set", lambda: setattr(PropErr(), "p", 2))
expect_error("prop_del", lambda: delattr(PropErr(), "p"))
expect_error("missing_attr_method", lambda: PropErr().nope())


# --------------------------------------------------------------- tracebacks
def trace_inner(message):
    raise ValueError(message)


def trace_outer():
    return trace_inner("nested failure")


try:
    trace_outer()
except ValueError:
    print_tb("TRACE_NESTED")


class TraceMethods:
    def outer(self):
        return self.inner()

    def inner(self):
        return trace_inner("method failure")


try:
    TraceMethods().outer()
except ValueError:
    print_tb("TRACE_METHOD")


class TraceProps:
    @property
    def bad(self):
        return trace_inner("property failure")


try:
    TraceProps().bad
except ValueError:
    print_tb("TRACE_PROPERTY")


def make_trace_closure():
    def closure_inner():
        raise ValueError("closure failure")

    return closure_inner


trace_closure = make_trace_closure()
try:
    trace_closure()
except ValueError:
    print_tb("TRACE_CLOSURE")


class TraceInit:
    def __init__(self, value):
        if value < 0:
            raise ValueError("init failure")
        self.value = value


try:
    TraceInit(-1)
except ValueError:
    print_tb("TRACE_INIT")

finally_log = []


def trace_finally():
    try:
        trace_inner("finally failure")
    finally:
        finally_log.append("finally ran")


try:
    trace_finally()
except ValueError:
    print_tb("TRACE_FINALLY")
print("finally_log", finally_log)


def trace_chain_outer():
    try:
        trace_inner("cause failure")
    except ValueError as exc:
        raise RuntimeError("wrapper failure") from exc


try:
    trace_chain_outer()
except RuntimeError:
    print_tb("TRACE_CHAIN")


class TraceBase:
    def go(self):
        return trace_inner("super failure")


class TraceMid(TraceBase):
    def go(self):
        return super().go()


class TraceLeaf(TraceMid):
    def go(self):
        return super().go()


try:
    TraceLeaf().go()
except ValueError:
    print_tb("TRACE_SUPER")


def trace_generator():
    yield 1
    trace_inner("generator failure")


gen = trace_generator()
print("trace_gen_first", next(gen))
try:
    next(gen)
except ValueError:
    print_tb("TRACE_GENERATOR")


# ------------------------------------------------------- frames and inspect
def collect_frame_names():
    frame = sys._getframe()
    names = []
    while frame is not None:
        name = frame.f_code.co_name
        names.append(name)
        if name == "<module>":
            break
        frame = frame.f_back
    return names


def frame_caller():
    return collect_frame_names()


def frame_outer():
    return frame_caller()


print("frame_names", frame_outer())


def current_lineno():
    return sys._getframe().f_lineno


print("lineno_function", current_lineno())


class LineProperty:
    @property
    def where(self):
        frame = sys._getframe()
        return (frame.f_code.co_name, frame.f_lineno,
                frame.f_back.f_code.co_name)


print("lineno_property", LineProperty().where)


class InspectTarget:
    def method(self, a, b=2, *, c=3):
        return (a, b, c)

    @classmethod
    def cm(cls, x, y=2):
        return (cls.__name__, x, y)

    @staticmethod
    def sm(x, y=1):
        return x + y


target = InspectTarget()
print("sig_unbound", str(inspect.signature(InspectTarget.method)))
print("sig_bound", str(inspect.signature(target.method)))
print("sig_cm", str(inspect.signature(InspectTarget.cm)))
print("sig_cm_instance", str(inspect.signature(target.cm)))
print("sig_sm", str(inspect.signature(InspectTarget.sm)))
print("sig_wraps", str(inspect.signature(named)))
print("sig_wraps_method_unbound", str(inspect.signature(WrappedMethod.meth)))
print("sig_wraps_method_bound", str(inspect.signature(WrappedMethod().meth)))
print("inspect_kinds",
      inspect.isfunction(named),
      inspect.isfunction(named.__wrapped__),
      inspect.ismethod(named),
      inspect.ismethod(target.method),
      inspect.isfunction(target.method),
      inspect.ismethod(InspectTarget.method),
      inspect.ismethod(InspectTarget.cm),
      inspect.isfunction(InspectTarget.sm),
      inspect.ismethod(adder),
      inspect.ismethod(adder.__call__),
      inspect.isfunction(lambda: None))

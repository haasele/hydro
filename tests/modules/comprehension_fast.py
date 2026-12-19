"""Differential semantics for comprehension/slice/format fast paths.

Covers generator expressions feeding ``sum``/``any``/``all``/``min``/``max``/
``list``/``tuple``/``next`` (including early exit, exceptions, close and
StopIteration), list/tuple slicing and slice assignment (including
``bytearray`` extended slices and the prime sieve pattern), f-string
formatting with static and dynamic specs and conversions, and custom
``__index__``/``__getitem__``/``__setitem__``/``__format__`` protocols.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# decimal.py and fractions.py are test scripts; drop it so stdlib modules
# import instead of the siblings.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

from decimal import Decimal
from fractions import Fraction


def expect_error(label, fn):
    try:
        value = fn()
    except Exception as exc:
        text = str(exc).replace("\n", "\\n")
        print(label + ": " + type(exc).__name__ + ": " + text)
    else:
        print(label + ": no-error: " + type(value).__name__ + ": " + repr(value))


def show(label, value):
    print(label + ": " + repr(value))


def expect_error_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label + ": " + type(exc).__name__)
    else:
        print(label + ": no-error")


# Dynamic wrappers keep intentionally invalid calls as runtime errors under
# static specialization.
def dyn_sum1(iterable):
    return sum(iterable)


def dyn_sum2(iterable, start):
    return sum(iterable, start)


# ---------------------------------------------------------------------------
# 1. Generator expressions, zip, sum and early-exit consumers
# ---------------------------------------------------------------------------
print("== generators ==")

row_a = [1.0, 2.0, 3.0]
row_b = [4.0, 5.0, 6.0]
show("matmul single", sum(x * y for x, y in zip(row_a, row_b)))
matrix_a = [[1, 2, 3], [4, 5, 6]]
matrix_b = [[7, 8], [9, 10], [11, 12]]
matmul = [[sum(x * y for x, y in zip(row, col)) for col in zip(*matrix_b)] for row in matrix_a]
show("matmul matrix", matmul)
show("matmul float format", "%.4f" % sum(x * y for x, y in zip([0.5, 0.25], [2.0, 4.0])))

show("sum simple", sum(range(10)))
show("sum start", sum(range(5), 100))
show("sum empty", sum([]))
show("sum empty start", sum([], 7))
show("sum floats", sum(x / 2.0 for x in range(1, 6)))
show("sum complex", sum([1 + 2j, 3 - 1j]))
show("sum bools", sum([True, False, True]))
show("sum decimal", sum([Decimal("1.25"), Decimal("2.50")]))
show("sum decimal start", sum([Decimal("1.25"), 2], Decimal("0.50")))
show("sum fraction", sum([Fraction(1, 2), Fraction(1, 3)]))
show("sum mixed int float", sum([1, 0.5, 2]))
show("sum mixed int complex", sum([2, 1j]))
show("sum mix int Decimal", sum([1, Decimal("0.5")]))
show("sum dict keys", dyn_sum1({1: "a", 2: "b", 3: "c"}))
show("sum zip shortest", sum(x * y for x, y in zip([1, 2, 3], [4, 5])))

show("list genexp", list(x * x for x in range(5)))
show("tuple genexp", tuple(x + 1 for x in range(4)))
show("any genexp", any(x > 2 for x in range(5)))
show("any genexp false", any(x > 9 for x in range(5)))
show("all genexp", all(x >= 0 for x in range(5)))
show("all genexp false", all(x < 3 for x in range(5)))
show("min genexp", min(x * x for x in [5, 2, 4]))
show("max genexp", max(x * x for x in [5, 2, 4]))
show("next genexp", next(x * 3 for x in range(10)))
show("next genexp default", next((x for x in []), "fallback"))

expect_error("sum empty min", lambda: min(x for x in []))
expect_error("sum empty max", lambda: max(x for x in []))
expect_error("next empty genexp", lambda: next(x for x in []))

# nested generator expressions
show("nested sum", sum(x * y for x in range(1, 4) for y in range(1, 4)))
show("nested filtered", sum(x + y for x in range(4) if x % 2 == 0 for y in range(3) if y != 1))
nested_pairs = [(x, y) for x in range(3) for y in range(x + 1)]
show("nested display", nested_pairs)
show("nested tuple", tuple(sum(row) for row in [[1, 2], [3, 4, 5]]))
show("nested list of gen", [sum(x for x in range(n)) for n in range(5)])

# generator expression scope does not leak loop variable
outer_x = 99
show("scope result", list(outer_x + y for y in range(3) if False) + [outer_x + 1])
show("scope unchanged", outer_x)


def tracked(log, count):
    for value in range(count):
        log.append(value)
        yield value


log = []
show("any early", any(value > 2 for value in tracked(log, 6)))
show("any early log", log)

log = []
show("all early", all(value > 2 for value in tracked(log, 6)))
show("all early log", log)

log = []
gen = (value for value in tracked(log, 4))
show("next early", next(gen))
show("next early log", log)

log = []
show("min consumes", min(value for value in tracked(log, 4)))
show("min log", log)

log = []
show("list consumes", list(value * 2 for value in tracked(log, 4)))
show("list log", log)


# exceptions inside generator expressions propagate to consumers
def failing_gen():
    yield 1
    yield 2
    raise ValueError("gen-boom")


def stop_gen():
    yield 1
    raise StopIteration("inner-stop")


for label, fn in (
    ("gen exception list", lambda: list(x for x in failing_gen())),
    ("gen exception sum", lambda: sum(x for x in failing_gen())),
    ("gen exception any", lambda: any(x == 2 for x in failing_gen())),
    ("gen exception next", lambda: next(x for x in failing_gen())),
):
    expect_error(label, fn)

expect_error("gen stopiteration list", lambda: list(x for x in stop_gen()))
expect_error("gen stopiteration sum", lambda: sum(x for x in stop_gen()))
direct_stop = stop_gen()
show("gen direct first", next(direct_stop))
expect_error("gen direct stopiteration", lambda: next(direct_stop))


# close and finalization of generator expressions
close_events = []


def closable_source():
    try:
        yield 1
        yield 2
        yield 3
    finally:
        close_events.append("source-closed")


gen = (value * 10 for value in closable_source())
show("close first two", (next(gen), next(gen)))
show("close return", gen.close())
show("close events", close_events)
expect_error("close exhausted", lambda: next(gen))
show("close again", gen.close())

plain = (value for value in range(5))
show("close plain first", next(plain))
show("close plain return", plain.close())
expect_error("close plain next", lambda: next(plain))

events = []


def explicit_gen():
    try:
        yield "a"
        yield "b"
    finally:
        events.append("explicit-closed")


g = explicit_gen()
show("explicit first", next(g))
show("explicit close", g.close())
show("explicit events", events)
expect_error("explicit next", lambda: next(g))


# sum start values and invalid starts (sum rejects str/bytes starts)
expect_error("sum str start", lambda: dyn_sum2(["a", "b"], ">"))
expect_error("sum bytes start", lambda: dyn_sum2([b"a", b"b"], b">"))
expect_error("sum empty str start", lambda: dyn_sum2([], ""))
expect_error("sum empty bytes start", lambda: dyn_sum2([], b""))
expect_error("sum strings no start", lambda: dyn_sum1(["a", "b"]))
expect_error("sum bytes no start", lambda: dyn_sum1([b"a", b"b"]))
expect_error("sum str start int", lambda: dyn_sum2([1, 2], "x"))
expect_error("sum int start str items", lambda: dyn_sum2(["a"], "x"))
expect_error("sum non-iterable", lambda: dyn_sum1(42))
expect_error_type("sum mixed Decimal float", lambda: dyn_sum1([Decimal("1.5"), 1.5]))
expect_error_type("sum mixed float Decimal", lambda: dyn_sum2([1.5, Decimal("1.5")], 0.0))
expect_error("sum invalid start none", lambda: dyn_sum2([1, 2], None))


# subclasses and custom iterators in sum/consumers
class ListSub(list):
    pass


class TupleSub(tuple):
    pass


class IntSub(int):
    pass


class FloatSub(float):
    pass


class Countdown:
    def __init__(self, start):
        self.current = start

    def __iter__(self):
        return self

    def __next__(self):
        if self.current <= 0:
            raise StopIteration
        value = self.current
        self.current -= 1
        return value


class IterableBox:
    def __init__(self, values):
        self.values = values

    def __iter__(self):
        return iter(self.values)


print("sum list subclass", sum(ListSub([1, 2, 3])), type(ListSub([1, 2, 3])).__name__)
print("sum tuple subclass", sum(TupleSub([4, 5, 6])), type(TupleSub([4, 5, 6])).__name__)
print("sum int subclass", sum([IntSub(2), IntSub(5)]), type(IntSub(2)).__name__)
print("sum float subclass", sum([FloatSub(1.5), FloatSub(2.25)]), type(FloatSub(1.5)).__name__)
print("sum custom iterator", sum(Countdown(4)))
print("list custom iterable", list(value * 2 for value in IterableBox([1, 2, 3])))
print("any custom iterator", any(value == 3 for value in Countdown(5)))
print("max custom iterator", max(Countdown(4)))
print("sum subclass genexp", sum(IntSub(i) for i in range(4)))
print("list genexp subclass", list(FloatSub(i) for i in range(3)), type(FloatSub(1)).__name__)


# ---------------------------------------------------------------------------
# 2. Slicing and indexing
# ---------------------------------------------------------------------------
print("== slicing ==")

base = list(range(10))
show("slice full", base[:])
show("slice basic", base[2:8])
show("slice step", base[2:8:2])
show("slice reverse", base[::-1])
show("slice neg step", base[7:2:-2])
show("slice negative bounds", base[-4:-1])
show("slice oversized", base[-100:100])
show("slice oversized reverse", base[100:-100:-1])
show("slice empty", base[5:5])
show("slice last", base[-1:])
show("slice all but last", base[:-1])
show("slice big bounds", base[10**20:10**20])
show("slice bool bounds", base[True:True + 2])
show("index first", base[0])
show("index last", base[-1])
print("index bool", base[True], base[False])

base_tuple = tuple(range(10))
show("tuple slice", base_tuple[2:8:2])
show("tuple reverse", base_tuple[::-1])
show("tuple slice negative", base_tuple[-3:])
show("tuple index", base_tuple[-2])

expect_error("list index out of range", lambda: base[10])
expect_error("list index negative out of range", lambda: base[-11])
expect_error("tuple index out of range", lambda: base_tuple[20])
expect_error("slice zero step", lambda: base[1:5:0])
expect_error("slice full zero step", lambda: base[::0])
expect_error("slice float bound", lambda: base[1.5:3])
expect_error("slice str bound", lambda: base["a":3])
expect_error("slice float step", lambda: base[::1.5])
expect_error("list index float", lambda: base[0.5])
expect_error("list index str", lambda: base["a"])
expect_error("list index None", lambda: base[None])


class IndexValue:
    def __init__(self, value):
        self.value = value

    def __index__(self):
        return self.value


class BadIndex:
    def __index__(self):
        return "not-int"


class FloatIndex:
    def __index__(self):
        return 1.5


show("index protocol get", base[IndexValue(3)])
show("index protocol negative", base[IndexValue(-2)])
show("slice index protocol", base[IndexValue(1):IndexValue(7):IndexValue(2)])
base_copy = list(range(8))
base_copy[IndexValue(2):IndexValue(6)] = [90, 91]
show("slice assignment index protocol", base_copy)
expect_error("index protocol bad str", lambda: base[BadIndex()])
expect_error("index protocol bad float", lambda: base[FloatIndex()])
expect_error("slice index protocol bad", lambda: base[BadIndex():3])


class GetItemProbe:
    def __getitem__(self, key):
        if isinstance(key, slice):
            return ("slice", key.start, key.stop, key.step, type(key).__name__)
        return ("index", key, type(key).__name__)


probe = GetItemProbe()
show("getitem slice", probe[1:8:2])
show("getitem open slice", probe[:])
show("getitem index", probe[3])
show("getitem negative index", probe[-1])


class SetItemProbe:
    def __init__(self):
        self.log = []

    def __setitem__(self, key, value):
        if isinstance(key, slice):
            entry = ("slice", key.start, key.stop, key.step, value, type(key).__name__)
        else:
            entry = ("index", key, value)
        self.log.append(entry)


set_probe = SetItemProbe()
set_probe[1:5:2] = [10]
set_probe[3] = 7
set_probe[:] = (1, 2)
show("setitem probe", set_probe.log)


class ListSub(list):
    pass


class TupleSub(tuple):
    pass


list_sub = ListSub([0, 1, 2, 3, 4])
tuple_sub = TupleSub((0, 1, 2, 3, 4))
show("list subclass slice", list_sub[1:4])
print("list subclass slice type", type(list_sub[1:4]).__name__)
show("list subclass step", list_sub[::-2])
print("list subclass step type", type(list_sub[::-2]).__name__)
show("tuple subclass slice", tuple_sub[1:4])
print("tuple subclass slice type", type(tuple_sub[1:4]).__name__)
show("tuple subclass reverse", tuple_sub[::-1])
print("tuple subclass reverse type", type(tuple_sub[::-1]).__name__)
list_sub[1:5:2] = [8, 9]
show("list subclass extended assign", list_sub)

# basic list slice assignment
items = list(range(10))
items[2:5] = [20, 21]
show("list assign splice", items)
items = list(range(10))
items[2:2] = [99]
show("list assign insert", items)
items = list(range(10))
items[2:5] = []
show("list assign delete", items)
items = list(range(10))
items[::2] = [10, 11, 12, 13, 14]
show("list extended assign", items)
items = list(range(10))
items[::-2] = [100, 101, 102, 103, 104]
show("list negative extended assign", items)
items = list(range(10))
items[1:5] = (7, 8)
show("list assign tuple", items)
items = list(range(10))
items[1:4] = "abc"
show("list assign string", items)
items = list(range(10))
del items[::3]
show("list extended delete", items)
items = list(range(10))
del items[2:5]
show("list slice delete", items)

expect_error("list extended mismatch short", lambda: list(range(10)).__setitem__(slice(0, 10, 2), [1, 2]))
expect_error("list extended mismatch long", lambda: list(range(4)).__setitem__(slice(0, 4, 2), [1, 2, 3]))
expect_error("list assign noniterable", lambda: list(range(4)).__setitem__(slice(1, 3), 5))
expect_error("list assign none", lambda: list(range(4)).__setitem__(slice(1, 3), None))
expect_error("list assign zero step", lambda: list(range(4)).__setitem__(slice(0, 4, 0), [1]))
expect_error("list assign bad bound", lambda: list(range(4)).__setitem__(slice("a", 2), [1]))


# ---------------------------------------------------------------------------
# 3. f-string formatting and format protocol
# ---------------------------------------------------------------------------
print("== formatting ==")

name = "bench"
print("fstring simple", f"{name}:{7}:{7 * 3:08x}-{7 / 3:.3f}")
print("fstring empty spec", f"{42}:")
print("fstring d", f"{42:d}", f"{-7:d}", f"{0:d}")
print("fstring s", f"{'text':s}", f"{'text'}")
print("fstring x X o b", f"{255:x}", f"{255:X}", f"{255:#x}", f"{255:#X}", f"{255:o}", f"{255:#o}", f"{5:b}", f"{5:#b}")
print("fstring width align", f"[{'x':<5}]", f"[{'x':>5}]", f"[{'x':^5}]", f"[{'x':*^7}]", f"[{'x':-<6}]")
print("fstring numeric width", f"[{12:5d}]", f"[{12:<5d}]", f"[{12:>5d}]", f"[{12:^5d}]", f"[{12:05d}]", f"[{-12:05d}]")
print("fstring sign", f"[{42:+d}]", f"[{-42:+d}]", f"[{42:d}]", f"[{42: d}]", f"[{-42: d}]")
print("fstring sign width", f"[{42:+06d}]", f"[{-42:+06d}]", f"[{1.5:+08.2f}]")
print("fstring alt width", f"[{255:#08x}]", f"[{5:#06b}]")
print("fstring grouping", f"{1234567:,d}", f"{1234567:_d}", f"{1234.5678:,.2f}", f"{1234.5678:_.2f}")
print("fstring grouping hex", f"{0xffff:_x}", f"{123456789:_d}")
print("fstring precision", f"{3.14159:.3f}", f"{3.14159:.2}", f"{12345.0:.3e}", f"{'abcdef':.3}")
print("fstring precision zero", f"{1.5:.0f}", f"{2.5:.0f}", f"{3.5:.0f}")
print("fstring float special", f"{float('inf'):>8}", f"{float('-inf'):<8}", f"{float('nan')}")
print("fstring bool", f"{True}", f"{False}", f"{True:d}", f"{False:d}", f"{True:>5}")
print("fstring none", f"{None}")
print("fstring bytes", f"{b'abc'}")
print("fstring complex", f"{1 + 2j}", f"{1.5 + 2.5j:.1f}")
print("fstring decimal", f"{Decimal('1234.5'):,.2f}", f"{Decimal('1.2345'):.3f}", f"{Decimal('1E+3')}")
print("fstring bigint", f"{123456789012345678901234567890:d}", f"{2 ** 80:,d}", f"{2 ** 80:#x}")

width = 7
precision = 2
value = 3.14159
print("fstring dynamic width", f"[{42:>{width}d}]", f"[{value:{width}.{precision}f}]")
print("fstring dynamic fill", f"[{'abc':{'*'}^{width}}]")
print("fstring nested spec expression", f"{42:{'08d'}}")
print("fstring conversion repr", f"{'héllo'!r}", f"{'héllo'!a}", f"{12!r}", f"{None!r}")
print("fstring conversion str", f"{12345.678!s:>12}", f"{'abc'!s:*^7}")
print("fstring conversion ascii width", f"{'é'!a:>8}", f"{'é'!r:>8}")
print("fstring conversion spec", f"{'abc'!r:>10}")


class FormatProbe:
    def __init__(self, tag):
        self.tag = tag

    def __format__(self, spec):
        return "fmt(" + self.tag + ":" + spec + ")"

    def __repr__(self):
        return "Probe(" + self.tag + ")"

    def __str__(self):
        return "probe-str-" + self.tag


probe = FormatProbe("p")
print("fstring format override empty", f"{probe}")
print("fstring format override spec", f"{probe:>10}")
print("fstring format override dynamic", f"{probe:>{width}}")
print("fstring format override repr", f"{probe!r}")
print("fstring format override str", f"{probe!s}")
print("fstring format override repr spec", f"{probe!r:>12}")
print("format builtin override", format(probe, ".2f"))

# literal-only, escapes and concatenation
print("fstring literal", f"just text")
print("fstring empty", f"")
print("fstring escaped braces", f"{{literal}}", f"{{{42}}}", f"before {{ after")
print("fstring concatenated", f"a{1}b" f"c{2:02d}d")
print("fstring concat plain", f"{name}:" "tail", "head:" f"{name}")
print("fstring unicode", f"{'naïve'} {chr(0x2603)}")

# format errors and wrong operand types
expect_error("format int s", lambda: format(42, "s"))
expect_error("format str d", lambda: format("x", "d"))
expect_error("format int q", lambda: format(42, "q"))
expect_error("format int precision", lambda: format(42, "5.2d"))
expect_error("format bad width", lambda: format(42, "5.2.3d"))
expect_error("format str sign", lambda: format("x", "+"))
expect_error("format none s", lambda: format(None, "s"))
expect_error("format bytes width", lambda: format(b"abc", ">10"))
expect_error("format bool s", lambda: format(True, "s"))
expect_error("format float d", lambda: format(1.5, "d"))
expect_error("format complex s", lambda: format(1 + 2j, "s"))
expect_error_type("format decimal d", lambda: format(Decimal("1.5"), "d"))
expect_error("format invalid comma hex", lambda: f"{255:,x}")
expect_error("fstring int s spec", lambda: f"{42:s}")
expect_error("fstring str d spec", lambda: f"{'x':d}")
expect_error("fstring none d spec", lambda: f"{None:d}")
expect_error("fstring bad spec", lambda: f"{42:q}")


# ---------------------------------------------------------------------------
# 4. Extended slice assignment on lists and bytearrays
# ---------------------------------------------------------------------------
print("== slice assignment ==")

buf = bytearray(b"abcdef")
buf[1:4] = b"XYZ"
show("bytearray basic replace", bytes(buf))
buf = bytearray(b"abcdef")
buf[2:2] = b"++"
show("bytearray insert", bytes(buf))
buf = bytearray(b"abcdef")
buf[1:5] = b"x"
show("bytearray shrink", bytes(buf))
buf = bytearray(b"abcdef")
buf[1:3] = b""
show("bytearray delete", bytes(buf))
buf = bytearray(b"abcdef")
buf[2:4] = b"longer"
show("bytearray grow", bytes(buf))
buf = bytearray(b"abcdef")
buf[1:4] = bytearray(b"xyz")
show("bytearray rhs bytearray", bytes(buf))
buf = bytearray(b"abcdef")
buf[1:4] = [65, 66, 67]
show("bytearray rhs list", bytes(buf))
buf = bytearray(b"abcdef")
buf[1:5] = memoryview(b"XY")
show("bytearray rhs memoryview", bytes(buf))
buf = bytearray(b"1234567890")
buf[::2] = b"abcde"
show("bytearray step 2", bytes(buf))
buf = bytearray(b"1234567890")
buf[1::2] = b"ABCDE"
show("bytearray offset step", bytes(buf))
buf = bytearray(b"1234567890")
buf[::-1] = b"abcdefghij"
show("bytearray reverse assign", bytes(buf))
buf = bytearray(b"1234567890")
buf[::-2] = b"ABCDE"
show("bytearray negative step", bytes(buf))
buf = bytearray(b"1234567890")
buf[3::-3] = b"XY"
show("bytearray negative step short", bytes(buf))
buf = bytearray(b"1234567890")
del buf[::2]
show("bytearray extended delete", bytes(buf))
buf = bytearray(b"1234567890")
del buf[::-2]
show("bytearray negative delete", bytes(buf))

show("bytes zero fill", bytes(5))
buf = bytearray([1]) * 8
buf[2:6] = bytes(4)
show("bytearray zero fill slice", list(buf))


def sieve(limit):
    flags = bytearray([1]) * (limit + 1)
    flags[0:2] = b"\x00\x00"
    for candidate in range(2, int(limit ** 0.5) + 1):
        if flags[candidate]:
            start = candidate * candidate
            count = len(range(start, limit + 1, candidate))
            flags[start::candidate] = bytes(count)
    return [index for index in range(limit + 1) if flags[index]]


show("sieve 50", sieve(50))
show("sieve 100 len", len(sieve(100)))
show("sieve 200 sum", sum(sieve(200)))
show("sieve 1000 count", len(sieve(1000)))

# extended slice assignment errors
expect_error("bytearray extended short", lambda: bytearray(b"abcdef").__setitem__(slice(None, None, 2), b"xy"))
expect_error("bytearray extended long", lambda: bytearray(b"abcdef").__setitem__(slice(None, None, 2), b"xyz1"))
expect_error("bytearray negative extended mismatch", lambda: bytearray(b"abcdef").__setitem__(slice(None, None, -2), b"xy"))
expect_error("bytearray zero step", lambda: bytearray(b"abcdef").__setitem__(slice(None, None, 0), b"x"))
expect_error("bytearray noniterable", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), 42))
expect_error("bytearray str rhs", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), "ab"))
expect_error("bytearray list str element", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), ["a"]))
expect_error("bytearray list float element", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), [1.5]))
expect_error("bytearray value 256", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), [256]))
expect_error("bytearray value negative", lambda: bytearray(b"abcdef").__setitem__(slice(1, 3), [-1]))
expect_error("bytearray slice bad bound", lambda: bytearray(b"abcdef").__setitem__(slice("a", 2), b"x"))


def dyn_slice_set(obj, start, stop, value):
    obj[start:stop] = value


def assign_bytes_slice():
    data = b"abcdef"
    dyn_slice_set(data, 1, 3, b"xy")


expect_error("bytes slice assign", assign_bytes_slice)

# memoryview slice assignment
backing = bytearray(b"abcdef")
view = memoryview(backing)
view[1:4] = b"XYZ"
show("memoryview assign", bytes(backing))
view[::2] = b"123"
show("memoryview extended assign", bytes(backing))
expect_error("memoryview extended mismatch", lambda: view[::2].__setitem__(slice(None), b"1"))
view[3] = 95
show("memoryview index assign", bytes(backing))
show("memoryview read slice", bytes(view[1:5]))
view.release()

# list/bytearray combinations through subclasses
class ByteArraySub(bytearray):
    pass


sub_buf = ByteArraySub(b"abcdef")
sub_buf[1:4] = b"XYZ"
show("bytearray subclass assign", bytes(sub_buf))
print("bytearray subclass type", type(sub_buf).__name__, type(ByteArraySub(b"a")[0:1]).__name__)

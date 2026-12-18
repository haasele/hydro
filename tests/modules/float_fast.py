"""Differential semantics for float fast paths and mixed-operand chains.

Covers float literal/repr/str formatting, bool/int/float conversions, guarded
float arithmetic, mixed-type arithmetic and reflected dispatch, comparisons
including exact large-int cases, loops and containers, and GC pressure. The
output is deterministic for CPython 3.14.9 (the baseline), Hydro JIT and AOT,
and default GC / HYDRO_GC_THRESHOLD=50 / HYDRO_GC_STRESS=1: it contains no
addresses, ids, timings, randomness, or interpreter-specific warning text.
"""

import sys

# Hydro runs this script with the sibling test directory on sys.path, whose
# math.py, operator.py, fractions.py, decimal.py, copy.py and pickle.py are
# test scripts; drop that directory so stdlib modules import instead.
sys.path = [
    entry
    for entry in sys.path
    if entry not in ("", ".", "tests/modules", "tests/modules/")
    and not entry.replace("\\", "/").endswith("/tests/modules")
    and not entry.replace("\\", "/").endswith("/tests/modules/")
]

import math
import operator
from decimal import Decimal
from fractions import Fraction


def report(label, fn):
    try:
        value = fn()
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "ok", repr(value), type(value).__name__)


def report_unary(label, fn, value):
    try:
        result = fn(value)
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "ok", repr(result), type(result).__name__)


def report_binary(label, fn, left, right):
    try:
        result = fn(left, right)
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "ok", repr(result), type(result).__name__)


def report_quad(label, fn, a, b, c, d):
    try:
        result = fn(a, b, c, d)
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "ok", repr(result), type(result).__name__)


def report_type_binary(label, fn, left, right):
    try:
        result = fn(left, right)
    except Exception as exc:
        print(label, "error", type(exc).__name__)
    else:
        print(label, "ok", repr(result), type(result).__name__)


def report_type_quad(label, fn, a, b, c, d):
    try:
        result = fn(a, b, c, d)
    except Exception as exc:
        print(label, "error", type(exc).__name__)
    else:
        print(label, "ok", repr(result), type(result).__name__)


def call_float_no_args():
    return float()


positive_zero = 0.0
negative_zero = -0.0
one = 1.0
two = 2.0
negative_one = -1.0
negative_two = -2.0
half = 0.5
negative_half = -0.5
one_half = 1.5
two_and_half = 2.5
max_finite = 1e308
positive_inf = float("inf")
negative_inf = float("-inf")
nan_value = float("nan")
zero_int = 0
one_int = 1
two_int = 2
negative_one_int = -1
negative_two_int = -2
true_value = True
false_value = False
events = []


# --- 1. Literal/repr/str formatting, type names and conversions ------------
float_values = (
    ("0.0", 0.0),
    ("-0.0", -0.0),
    ("1.0", 1.0),
    ("-42.0", -42.0),
    ("1e20 integral", 1e20),
    ("0.125 fraction", 0.125),
    ("0.1 fraction", 0.1),
    ("1e-7 exponent", 1e-7),
    ("1.5e300 large", 1.5e300),
    ("-2.5e-200 small", -2.5e-200),
    ("5e-324 subnormal", 5e-324),
    ("1e308 max finite", 1e308),
    ("-1e308 min finite", -1e308),
    ("inf", float("inf")),
    ("-inf", float("-inf")),
    ("nan", float("nan")),
)
for label, value in float_values:
    print(
        "format",
        label,
        "repr",
        repr(value),
        "str",
        str(value),
        "type",
        type(value).__name__,
        "is_float",
        type(value) is float,
    )

report("float()", call_float_no_args)
for label, value in (
    ("int 0", 0),
    ("int 42", 42),
    ("int -7", -7),
    ("int large", 10 ** 20),
    ("int 2**60", 2 ** 60),
    ("int 2**53+1", 2 ** 53 + 1),
    ("bool True", True),
    ("bool False", False),
):
    report_unary("float " + label, float, value)
for label, value in (
    ("3.5", "3.5"),
    ("space exponent", " -2.25e2 "),
    ("inf", "inf"),
    ("-Infinity", "-Infinity"),
    ("nan", "nan"),
    ("not-a-number", "not-a-number"),
):
    report_unary("float(" + repr(value) + ")", float, value)
report_unary("float None", float, None)
report_unary("float list", float, [])
report_type_binary("float two args", float, 1, 2)

for label, value in (
    ("0.0", 0.0),
    ("-0.0", -0.0),
    ("3.9", 3.9),
    ("-3.9", -3.9),
    ("1e20", 1e20),
    ("-1e20", -1e20),
    ("float(2**60)", float(2 ** 60)),
    ("float(2**53+1)", float(2 ** 53 + 1)),
    ("nan", float("nan")),
    ("inf", float("inf")),
    ("-inf", float("-inf")),
):
    report_unary("int " + label, int, value)

for label, value in (
    ("0.0", 0.0),
    ("-0.0", -0.0),
    ("0.5", 0.5),
    ("-0.5", -0.5),
    ("inf", float("inf")),
    ("nan", float("nan")),
):
    report_unary("bool " + label, bool, value)
print(
    "conversion types",
    type(float(1)).__name__,
    type(int(1.9)).__name__,
    type(bool(1.5)).__name__,
)


# --- 2. Float arithmetic, sign rules, overflow and special values ----------
finite_pairs = (
    (7.5, 2.0),
    (7.5, -2.0),
    (-7.5, 2.0),
    (-7.5, -2.0),
    (2.5, 0.5),
    (-2.5, 1.25),
    (12.0, 3.0),
)
for a, b in finite_pairs:
    report_binary("add " + repr(a) + " " + repr(b), operator.add, a, b)
    report_binary("sub " + repr(a) + " " + repr(b), operator.sub, a, b)
    report_binary("mul " + repr(a) + " " + repr(b), operator.mul, a, b)
    report_binary("truediv " + repr(a) + " " + repr(b), operator.truediv, a, b)
    report_binary("floordiv " + repr(a) + " " + repr(b), operator.floordiv, a, b)
    report_binary("mod " + repr(a) + " " + repr(b), operator.mod, a, b)
    report_binary("divmod " + repr(a) + " " + repr(b), divmod, a, b)

for a, b in ((7.0, 2), (-7.0, 2), (7, 2.0), (-7, 2.0)):
    report_binary("mixed truediv " + repr(a) + " " + repr(b), operator.truediv, a, b)
    report_binary("mixed floordiv " + repr(a) + " " + repr(b), operator.floordiv, a, b)
    report_binary("mixed mod " + repr(a) + " " + repr(b), operator.mod, a, b)
    report_binary("mixed divmod " + repr(a) + " " + repr(b), divmod, a, b)

report_binary("truediv float zero", operator.truediv, one, positive_zero)
report_binary("truediv float negative zero", operator.truediv, one, negative_zero)
report_binary("truediv zero zero", operator.truediv, positive_zero, positive_zero)
report_binary("truediv int float zero", operator.truediv, one_int, positive_zero)
report_binary("truediv float int zero", operator.truediv, one, zero_int)
report_binary("floordiv float zero", operator.floordiv, one, positive_zero)
report_binary("floordiv float negative zero", operator.floordiv, one, negative_zero)
report_binary("floordiv int float zero", operator.floordiv, one_int, positive_zero)
report_binary("floordiv float int zero", operator.floordiv, one, zero_int)
report_binary("mod float zero", operator.mod, one, positive_zero)
report_binary("mod float negative zero", operator.mod, one, negative_zero)
report_binary("mod int float zero", operator.mod, one_int, positive_zero)
report_binary("mod float int zero", operator.mod, one, zero_int)
report_binary("divmod float zero", divmod, one, positive_zero)
report_binary("divmod float negative zero", divmod, one, negative_zero)

report_binary("zero power negative", operator.pow, positive_zero, negative_one)
report_binary(
    "negative zero power negative fraction",
    operator.pow,
    negative_zero,
    negative_half,
)
report_binary("negative zero power negative", operator.pow, negative_zero, negative_one)
report_binary("negative zero power odd", operator.pow, negative_zero, 3)
report_binary("zero power zero int", operator.pow, positive_zero, 0)
report_binary("zero power zero float", operator.pow, positive_zero, 0.0)

report_binary("pow 2.0 negative exponent", operator.pow, two, negative_two)
report_binary("pow 2.0 negative int exponent", operator.pow, two, negative_two_int)
report_binary("pow negative two cubed", operator.pow, negative_two, 3)
report_binary("pow negative two squared float", operator.pow, negative_two, 2.0)
report_binary("pow negative one half", operator.pow, negative_one, half)
report_binary("pow negative two one half", operator.pow, negative_two, one_half)

power_bases = (
    ("2.0", two),
    ("4.0", 4.0),
    ("1.0000001", 1.0000001),
    ("0.0", positive_zero),
    ("-0.0", negative_zero),
    ("inf", positive_inf),
    ("-inf", negative_inf),
    ("nan", nan_value),
    ("1e308", max_finite),
)
for label, base in power_bases:
    report_binary("pow half " + label, operator.pow, base, 0.5)
    report_binary("pow int two " + label, operator.pow, base, 2)
    report_binary("pow float two " + label, operator.pow, base, 2.0)

report_binary("overflow multiply", operator.mul, max_finite, 2.0)
report_binary("overflow add", operator.add, max_finite, max_finite)
report_binary("overflow pow 1e308 ** 2", operator.pow, max_finite, 2)
report_binary("overflow pow (-1e308) ** 2", operator.pow, -max_finite, 2)

signed_zero_cases = (
    ("0.0 + -0.0", operator.add, positive_zero, negative_zero),
    ("-0.0 + -0.0", operator.add, negative_zero, negative_zero),
    ("-0.0 + 0.0", operator.add, negative_zero, positive_zero),
    ("0.0 - 0.0", operator.sub, positive_zero, positive_zero),
    ("0.0 - -0.0", operator.sub, positive_zero, negative_zero),
    ("-0.0 - 0.0", operator.sub, negative_zero, positive_zero),
    ("-0.0 - -0.0", operator.sub, negative_zero, negative_zero),
    ("-0.0 * 2.5", operator.mul, negative_zero, 2.5),
    ("2.5 * -0.0", operator.mul, 2.5, negative_zero),
    ("-0.0 * -2.5", operator.mul, negative_zero, -2.5),
    ("-0.0 / 2.5", operator.truediv, negative_zero, 2.5),
    ("0.0 / -2.5", operator.truediv, positive_zero, -2.5),
    ("-0.0 // 2.5", operator.floordiv, negative_zero, 2.5),
    ("-0.0 % 2.5", operator.mod, negative_zero, 2.5),
    ("0.0 % -2.5", operator.mod, positive_zero, -2.5),
    ("1.0 / inf", operator.truediv, one, positive_inf),
    ("1.0 / -inf", operator.truediv, one, negative_inf),
    ("-1.0 / inf", operator.truediv, negative_one, positive_inf),
    ("-0.0 / inf", operator.truediv, negative_zero, positive_inf),
)
for label, fn, left, right in signed_zero_cases:
    report_binary("signed " + label, fn, left, right)

special_cases = (
    ("inf + 1.0", operator.add, positive_inf, one),
    ("1.0 + inf", operator.add, one, positive_inf),
    ("-inf + 1.0", operator.add, negative_inf, one),
    ("inf + -inf", operator.add, positive_inf, negative_inf),
    ("inf - inf", operator.sub, positive_inf, positive_inf),
    ("inf - -inf", operator.sub, positive_inf, negative_inf),
    ("-inf - inf", operator.sub, negative_inf, positive_inf),
    ("inf * 2.0", operator.mul, positive_inf, 2.0),
    ("inf * -2.0", operator.mul, positive_inf, negative_two),
    ("inf * 0.0", operator.mul, positive_inf, positive_zero),
    ("inf / inf", operator.truediv, positive_inf, positive_inf),
    ("inf / 2.0", operator.truediv, positive_inf, 2.0),
    ("inf // 2.0", operator.floordiv, positive_inf, 2.0),
    ("2.0 // inf", operator.floordiv, two, positive_inf),
    ("2.0 % inf", operator.mod, two, positive_inf),
    ("inf % 2.0", operator.mod, positive_inf, two),
    ("nan + 1.0", operator.add, nan_value, one),
    ("nan - 1.0", operator.sub, nan_value, one),
    ("nan * 0.0", operator.mul, nan_value, positive_zero),
    ("nan / 2.0", operator.truediv, nan_value, 2.0),
    ("nan // 2.0", operator.floordiv, nan_value, 2.0),
    ("nan % 2.0", operator.mod, nan_value, 2.0),
    ("inf ** -1.0", operator.pow, positive_inf, negative_one),
    ("inf ** 0.0", operator.pow, positive_inf, 0.0),
    ("nan ** 0.0", operator.pow, nan_value, 0.0),
    ("1.0 ** nan", operator.pow, one, nan_value),
)
for label, fn, left, right in special_cases:
    report_binary("special " + label, fn, left, right)


# --- 3. Equality and comparisons, including exact large-int cases ----------
two53 = 2 ** 53
two53_plus_1 = 2 ** 53 + 1
two53_minus_1 = 2 ** 53 - 1
two60 = 2 ** 60
two60_minus_1 = 2 ** 60 - 1
two60_plus_1 = 2 ** 60 + 1
two100 = 2 ** 100
two100_plus_1 = 2 ** 100 + 1

comparison_cases = (
    ("1.0 == 1.0", operator.eq, one, one),
    ("1.0 != 2.0", operator.ne, one, two),
    ("1.0 == 1", operator.eq, one, one_int),
    ("1 == 1.0", operator.eq, one_int, one),
    ("1.0 != 2", operator.ne, one, two_int),
    ("0.0 == 0", operator.eq, positive_zero, zero_int),
    ("-0.0 == 0", operator.eq, negative_zero, zero_int),
    ("0.0 == -0.0", operator.eq, positive_zero, negative_zero),
    ("-0.0 != 0.0", operator.ne, negative_zero, positive_zero),
    ("1.0 == True", operator.eq, one, true_value),
    ("True == 1.0", operator.eq, true_value, one),
    ("0.0 == False", operator.eq, positive_zero, false_value),
    ("-0.0 == False", operator.eq, negative_zero, false_value),
    ("2.5 == True", operator.eq, two_and_half, true_value),
    ("False != 1.0", operator.ne, false_value, one),
    ("1.5 < 2", operator.lt, one_half, two_int),
    ("2 > 1.5", operator.gt, two_int, one_half),
    ("1.5 <= 1.5", operator.le, one_half, one_half),
    ("1.5 >= 2.0", operator.ge, one_half, two),
    ("-1.5 < -1", operator.lt, -one_half, negative_one_int),
    ("-1 < -1.5", operator.lt, negative_one_int, -one_half),
    ("2.0 < True", operator.lt, two, true_value),
    ("0.5 > False", operator.gt, half, false_value),
    ("inf == inf", operator.eq, positive_inf, positive_inf),
    ("inf != -inf", operator.ne, positive_inf, negative_inf),
    ("inf > 1e308", operator.gt, positive_inf, max_finite),
    ("-inf < -1e308", operator.lt, negative_inf, -max_finite),
    ("inf <= inf", operator.le, positive_inf, positive_inf),
    ("inf >= inf", operator.ge, positive_inf, positive_inf),
    ("inf < inf", operator.lt, positive_inf, positive_inf),
    ("float('inf') == inf", operator.eq, float("inf"), positive_inf),
    ("nan == nan", operator.eq, nan_value, nan_value),
    ("nan != nan", operator.ne, nan_value, nan_value),
    ("nan == float('nan')", operator.eq, nan_value, float("nan")),
    ("nan != float('nan')", operator.ne, nan_value, float("nan")),
    ("nan < 1.0", operator.lt, nan_value, one),
    ("nan > 1.0", operator.gt, nan_value, one),
    ("1.0 < nan", operator.lt, one, nan_value),
    ("nan <= nan", operator.le, nan_value, nan_value),
    ("nan >= nan", operator.ge, nan_value, nan_value),
)
for label, fn, left, right in comparison_cases:
    report_binary("cmp " + label, fn, left, right)

for label, fn, left, right in (
    ("operator.eq 1.0 1", operator.eq, one, one_int),
    ("operator.eq 1 1.0", operator.eq, one_int, one),
    ("operator.ne nan nan", operator.ne, nan_value, nan_value),
    ("operator.lt 1.5 2", operator.lt, one_half, two_int),
    ("operator.gt 2 1.5", operator.gt, two_int, one_half),
    ("operator.le nan nan", operator.le, nan_value, nan_value),
    ("operator.ge inf inf", operator.ge, positive_inf, positive_inf),
):
    report_binary(label, fn, left, right)

report_binary("float.__eq__(1.0, 1)", float.__eq__, one, one_int)
report_binary("float.__eq__(1.0, True)", float.__eq__, one, true_value)
report_binary("float.__eq__(0.0, False)", float.__eq__, positive_zero, false_value)
report_binary("float.__ne__(1.0, 2.0)", float.__ne__, one, two)
report_binary("float.__eq__(nan, nan)", float.__eq__, nan_value, nan_value)
report_binary("float.__eq__(inf, inf)", float.__eq__, positive_inf, positive_inf)
report_binary("float.__eq__(inf, -inf)", float.__eq__, positive_inf, negative_inf)
report_binary("float.__lt__(1.5, 2)", float.__lt__, one_half, two_int)
report_binary("float.__le__(1.5, 1.5)", float.__le__, one_half, one_half)
report_binary("float.__gt__(inf, 1e308)", float.__gt__, positive_inf, max_finite)
report_binary("float.__ge__(-inf, 1.0)", float.__ge__, negative_inf, one)

large_int_cases = (
    ("2**53+1 == float(2**53+1)", operator.eq, two53_plus_1, float(two53_plus_1)),
    ("float(2**53+1) == 2**53+1", operator.eq, float(two53_plus_1), two53_plus_1),
    ("2**53+1 > float(2**53+1)", operator.gt, two53_plus_1, float(two53_plus_1)),
    ("float(2**53+1) < 2**53+1", operator.lt, float(two53_plus_1), two53_plus_1),
    ("2**53+1 == float(2**53)", operator.eq, two53_plus_1, float(two53)),
    ("2**53-1 == float(2**53-1)", operator.eq, two53_minus_1, float(two53_minus_1)),
    ("float(2**53-1) <= 2**53-1", operator.le, float(two53_minus_1), two53_minus_1),
    ("2**60-1 == float(2**60-1)", operator.eq, two60_minus_1, float(two60_minus_1)),
    ("2**60-1 < float(2**60-1)", operator.lt, two60_minus_1, float(two60_minus_1)),
    ("float(2**60-1) > 2**60-1", operator.gt, float(two60_minus_1), two60_minus_1),
    ("float(2**60-1) == 2**60", operator.eq, float(two60_minus_1), two60),
    ("2**60 <= float(2**60-1)", operator.le, two60, float(two60_minus_1)),
    ("2**60+1 == float(2**60+1)", operator.eq, two60_plus_1, float(two60_plus_1)),
    ("2**60+1 > float(2**60+1)", operator.gt, two60_plus_1, float(two60_plus_1)),
    ("-(2**53+1) == float(-(2**53+1))", operator.eq, -two53_plus_1, float(-two53_plus_1)),
    ("-(2**53+1) < float(-(2**53+1))", operator.lt, -two53_plus_1, float(-two53_plus_1)),
    ("2**100+1 == float(2**100+1)", operator.eq, two100_plus_1, float(two100_plus_1)),
    ("2**100+1 > float(2**100+1)", operator.gt, two100_plus_1, float(two100_plus_1)),
    ("2**100+1 == float(2**100)", operator.eq, two100_plus_1, float(two100)),
)
for label, fn, left, right in large_int_cases:
    report_binary("large int " + label, fn, left, right)

report_binary(
    "large int operator.eq mismatch",
    operator.eq,
    two53_plus_1,
    float(two53_plus_1),
)
report_binary(
    "large int operator.gt rounded float",
    operator.gt,
    float(two60_minus_1),
    two60_minus_1,
)
report_binary(
    "large int operator.eq rounded to 2**60",
    operator.eq,
    two60,
    float(two60_minus_1),
)


# --- 4. Mixed operands, user classes, reflected dispatch and event order ---
def chain_muladd(a, b, c, d):
    return a * b + c * d


def nested_arith(a, b, c, d):
    return (a * b + c) * d - a


def mixed_fraction_float_chain():
    return Fraction(1, 2) * 2.0 + Fraction(1, 4) * 0.5


report_quad("mixed chain floats", chain_muladd, 2.5, 4.0, -1.5, 2.0)
report_quad("mixed chain int float bool", chain_muladd, True, 3.0, False, 2.5)
report_quad("mixed chain int float", chain_muladd, 2, 2.5, one_int, 4.0)
report_quad("mixed nested float bool", nested_arith, 2.0, True, 1.5, False)
report_quad("mixed nested complex", nested_arith, 1 + 2j, 2.0, 0.5, 4.0)
report_quad(
    "mixed chain Fraction int",
    chain_muladd,
    Fraction(3, 4),
    2,
    Fraction(1, 2),
    Fraction(1, 4),
)
report_quad(
    "mixed chain Fraction float",
    chain_muladd,
    Fraction(3, 4),
    2.0,
    Fraction(1, 2),
    Fraction(0.5),
)
report_binary("mixed Fraction float add", operator.add, Fraction(1, 2), 0.25)
report_binary("mixed float Fraction add", operator.add, 0.25, Fraction(1, 2))
report_binary("mixed Fraction float truediv", operator.truediv, Fraction(3, 4), 2.0)
report_binary("mixed float Fraction truediv", operator.truediv, 2.0, Fraction(3, 4))
report("mixed Fraction float chain", mixed_fraction_float_chain)
report_quad(
    "mixed chain Decimal int",
    chain_muladd,
    Decimal("1.5"),
    2,
    Decimal("0.5"),
    4,
)
report_binary("mixed Decimal add", operator.add, Decimal("1.5"), Decimal("2.25"))
report_binary("mixed Decimal int mul", operator.mul, Decimal("1.5"), 2)
report_type_binary("mixed Decimal float add error", operator.add, Decimal("1.5"), 0.25)
report_type_binary("mixed float Decimal add error", operator.add, 0.25, Decimal("1.5"))
report_type_quad(
    "mixed chain Decimal float first mul error",
    chain_muladd,
    Decimal("1.5"),
    2.0,
    Decimal("0.5"),
    4,
)
report_type_quad(
    "mixed chain Decimal float middle mul error",
    chain_muladd,
    Decimal("1.5"),
    2,
    Decimal("0.5"),
    4.0,
)
report_type_quad(
    "mixed chain Decimal float add error",
    chain_muladd,
    Decimal("1.5"),
    2,
    0.5,
    4.0,
)
report_type_quad(
    "mixed nested Decimal float error",
    nested_arith,
    Decimal("2.0"),
    1,
    0.5,
    2,
)


def arg_label(value):
    kind = getattr(value, "kind", None)
    name = getattr(value, "name", None)
    if isinstance(kind, str) and isinstance(name, str):
        return kind + ":" + name
    return type(value).__name__


class Trace:
    kind = "Trace"

    def __init__(self, name, value):
        self.name = name
        self.value = value
        events.append(("new", self.kind, name, value))

    def __repr__(self):
        return self.kind + "(" + repr(self.name) + "," + repr(self.value) + ")"

    def operand(self, other):
        if isinstance(other, (int, float, bool)):
            return other
        value = getattr(other, "value", None)
        if isinstance(value, (int, float, bool)):
            return value
        return None

    def __add__(self, other):
        events.append((self.kind + ".add", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return self.value + other_value

    def __radd__(self, other):
        events.append((self.kind + ".radd", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return other_value + self.value

    def __sub__(self, other):
        events.append((self.kind + ".sub", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return self.value - other_value

    def __rsub__(self, other):
        events.append((self.kind + ".rsub", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return other_value - self.value

    def __mul__(self, other):
        events.append((self.kind + ".mul", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return self.value * other_value

    def __rmul__(self, other):
        events.append((self.kind + ".rmul", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return other_value * self.value

    def __truediv__(self, other):
        events.append((self.kind + ".truediv", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return self.value / other_value

    def __rtruediv__(self, other):
        events.append((self.kind + ".rtruediv", self.name, arg_label(other)))
        other_value = self.operand(other)
        if other_value is None:
            return NotImplemented
        return other_value / self.value


class TraceChild(Trace):
    kind = "TraceChild"

    def __add__(self, other):
        return Trace.__add__(self, other)

    def __radd__(self, other):
        return Trace.__radd__(self, other)

    def __sub__(self, other):
        return Trace.__sub__(self, other)

    def __rsub__(self, other):
        return Trace.__rsub__(self, other)

    def __mul__(self, other):
        return Trace.__mul__(self, other)

    def __rmul__(self, other):
        return Trace.__rmul__(self, other)

    def __truediv__(self, other):
        return Trace.__truediv__(self, other)

    def __rtruediv__(self, other):
        return Trace.__rtruediv__(self, other)


class SilentLeft:
    kind = "SilentLeft"

    def __init__(self, name, value):
        self.name = name
        self.value = value
        events.append(("new", self.kind, name, value))

    def __repr__(self):
        return "SilentLeft(" + repr(self.name) + "," + repr(self.value) + ")"

    def __add__(self, other):
        events.append((self.kind + ".add", self.name, arg_label(other)))
        return NotImplemented

    def __radd__(self, other):
        events.append((self.kind + ".radd", self.name, arg_label(other)))
        return NotImplemented

    def __mul__(self, other):
        events.append((self.kind + ".mul", self.name, arg_label(other)))
        return NotImplemented

    def __rmul__(self, other):
        events.append((self.kind + ".rmul", self.name, arg_label(other)))
        return NotImplemented


class Boom:
    kind = "Boom"

    def __init__(self, name):
        self.name = name
        events.append(("new", self.kind, name))

    def __repr__(self):
        return "Boom(" + repr(self.name) + ")"

    def __add__(self, other):
        events.append((self.kind + ".add", self.name, arg_label(other)))
        raise RuntimeError("boom-add-" + self.name)

    def __radd__(self, other):
        events.append((self.kind + ".radd", self.name, arg_label(other)))
        raise RuntimeError("boom-radd-" + self.name)


class SideLeaf:
    kind = "SideLeaf"

    def __init__(self, name):
        self.name = name
        events.append(("new", self.kind, name))

    def __repr__(self):
        return "SideLeaf(" + repr(self.name) + ")"

    def __add__(self, other):
        events.append((self.kind + ".add", self.name, arg_label(other)))
        return 10.0

    def __radd__(self, other):
        events.append((self.kind + ".radd", self.name, arg_label(other)))
        return 20.0


def dispatch_trace_add_float():
    return Trace("a", 1.5) + 2.5


def dispatch_float_add_trace():
    return 2.5 + Trace("b", 1.5)


def dispatch_chain_root_middle_fallback():
    return 1.25 + Trace("root", 2.0) + 3.5 + Trace("middle", 4.0)


def dispatch_chain_direct_then_reflected():
    return Trace("direct", 2.0) + 1.5 + Trace("middle", 3.0) + 0.5


def dispatch_chain_user_root_fallback():
    return SilentLeft("root", 1.0) + Trace("middle", 2.5) + 4.5


def dispatch_subclass_reflected_priority():
    return Trace("base", 1.5) + TraceChild("child", 2.5)


def dispatch_subclass_direct_priority():
    return TraceChild("child", 2.5) + Trace("base", 1.5)


def dispatch_chain_muladd_traces():
    return 2.0 * Trace("left", 1.5) + TraceChild("right", 2.5) * 4.0


def dispatch_trace_sub():
    return Trace("sub", 4.5) - 1.25


def dispatch_trace_rsub():
    return 4.5 - Trace("rsub", 1.25)


def dispatch_trace_truediv():
    return Trace("div", 4.5) / 1.5


def dispatch_trace_rtruediv():
    return 4.5 / Trace("rdiv", 1.5)


def dispatch_boom_add_blocks_later_leaf():
    return (Boom("root") + 1.0) + (SideLeaf("late-left") + SideLeaf("late-right"))


def dispatch_boom_reflected_add_blocks_later_leaf():
    return (1.0 + Boom("reflected")) + SideLeaf("after")


def dispatch_missing_op_blocks_later_leaf():
    return (Trace("fail", 1.0) + object()) + SideLeaf("never")


events.clear()
report("dispatch Trace + float", dispatch_trace_add_float)
print("dispatch Trace + float events", repr(events))

events.clear()
report("dispatch float + Trace", dispatch_float_add_trace)
print("dispatch float + Trace events", repr(events))

events.clear()
report("dispatch chain root/middle fallback", dispatch_chain_root_middle_fallback)
print("dispatch chain root/middle fallback events", repr(events))

events.clear()
report("dispatch chain direct then reflected", dispatch_chain_direct_then_reflected)
print("dispatch chain direct then reflected events", repr(events))

events.clear()
report("dispatch chain user root fallback", dispatch_chain_user_root_fallback)
print("dispatch chain user root fallback events", repr(events))

events.clear()
report("dispatch subclass reflected priority", dispatch_subclass_reflected_priority)
print("dispatch subclass reflected priority events", repr(events))

events.clear()
report("dispatch subclass direct priority", dispatch_subclass_direct_priority)
print("dispatch subclass direct priority events", repr(events))

events.clear()
report("dispatch chain muladd Traces", dispatch_chain_muladd_traces)
print("dispatch chain muladd Traces events", repr(events))

events.clear()
report("dispatch Trace sub", dispatch_trace_sub)
print("dispatch Trace sub events", repr(events))

events.clear()
report("dispatch Trace rsub", dispatch_trace_rsub)
print("dispatch Trace rsub events", repr(events))

events.clear()
report("dispatch Trace truediv", dispatch_trace_truediv)
print("dispatch Trace truediv events", repr(events))

events.clear()
report("dispatch Trace rtruediv", dispatch_trace_rtruediv)
print("dispatch Trace rtruediv events", repr(events))

events.clear()
report("dispatch Boom add blocks later leaf", dispatch_boom_add_blocks_later_leaf)
print("dispatch Boom add blocks later leaf events", repr(events))

events.clear()
report(
    "dispatch Boom reflected add blocks later leaf",
    dispatch_boom_reflected_add_blocks_later_leaf,
)
print("dispatch Boom reflected add blocks later leaf events", repr(events))

events.clear()
report("dispatch missing op blocks later leaf", dispatch_missing_op_blocks_later_leaf)
print("dispatch missing op blocks later leaf events", repr(events))


# --- 5. Loops, list/container updates and GC pressure ----------------------
def float_local_loop(n):
    x = 0.0
    for _ in range(n):
        x = x * 1.0000001 + 0.5
    return x


float_loop_result = float_local_loop(64)
print("loop float local", repr(float_loop_result), type(float_loop_result).__name__)


def augmented_locals():
    x = 0.0
    a = 1.5
    b = 2.25
    x += a * b
    x -= 0.125
    x *= 1.5
    x /= 0.75
    x //= 0.5
    x %= 7.0
    return x, a, b


aug_x, aug_a, aug_b = augmented_locals()
print("augmented local", repr(aug_x), repr(aug_a), repr(aug_b), type(aug_x).__name__)

xs = [0.0, 1.25, -2.5, 3.75, 4.125, -0.5, 10.0]
for i in range(len(xs)):
    xs[i] += 0.5
for i in range(0, len(xs), 2):
    xs[i] *= -1.25
xs[-1] -= xs[0] * 0.5
print("list float updates", repr(xs), type(xs).__name__, type(xs[0]).__name__)


def aug_walrus_index():
    xs = [0.0, 0.0]
    j = 0
    xs[j] += (j := 1)
    return xs[0], xs[1], j


print("aug walrus index", repr(aug_walrus_index()))


def aug_cell_index():
    xs = [0.0, 0.0]
    j = 0

    def bump():
        nonlocal j
        j = 1
        return 1.5

    xs[j] += bump()
    return xs[0], xs[1], j


print("aug cell index", repr(aug_cell_index()))


def aug_side_effect_index():
    xs = [[0.0, 0.0], [10.0, 20.0]]
    calls = []

    def pick():
        calls.append(len(calls))
        return 1

    xs[pick()][pick()] += 2.5
    return xs[1][0], xs[1][1], calls


print("aug side effect", repr(aug_side_effect_index()))

sum_pairs = (
    (0.1, 10.0),
    (0.2, 5.0),
    (0.3, 3.3333333333333335),
    (1.25, -0.8),
    (0.125, 8.0),
)
generator_sum = sum(x * y for x, y in sum_pairs)
explicit_sum = 0.0
for x, y in sum_pairs:
    explicit_sum += x * y
print("sum generator", repr(generator_sum), type(generator_sum).__name__)
print("sum explicit", repr(explicit_sum), type(explicit_sum).__name__)


def loop_with_branch(n):
    value = 1.0
    greater = 0
    equal = 0
    less = 0
    for _ in range(n):
        value = value * 0.9 + 0.05
        if value > 0.7:
            greater += 1
        elif value == 0.6:
            equal += 1
        else:
            less += 1
    return value, greater, equal, less


branch_value, branch_greater, branch_equal, branch_less = loop_with_branch(25)
print(
    "loop branch",
    repr(branch_value),
    branch_greater,
    branch_equal,
    branch_less,
    type(branch_value).__name__,
)


def gc_pressure_loop(n):
    total = 0.0
    weighted = 0.0
    last = []
    for i in range(n):
        a = (i % 19) * 0.125 - 1.0
        b = (i % 23) * 0.25 + 0.5
        pair = [
            a * 1.5 + b,
            a / 0.8 - b * 0.25,
            (a + b) * (a - b),
            (a * 0.5 + b) / 1.1,
        ]
        total += pair[0] * 0.5 + pair[1] - pair[2] * 0.125
        weighted += pair[3] * (pair[0] - pair[1])
        last = pair
    return total, weighted, last


gc_total, gc_weighted, gc_last = gc_pressure_loop(2000)
print(
    "gc pressure checksum",
    repr(gc_total),
    repr(gc_weighted),
    type(gc_total).__name__,
    type(gc_weighted).__name__,
)
print("gc pressure last", repr(gc_last), type(gc_last).__name__)


# --- 6. round() and math.sqrt() -------------------------------------------
round_cases = (
    ("0.0", positive_zero),
    ("-0.0", negative_zero),
    ("0.5", half),
    ("-0.5", negative_half),
    ("1.5", one_half),
    ("-1.5", -one_half),
    ("2.5", two_and_half),
    ("-2.5", -two_and_half),
    ("3.5", 3.5),
    ("-3.5", -3.5),
    ("1.2345", 1.2345),
    ("2.675", 2.675),
    ("1.005", 1.005),
    ("-1.25", -1.25),
    ("1.25", 1.25),
    ("123456789.5", 123456789.5),
)
for label, value in round_cases:
    report_unary("round " + label, round, value)
    report_binary("round ndigits 0 " + label, round, value, 0)
    report_binary("round ndigits 2 " + label, round, value, 2)

for label, value in (("nan", nan_value), ("inf", positive_inf), ("-inf", negative_inf)):
    report_unary("round " + label, round, value)
    report_binary("round ndigits 0 " + label, round, value, 0)
    report_binary("round ndigits 2 " + label, round, value, 2)
report_binary("round 2.5 None", round, two_and_half, None)
report_binary("round nan None", round, nan_value, None)

sqrt_cases = (
    ("0.0", positive_zero),
    ("-0.0", negative_zero),
    ("0.25", 0.25),
    ("1.0", one),
    ("2.0", two),
    ("4.0", 4.0),
    ("1e300", 1e300),
    ("1e-300", 1e-300),
    ("inf", positive_inf),
    ("nan", nan_value),
    ("-1.0", negative_one),
    ("-0.25", -0.25),
    ("-inf", negative_inf),
)
for label, value in sqrt_cases:
    report_unary("sqrt " + label, math.sqrt, value)

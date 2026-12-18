"""Differential semantics for complex numbers and cmath.

The script prints deterministic output only: no addresses, ids, or reprs of
internal objects. Under CPython 3.14.9 it is the expected baseline; Hydro must
match its stdout byte-for-byte.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# copy.py and pickle.py are test scripts; drop it and avoid static imports so
# stdlib modules import instead of the siblings.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import builtins
import cmath
import importlib
import numbers
import operator

copy = importlib.import_module("co" + "py")
pickle = importlib.import_module("pic" + "kle")


def report(label, fn):
    try:
        value = fn()
    except Exception as exc:
        print(label, "error", type(exc).__name__, str(exc))
    else:
        print(label, "ok", repr(value), type(value).__name__)


def show_construct(label, fn):
    try:
        value = fn()
    except Exception as exc:
        print("construct", label, "error", type(exc).__name__, str(exc))
    else:
        print(
            "construct",
            label,
            repr(value),
            str(value),
            type(value).__name__,
            repr(value.real),
            repr(value.imag),
        )


# --- 1. Construction and parsing -------------------------------------------
show_construct("empty", lambda: complex())
show_construct("int", lambda: complex(1))
show_construct("two ints", lambda: complex(1, 2))
show_construct("two floats", lambda: complex(1.5, -2.25))
show_construct("string basic", lambda: complex("1+2j"))

for text in (
    "1+2j",
    " (1e-3-2.5e+2j) ",
    "(1+2j)",
    "(+1-2j)",
    "(-2j)",
    "  3.5  ",
    "j",
    "-j",
    "+j",
    "3J",
    "1e3+2e-3j",
    "(+inf-infj)",
    "nanj",
    "-infj",
    "infinity",
):
    show_construct("string " + repr(text), lambda: complex(text))

for text in (
    "",
    "   ",
    "1+2",
    "1 + 2j",
    "1+2i",
    "j+1",
    "(1+2j",
    "1+2j)",
    "1+2jj",
    "++j",
    "( 1 +2j )",
):
    show_construct("malformed " + repr(text), lambda: complex(text))

show_construct("bool true", lambda: complex(True))
show_construct("bool false", lambda: complex(False))
show_construct("boolean pair", lambda: complex(1, True))
show_construct("from int", lambda: complex(42))
show_construct("from negative int", lambda: complex(-5))
show_construct("from float", lambda: complex(-2.5))
show_construct("from negative zero float", lambda: complex(-0.0))
show_construct("from string real", lambda: complex("3.5"))
show_construct("from string exponent", lambda: complex("1e-3"))
show_construct("copy complex", lambda: complex(complex(1, 2)))
show_construct("copy signed complex", lambda: complex(complex(-0.0, 4.5)))
show_construct("copy literal", lambda: complex(1 + 2j))

show_construct("kw real", lambda: complex(real=1))
show_construct("kw imag", lambda: complex(imag=2))
show_construct("kw both", lambda: complex(real=1, imag=2))
show_construct("kw reverse order", lambda: complex(imag=2, real=1))
show_construct("positional real kw imag", lambda: complex(1, imag=2))

show_construct("bad list", lambda: complex([]))
show_construct("bad none", lambda: complex(None))
show_construct("bad imag list", lambda: complex(1, []))
three_args = [1, 2, 3]
extra_kw = {"real": 1, "imag": 2, "extra": 3}
show_construct("bad three args", lambda: complex(*three_args))
show_construct("bad duplicate real", lambda: complex(1, real=2))
show_construct("bad extra kw", lambda: complex(**extra_kw))
show_construct("bad z kw", lambda: complex(z=1))
show_construct("bad real str kw", lambda: complex(real="1"))
show_construct("bad imag list kw", lambda: complex(imag=[]))
show_construct("bad string with positional imag", lambda: complex("1", 2))


# --- 2. Representation ------------------------------------------------------
def show_value(label, z):
    print(
        "value",
        label,
        "repr",
        repr(z),
        "str",
        str(z),
        "real",
        repr(z.real),
        type(z.real).__name__,
        "imag",
        repr(z.imag),
        type(z.imag).__name__,
    )


show_value("1+2j", 1 + 2j)
show_value("0j", 0j)
show_value("unary -0j", -0j)
show_value("string -0j", complex("-0j"))
show_value("complex(0,-0.0)", complex(0, -0.0))
show_value("complex(-0.0,0.0)", complex(-0.0, 0.0))
show_value("complex(-0.0,-0.0)", complex(-0.0, -0.0))
show_value("integral components", complex(1.0, 2.0))
show_value("halves", complex(1.5, -2.5))
show_value("nan inf", complex(float("nan"), float("inf")))
show_value("-inf -nan", complex(float("-inf"), float("-nan")))
nf = complex(float("nan"), float("inf"))
show_value("nan inf stored", nf)


# --- 3. Attributes ----------------------------------------------------------
def assign_real(obj):
    obj.real = 1


def assign_imag(obj):
    obj.imag = 2


def delete_real(obj):
    del obj.real


def delete_imag(obj):
    del obj.imag


z = 1 + 2j
report("attr set real", lambda: assign_real(z))
report("attr set imag", lambda: assign_imag(z))
report("attr del real", lambda: delete_real(z))
report("attr del imag", lambda: delete_imag(z))
print("attr still intact", repr(z), repr(z.real), repr(z.imag))


# --- 4. Methods and operators ----------------------------------------------
z = 1 + 2j
w = 3 - 4j
x = 3

report("method conjugate", lambda: z.conjugate())
report("abs 3+4j", lambda: abs(3 + 4j))
report("abs z", lambda: abs(z))
report("abs special", lambda: abs(complex(float("nan"), float("inf"))))
report("add complex", lambda: z + w)
report("sub complex", lambda: z - w)
report("mul complex", lambda: z * w)
report("div complex", lambda: z / w)
report("div by 0j", lambda: z / 0j)
report("div by 0.0", lambda: z / 0.0)
report("div by 0", lambda: z / 0)
report("div zero by zero", lambda: 0j / 0j)
report("z + 1", lambda: z + 1)
report("1 + z", lambda: 1 + z)
report("z * 2.5", lambda: z * 2.5)
report("2.5 * z", lambda: 2.5 * z)
report("1j * x", lambda: 1j * x)
report("1j * z", lambda: 1j * z)
report("unary minus z", lambda: -z)
report("unary minus zero", lambda: -0j)
report("unary plus z", lambda: +z)
report("unary plus signed zero", lambda: +complex(-0.0, -0.0))

report("z ** 2", lambda: z ** 2)
report("z ** 3", lambda: z ** 3)
report("z ** -1", lambda: z ** -1)
report("z ** 0.5", lambda: z ** 0.5)
report("z ** 1j", lambda: z ** 1j)
report("z ** 2.0", lambda: z ** 2.0)
report("z ** complex(1,1)", lambda: z ** complex(1, 1))
report("complex(2,0) ** 3", lambda: complex(2, 0) ** 3)
report("complex(2,0) ** 3.0", lambda: complex(2, 0) ** 3.0)
report("complex(2,0) ** complex(1,0)", lambda: complex(2, 0) ** complex(1, 0))
report("2 ** 1j", lambda: 2 ** 1j)
report("2.0 ** 1j", lambda: 2.0 ** 1j)
report("0j ** 0", lambda: 0j ** 0)
report("0j ** 0.0", lambda: 0j ** 0.0)
report("0j ** 0j", lambda: 0j ** 0j)
report("0j ** -1", lambda: 0j ** -1)
report("0j ** -1.0", lambda: 0j ** -1.0)
report("0j ** complex(-1,0)", lambda: 0j ** complex(-1, 0))
report("0j ** -1j", lambda: 0j ** -1j)

report("ordering complex <", lambda: operator.lt(1 + 2j, 1 + 3j))
report("ordering complex <=", lambda: operator.le(1 + 2j, 1 + 2j))
report("ordering complex >", lambda: operator.gt(1 + 2j, 0j))
report("ordering complex >=", lambda: operator.ge(1 + 2j, 1 + 2j))
report("ordering complex < float", lambda: operator.lt(1 + 2j, 3.0))
report("ordering complex <= float", lambda: operator.le(1 + 2j, 3.0))
report("ordering complex > float", lambda: operator.gt(1 + 2j, 3.0))
report("ordering complex >= float", lambda: operator.ge(1 + 2j, 3.0))
report("ordering float < complex", lambda: operator.lt(3.0, 1 + 2j))


# --- 5. Equality and hashing -----------------------------------------------
equality_cases = (
    ("equal", lambda: (1 + 2j) == (1 + 2j)),
    ("not equal", lambda: (1 + 2j) != (1 + 2j)),
    ("different equals", lambda: (1 + 2j) == (1 + 3j)),
    ("different not equals", lambda: (1 + 2j) != (1 + 3j)),
    ("complex(3,0) == 3", lambda: complex(3, 0) == 3),
    ("complex(1,0) == 1.0", lambda: complex(1, 0) == 1.0),
    ("complex(1,2) != 1", lambda: complex(1, 2) != 1),
    ("complex(0,0) == False", lambda: complex(0, 0) == False),
    ("complex(1,0) == True", lambda: complex(1, 0) == True),
    ("3 == complex(3,0)", lambda: 3 == complex(3, 0)),
    ("1.0 == complex(1,0)", lambda: 1.0 == complex(1, 0)),
    ("signed zero equal", lambda: complex(0, -0.0) == 0j),
    ("nan not equal", lambda: complex(float("nan"), 0) == complex(float("nan"), 0)),
    ("inf equal", lambda: complex(float("inf"), 0) == complex(float("inf"), 0)),
)
for label, fn in equality_cases:
    print("equality", label, fn())

hash_values = (
    ("0j", 0j),
    ("1+0j", 1 + 0j),
    ("1+2j", 1 + 2j),
    ("3+0j", 3 + 0j),
    ("halves", 1.5 + 2.5j),
    ("integral float", 1.5 + 0j),
    ("signed zero", complex(-0.0, 0.0)),
    ("signed imag zero", complex(0, -0.0)),
)
print("hash raw", [(label, hash(value)) for label, value in hash_values])

hash_pairs = (
    ("int zero", 0),
    ("int one", 1),
    ("int negative", -1),
    ("int three", 3),
    ("float", 1.5),
    ("float negative", -2.0),
    ("bool true", True),
    ("bool false", False),
)
print(
    "hash real pairs",
    [
        (label, hash(complex(value, 0)), hash(value), hash(complex(value, 0)) == hash(value))
        for label, value in hash_pairs
    ],
)
print("hash numeric interop", hash(complex(3, 0)) == hash(3), hash(complex(1, 0)) == hash(1.0))

d = {3: "int", 1.0: "float", complex(1, 2): "complex"}
for key in (complex(3, 0), 3, complex(1, 0), 1, True, complex(1, 2), complex(4, 0)):
    print("dict lookup", repr(key), d.get(key, "missing"))
d[complex(4, 0)] = "four"
print("dict complex insert", d[4], len(d))

s = {3, 1.0, complex(1, 2)}
s2 = {complex(3, 0), complex(1, 0), complex(1, 2)}
print(
    "set membership",
    [
        (repr(key), key in s)
        for key in (complex(3, 0), 3, complex(1, 0), True, complex(1, 2), complex(4, 0))
    ],
)
print("set equality", s == s2, len(s), len(s2))


# --- 6. Formatting ----------------------------------------------------------
format_values = (
    ("1+2j", 1 + 2j),
    ("halves", complex(1.5, -2.5)),
    ("negzero", complex(-0.0, -0.0)),
    ("negzero imag", complex(0.0, -0.0)),
    ("nan inf", complex(float("nan"), float("inf"))),
    ("neg inf nan", complex(float("-inf"), float("-nan"))),
)

format_specs = ("", "g", ".2f", ">10", "+.1f", "10.1f", ",", "_", "#", "e", ".3g", "n", "f", "F", "G", "E")
for label, value in format_values:
    print("format str", label, repr(str(value)))
    print("format default", label, repr(format(value)))
    for spec in format_specs:
        try:
            formatted = format(value, spec)
        except Exception as exc:
            print("format", label, repr(spec), "error", type(exc).__name__, str(exc))
        else:
            print("format", label, repr(spec), repr(formatted))

for label, value in format_values:
    for spec in ("%", "s", "0>10", "010", "=10", "0=10"):
        try:
            formatted = format(value, spec)
        except Exception as exc:
            print("format error", label, repr(spec), type(exc).__name__, str(exc))
        else:
            print("format error", label, repr(spec), "unexpected-ok", repr(formatted))


# --- 7. Subclassing ---------------------------------------------------------
class C(complex):
    pass


c = C(1, 2)
print("subclass exact type", type(c) is C)
print("subclass isinstance C", isinstance(c, C))
print("subclass isinstance complex", isinstance(c, complex))
print("subclass type is complex", type(c) is complex)
print("subclass repr str", repr(c), str(c))
print("subclass real imag", repr(c.real), repr(c.imag), type(c.real).__name__, type(c.imag).__name__)
print("subclass conjugate", repr(c.conjugate()), type(c.conjugate()).__name__)
print("subclass add 1", repr(c + 1), type(c + 1).__name__)
print("subclass format .1f", repr(format(c, ".1f")))
print("subclass format empty", repr(format(c, "")))
print("subclass equality", c == (1 + 2j), (1 + 2j) == c, c != (1 + 2j))
print("subclass hash", hash(c) == hash(complex(1, 2)))
print("subclass getnewargs", repr(c.__getnewargs__()))
print("subclass from string", repr(C("1+2j")), type(C("1+2j")).__name__)
print("subclass empty", repr(C()), type(C()).__name__)
print("subclass one arg", repr(C(3.5)), type(C(3.5)).__name__)
show_construct("subclass kw", lambda: C(real=1, imag=2))

report("subclass attr set real", lambda: assign_real(c))
report("subclass bad three args", lambda: C(1, 2, 3))
report("subclass bad list", lambda: C([]))
report("subclass bad none", lambda: C(None))
report("subclass bad string", lambda: C("not-a-complex"))
report("subclass bad kw", lambda: C(real="1"))
print("subclass mro", tuple(cls.__name__ for cls in C.__mro__))
print("subclass bases", tuple(cls.__name__ for cls in C.__bases__))


# --- 8. Protocols and identity ---------------------------------------------
z = 1 + 2j
print("protocol type is complex", type(z) is complex)
print("protocol type is builtins.complex", type(z) is builtins.complex)
print("protocol isinstance complex", isinstance(z, complex))
print("protocol isinstance Number", isinstance(z, numbers.Number))
print("protocol isinstance Complex", isinstance(z, numbers.Complex))
print("protocol isinstance tuple", isinstance(z, (int, complex)))
print("protocol isinstance object", isinstance(z, object))
print("protocol class is complex", z.__class__ is complex)
print("protocol complex name module", complex.__name__, complex.__module__)
print("protocol complex mro", tuple(cls.__name__ for cls in complex.__mro__))
print("protocol complex bases", tuple(cls.__name__ for cls in complex.__bases__))
print("protocol issubclass Number", issubclass(complex, numbers.Number))
print("protocol issubclass Complex", issubclass(complex, numbers.Complex))


# --- 9. Round trips ---------------------------------------------------------
roundtrip_values = (
    ("normal", 1 + 2j),
    ("zero", 0j),
    ("negzero both", complex(-0.0, -0.0)),
    ("negzero imag", complex(0.0, -0.0)),
    ("nan inf", complex(float("nan"), float("inf"))),
    ("neg inf nan", complex(float("-inf"), float("-nan"))),
    ("large small", complex(1e300, -1e-300)),
)

for label, value in roundtrip_values:
    args = value.__getnewargs__()
    print("newargs", label, repr(args), type(args).__name__, all(type(component) is float for component in args))

for label, value in roundtrip_values:
    copied = copy.copy(value)
    deep = copy.deepcopy(value)
    loaded = pickle.loads(pickle.dumps(value))
    print(
        "copy",
        label,
        repr(copied),
        copied == value,
        type(copied) is complex,
        repr(copied) == repr(value),
    )
    print(
        "deepcopy",
        label,
        repr(deep),
        deep == value,
        type(deep) is complex,
        repr(deep) == repr(value),
    )
    print(
        "pickle",
        label,
        repr(loaded),
        loaded == value,
        type(loaded) is complex,
        repr(loaded) == repr(value),
        repr(loaded.real),
        repr(loaded.imag),
    )

payload = [
    1 + 2j,
    (3 + 4j, 0j),
    {"a": -1 - 2j, "b": complex(5.5, -0.5)},
    {1 + 2j, 3 + 4j, complex(-0.0, 0.0)},
]
restored = pickle.loads(pickle.dumps(payload))
print("pickle container equal", restored == payload)
print("pickle container list", repr(restored[0]), repr(restored[1]), repr(restored[1][0]))
print("pickle container dict", repr(restored[2]["a"]), repr(restored[2]["b"]))
print("pickle container set", sorted(repr(item) for item in restored[3]))

deep_source = payload[:3]
deep_payload = copy.deepcopy(deep_source)
print("deepcopy container equal", deep_payload == deep_source)
deep_payload.append(payload[3])
print("deepcopy container list", repr(deep_payload[0]), repr(deep_payload[1]), repr(deep_payload[1][0]))
print("deepcopy container dict", repr(deep_payload[2]["a"]), repr(deep_payload[2]["b"]))
print("deepcopy container set", sorted(repr(item) for item in deep_payload[3]))
deep_payload[2]["a"] = 99
print("deepcopy container no alias", repr(payload[2]["a"]), repr(deep_payload[2]["a"]))

special_payload = [
    complex(float("nan"), float("inf")),
    complex(float("-inf"), float("-nan")),
    complex(-0.0, -0.0),
]
special_restored = pickle.loads(pickle.dumps(special_payload))
special_deep = copy.deepcopy(special_payload)
print("pickle special list", [repr(item) for item in special_restored])
print("deepcopy special list", [repr(item) for item in special_deep])


# --- 10. cmath --------------------------------------------------------------
report("cmath sqrt -1", lambda: cmath.sqrt(-1))
report("cmath sqrt z", lambda: cmath.sqrt(1 + 2j))
report("cmath sqrt neg real", lambda: cmath.sqrt(complex(-4, 0)))
report("cmath exp 1j", lambda: cmath.exp(1j))
report("cmath log -1", lambda: cmath.log(-1))
report("cmath phase", lambda: cmath.phase(1 + 1j))
report("cmath phase zero", lambda: cmath.phase(0j))

polar = cmath.polar(1 + 1j)
print(
    "cmath polar",
    repr(polar),
    type(polar).__name__,
    type(polar[0]).__name__,
    repr(polar[0]),
    type(polar[1]).__name__,
    repr(polar[1]),
)

report("cmath rect", lambda: cmath.rect(1, 2))
report("cmath rect zero", lambda: cmath.rect(0, 0))
report("cmath isnan normal", lambda: cmath.isnan(1 + 2j))
report("cmath isnan nan", lambda: cmath.isnan(complex(float("nan"), 0)))
report("cmath isnan inf", lambda: cmath.isnan(complex(float("inf"), 0)))
report("cmath isfinite normal", lambda: cmath.isfinite(1 + 2j))
report("cmath isfinite inf", lambda: cmath.isfinite(complex(float("inf"), 1)))
report("cmath isfinite nan", lambda: cmath.isfinite(complex(float("nan"), 0)))
report("cmath isinf normal", lambda: cmath.isinf(1 + 2j))
report("cmath isinf inf", lambda: cmath.isinf(complex(float("inf"), 0)))
report("cmath isinf neg imag", lambda: cmath.isinf(complex(0, float("-inf"))))
report("cmath isclose equal", lambda: cmath.isclose(1 + 2j, 1 + 2j))
report("cmath isclose abs tol", lambda: cmath.isclose(1 + 2j, 1.001 + 2j, abs_tol=0.01))
report("cmath isclose far", lambda: cmath.isclose(3 + 4j, 1 + 2j))
report("cmath isclose nan", lambda: cmath.isclose(complex(float("nan"), 0), complex(float("nan"), 0)))
report("cmath isclose rel tol", lambda: cmath.isclose(2 + 0j, 2.0000001 + 0j, rel_tol=1e-6))
report("cmath isclose int", lambda: cmath.isclose(0j, 0, abs_tol=1e-12))

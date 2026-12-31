"""Comparing, encoding and copying values nested several hundred levels deep."""
import json, pickle, dataclasses
@dataclasses.dataclass
class D: c: object
class N:
    def __init__(s, c): s.c = c
    def __eq__(s, o): return s.c == o.c
def build(make, n):
    x = 0
    for _ in range(n): x = make(x)
    return x
def depth(make, use):
    lo = 0
    for n in (20, 40, 60, 100, 150, 200, 300, 480):
        try: use(build(make, n), build(make, n))
        except (RecursionError, ValueError) as e: return lo, type(e).__name__, str(e)[:60]
        lo = n
    return lo
L = lambda x: [x]; T = lambda x: (x,); M = lambda x: {"1": x}
eq = lambda a, b: a == b or 1 / 0
for name, make, use in (("eq list", L, eq), ("eq tuple", T, eq), ("eq dict", M, eq), ("eq object", N, eq), ("eq dataclass", D, eq),
    ("lt list", L, lambda a, b: a < b), ("lt tuple", T, lambda a, b: a < b), ("hash", T, lambda a, b: hash(a)),
    ("json", L, lambda a, b: json.loads(json.dumps(a))), ("json dict", M, lambda a, b: json.loads(json.dumps(a, indent=1))),
    ("pickle", L, lambda a, b: pickle.loads(pickle.dumps(a))), ("pickle tuple", T, lambda a, b: pickle.loads(pickle.dumps(a))),
    ("pickle object", N, lambda a, b: pickle.loads(pickle.dumps(a))),
    ("asdict", D, lambda a, b: dataclasses.asdict(a)), ("repr dc", D, lambda a, b: repr(a)), ("str %", L, lambda a, b: "%s" % (a,))):
    print(name, depth(make, use))

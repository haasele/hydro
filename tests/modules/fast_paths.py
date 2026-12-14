"""Differential semantics for the codegen fast paths (lists, strings,
min/max, integer arithmetic, range loops and len) including slow-path
fallbacks for subclasses, big integers, non-ASCII text and exceptions."""

# --- list indexing/set: negative, out-of-range, bool, big-int indexes
xs = [10, 20, 30]
print(xs[0], xs[-1], xs[True], xs[False])
for bad in (3, -4, 10**30):
    try:
        xs[bad]
        print("no-error")
    except Exception as exc:
        print(type(exc).__name__)
for bad in (3, -4, 10**30):
    try:
        xs[bad] = 1
        print("no-error")
    except Exception as exc:
        print(type(exc).__name__)

# --- string indexing: ASCII fast path, negative, out-of-range, non-ASCII
s = "abcd"
print(s[0], s[-1], s[2] == "c", s[0] != s[3])
for bad in (4, -5, 10**30):
    try:
        s[bad]
        print("no-error")
    except Exception as exc:
        print(type(exc).__name__)
u = "héllo"
print(len(u), u[0], u[1], u[-1], u[1] == "é", u[1] != "e")

# --- string equality: identity, one-char, empty, longer, non-ASCII
print("a" == "a", "a" == "b", "a" != "b", "" == "", "ab" == "ab")
print("ab" == "ac", "é" == "é", "é" == "e")
a_text = "hello"
b_text = "hexlo"
print(a_text[1] == b_text[1], a_text[2] == b_text[2], a_text[4] == b_text[4])

# --- min/max: int fast path and mixed-type fallbacks
print(min(3, 1, 2), max(3, 1, 2))
print(min(3, 1, 2, 0), max(3, 1, 2, 0))
print(min(1.5, 2), max(1.5, 2))
print(min(True, 0), max(False, -1))
print(min(True, 1), max(True, 1))
print(min(10**30, 5), max(-10**30, -5))
print(min([3, 1, 2]), max((3, 1, 2)))
print(min(1, 2, 3, key=lambda x: -x), max(1, 2, 3, key=lambda x: -x))

# --- integer arithmetic/comparison: tagged fast path and BigInt promotion
print(1 + 2, 5 - 8, 6 * 7, True + 1)
print(2**60, 2**61, -(2**60), 2**60 - 1)
big = 10**30
print(big + 1, big - 1, big * 2, -big)
print(big > 5, 5 < big, big == 10**30, big != 5)

# --- list mutation inside loops (header cache refresh, bounds recheck)
ys = [1, 2, 3]
total = 0
for i in range(3):
    total += ys[i]
    if i == 0:
        ys.append(4)
    if i == 1:
        ys[0] = 10
print(total, ys)
zs = [0] * 4
for i in range(4):
    zs.append(i)
    zs[0] = zs[0] + 1
print(zs)

# --- exceptions inside loops keep state consistent
vals = [1, 2, 3]
acc = 0
for i in range(5):
    try:
        acc += vals[i]
    except IndexError:
        acc -= 100
print(acc)

# --- range loops: negative constant step, BigInt bounds fallback
out = []
for i in range(5, 0, -2):
    out.append(i)
for i in range(3):
    out.append(i)
for i in range(2**61, 2**61 + 3):
    out.append(i)
print(out)

# --- len fast path and subclass fallback
print(len("abc"), len("héllo"), len([1, 2, 3]), len([]))


class LenSub:
    def __len__(self):
        return 7


print(len(LenSub()))


# --- str/list subclass dispatch falls to the runtime methods
class S(str):
    def __getitem__(self, index):
        return "override"


class E(str):
    def __eq__(self, other):
        return False


class L(list):
    def __getitem__(self, index):
        return 42

    def __setitem__(self, index, value):
        self.last = value


sub_s = S("abc")
print(sub_s[0], sub_s[2], len(sub_s))
sub_e = E("a")
print(sub_e == "a")
sub_l = L([1, 2])
print(sub_l[0], sub_l[-1])
sub_l[1] = 9
print(sub_l.last)


# --- fused loop kernel bailouts fall back exactly to generic semantics
def probe_kernel_type_error():
    vals = [1, "a", 3]
    out = [0, 0, 0]
    try:
        for i in range(3):
            out[i] = vals[i] + 1
        return "ok"
    except Exception as exc:
        return type(exc).__name__ + ":" + str(out)


def probe_kernel_overflow():
    vals = [2**60 - 1, 5]
    out = [0, 0]
    for i in range(2):
        out[i] = vals[i] + 1
    return out


def probe_kernel_bounds():
    vals = [1, 2]
    out = [0, 0, 0]
    try:
        for i in range(3):
            out[i] = vals[i] + 1
        return "ok"
    except Exception as exc:
        return type(exc).__name__ + ":" + str(out)


def probe_kernel_min_mixed():
    vals = [1, 2.5, 3]
    out = [0, 0, 0]
    for i in range(3):
        out[i] = min(vals[i], 2)
    return out


print(probe_kernel_type_error())
print(probe_kernel_overflow())
print(probe_kernel_bounds())
print(probe_kernel_min_mixed())

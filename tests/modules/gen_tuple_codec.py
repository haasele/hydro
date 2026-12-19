"""Differential semantics for P46 generators, tuples, codecs, hashlib and lru_cache.

The program prints deterministic output only: no timings, ids, addresses,
hash seeds, raw pickle bytes, wrapper reprs or implementation-specific
messages.  Under CPython 3.14.9 this is the baseline; Hydro AOT/JIT must match
byte-for-byte, including under HYDRO_GC_THRESHOLD=50 and HYDRO_GC_STRESS=1.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# codecs.py, hashlib.py, functools.py and pickle.py are test scripts; drop it
# and avoid static imports so stdlib modules import instead of the siblings.
sys.path = [
    entry
    for entry in sys.path
    if entry not in ("", ".", "tests/modules", "tests/modules/")
    and not entry.replace("\\", "/").endswith("/tests/modules")
    and not entry.replace("\\", "/").endswith("/tests/modules/")
]

import codecs
import functools
import hashlib
import importlib

pickle = importlib.import_module("pic" + "kle")


# ===========================================================================
# Generators
# ===========================================================================

print("== generators ==")


def simple_gen():
    yield "one"
    yield "two"


for_items = []
for item in simple_gen():
    for_items.append(item)
print("gen for", for_items)

g = simple_gen()
print("gen next", next(g), next(g))
try:
    next(g)
except StopIteration as exc:
    print("gen exhausted", type(exc).__name__, exc.value)
print("gen next default", next(g, "fallback"))

# lazy first start
lazy_events = []


def lazy_gen():
    lazy_events.append("body-start")
    yield "lazy-value"


g = lazy_gen()
print("lazy before", list(lazy_events))
print("lazy first", next(g), list(lazy_events))
print("lazy default", next(g, "fallback"), list(lazy_events))

# send values, including the just-started TypeError
def send_gen():
    first = yield "ready"
    second = yield ("got", first)
    return ("done", second)


early = send_gen()
try:
    early.send("too-early")
except TypeError as exc:
    print("send early", type(exc).__name__)

g = send_gen()
print("send none", g.send(None))
print("send alpha", g.send("alpha"))
try:
    g.send("omega")
except StopIteration as exc:
    print("send finish", type(exc).__name__, exc.value)


# throw: class instantiation, instance, handled and unhandled propagation
def throw_gen():
    try:
        yield "start"
    except ValueError as exc:
        yield ("caught", type(exc).__name__, str(exc))
    yield "end"


g = throw_gen()
print("throw start", next(g))
print("throw class", g.throw(ValueError, "from-class"))
print("throw end", next(g))
try:
    next(g)
except StopIteration as exc:
    print("throw exhausted", type(exc).__name__, exc.value)

g = throw_gen()
print("throw start2", next(g))
print("throw instance", g.throw(ValueError("from-instance")))

g = throw_gen()
print("throw start3", next(g))
print("throw class only", g.throw(ValueError))


def throw_passthrough():
    yield "before"
    yield "unreachable"


g = throw_passthrough()
print("throw pass start", next(g))
try:
    g.throw(ValueError("from-throw"))
except ValueError as exc:
    print("throw pass error", type(exc).__name__, str(exc))
try:
    next(g)
except StopIteration as exc:
    print("throw pass closed", type(exc).__name__, exc.value)


# close with GeneratorExit events and finally
close_events = []


def closable_gen():
    close_events.append("body-start")
    try:
        yield 1
        close_events.append("between")
        yield 2
    except BaseException as exc:
        close_events.append("caught:" + type(exc).__name__)
        raise
    finally:
        close_events.append("finally")


g = closable_gen()
print("close first", next(g), list(close_events))
print("close result", g.close(), list(close_events))
print("close again", g.close(), list(close_events))
try:
    next(g)
except StopIteration as exc:
    print("close exhausted", type(exc).__name__, exc.value)

# close before start: the body and finally must not run
before_events = []


def unstarted_gen():
    before_events.append("body")
    try:
        yield 1
    finally:
        before_events.append("finally")


g = unstarted_gen()
print("close before start", g.close(), list(before_events))
try:
    next(g)
except StopIteration as exc:
    print("close before next", type(exc).__name__, exc.value)
print("close before again", g.close(), list(before_events))

# close after finish: finally runs once, only when the generator finishes
finish_events = []


def finish_gen():
    try:
        yield "item"
    finally:
        finish_events.append("finally")


g = finish_gen()
print("finish item", next(g))
try:
    next(g)
except StopIteration as exc:
    print("finish gone", type(exc).__name__, exc.value)
print("finish close", g.close(), list(finish_events))
print("finish close again", g.close(), list(finish_events))

# a generator that swallows GeneratorExit and returns is closed normally
swallow_events = []


def swallow_gen():
    try:
        yield 1
    except BaseException as exc:
        swallow_events.append("caught:" + type(exc).__name__)


g = swallow_gen()
print("swallow start", next(g))
print("swallow close", g.close(), list(swallow_events))

# a generator that yields while handling GeneratorExit is a RuntimeError
def ignore_close_gen():
    try:
        yield 1
    except BaseException as exc:
        if type(exc).__name__ == "GeneratorExit":
            yield "swallowed"
        raise


g = ignore_close_gen()
print("ignore close start", next(g))
try:
    g.close()
except RuntimeError as exc:
    print("ignore close error", type(exc).__name__, str(exc))

# re-entrant next() on the currently executing generator
reentrant_holder = {}


def reentrant_gen():
    reentrant_holder["result"] = next(reentrant_holder["self"])
    yield "after"


g = reentrant_gen()
reentrant_holder["self"] = g
try:
    next(g)
except ValueError as exc:
    print("reentrant next", type(exc).__name__, str(exc))

# StopIteration.value from a return value
def returns_value_gen():
    yield "value-1"
    return (7, "seven")


g = returns_value_gen()
print("return yield", next(g))
try:
    next(g)
except StopIteration as exc:
    print("return stop", type(exc).__name__, exc.value)
try:
    next(g)
except StopIteration as exc:
    print("return stop again", type(exc).__name__, exc.value)

# exception propagation out of a generator
def failing_gen():
    yield "ok"
    raise ValueError("propagated")


g = failing_gen()
print("fail yield", next(g))
try:
    next(g)
except ValueError as exc:
    print("fail error", type(exc).__name__, str(exc))
try:
    next(g)
except StopIteration as exc:
    print("fail closed", type(exc).__name__, exc.value)

# PEP 479: an escaping StopIteration becomes RuntimeError
def pep479_gen():
    yield "first"
    raise StopIteration("early")


g = pep479_gen()
print("pep479 yield", next(g))
try:
    next(g)
except RuntimeError as exc:
    print("pep479 error", type(exc).__name__, str(exc))

# yield from delegation: iteration, send, throw, return value, close/finally
delegate_events = []


def inner_delegate():
    try:
        received = yield "inner-ready"
        delegate_events.append("inner-received:" + str(received))
        yield ("inner-echo", received)
    except ValueError as exc:
        delegate_events.append("inner-caught:" + str(exc))
        yield ("inner-recovered", str(exc))
    finally:
        delegate_events.append("inner-finally")
    return ("inner-return", 99)


def outer_delegate():
    value = yield from inner_delegate()
    delegate_events.append("outer-resumed")
    yield ("outer-result", value)


delegate_events.clear()
for_result = list(outer_delegate())
print("delegate for", for_result)
print("delegate for events", list(delegate_events))

delegate_events.clear()
g = outer_delegate()
print("delegate send start", next(g))
print("delegate send alpha", g.send("alpha"))
print("delegate send beta", g.send("beta"))
try:
    next(g)
except StopIteration as exc:
    print("delegate send stop", type(exc).__name__, exc.value)
print("delegate send events", list(delegate_events))

delegate_events.clear()
g = outer_delegate()
print("delegate throw start", next(g))
print("delegate throw value", g.throw(ValueError("delegated-error")))
print("delegate throw resume", next(g))
try:
    next(g)
except StopIteration as exc:
    print("delegate throw stop", type(exc).__name__, exc.value)
print("delegate throw events", list(delegate_events))

delegate_events.clear()
g = outer_delegate()
print("delegate close start", next(g))
print("delegate close result", g.close(), list(delegate_events))
try:
    next(g)
except StopIteration as exc:
    print("delegate close stopped", type(exc).__name__, exc.value)


def list_delegate():
    result = yield from [10, 20]
    yield ("list-result", result)


print("delegate list", list(list_delegate()))

# nested generator pipelines
def source_gen(limit):
    for n in range(limit):
        yield n


def doubled_gen(src):
    for n in src:
        yield n * 2


def plus_one_gen(src):
    for n in src:
        yield n + 1


def tag_gen(src):
    for n in src:
        yield ("v", n)


print("pipeline", list(tag_gen(plus_one_gen(doubled_gen(source_gen(8))))))

# generator finalization with explicit close in a small loop
loop_closed = [0]


def loop_gen():
    try:
        yield "loop"
    finally:
        loop_closed[0] += 1


for _ in range(25):
    g = loop_gen()
    next(g)
    g.close()
print("gen close loop", loop_closed[0])


# ===========================================================================
# Tuples
# ===========================================================================

print("== tuples ==")


def pair_return(kind):
    if kind == 0:
        return 1, 2
    if kind == 1:
        return (3, 4)
    return "left", None


a, b = pair_return(0)
print("pair unpack 0", a, b)
a, b = pair_return(1)
print("pair unpack 1", a, b)
a, b = pair_return(2)
print("pair unpack 2", a, b)

# conditional/multiple return shapes at the call site
def shape_return(n):
    if n == 0:
        return (1, 2)
    if n == 1:
        return (3, 4, 5)
    if n == 2:
        return (6,)
    return ()


shape0_a, shape0_b = shape_return(0)
shape1_a, shape1_b, shape1_c = shape_return(1)
(shape2_only,) = shape_return(2)
shape3_empty = shape_return(3)
print(
    "shape unpack",
    shape0_a,
    shape0_b,
    shape1_a,
    shape1_b,
    shape1_c,
    shape2_only,
    shape3_empty == (),
    len(shape3_empty),
)

# swap in a Fibonacci-style loop
a, b = 1, 2
fib_swaps = []
for _ in range(10):
    fib_swaps.append(a)
    a, b = b, a + b
print("tuple swap", fib_swaps, a, b)

# unpacking literal lists/tuples and nested targets
a, b = [10, 20]
c, d = (30, 40)
[e, f] = [50, 60]
(g, h) = (70, 80)
i, (j, k) = (90, (100, 110))
l, [m, (n, o)] = (120, [130, (140, 150)])
print("unpack literals", a, b, c, d, e, f, g, h, i, j, k, l, m, n, o)

# mismatched lengths: exact stable ValueError messages
try:
    short_a, short_b = (1,)
except ValueError as exc:
    print("unpack short", type(exc).__name__)

try:
    long_a, long_b, long_c = (1, 2)
except ValueError as exc:
    print("unpack long", type(exc).__name__)

try:
    list_a, list_b = [1, 2, 3]
except ValueError as exc:
    print("unpack list long", type(exc).__name__)

# non-iterable TypeError (dynamic operand so the runtime error path runs)
def unpack_dynamic(value):
    first, second = value
    return first, second


try:
    unpack_dynamic(5)
except TypeError as exc:
    print("unpack non-iterable", type(exc).__name__)

# tuple identity through a function/return
t = (1, 2)


def passthrough(value):
    return value


def passthrough_pair(value):
    return value, value


x, y = (1, 2)
print(
    "tuple identity",
    t is t,
    passthrough(t) is t,
    passthrough_pair(t)[0] is t,
    passthrough_pair(t)[1] is t,
    x,
    y,
)

# hash equality and set/dict keys
t1 = (1, "a")
t2 = tuple([1, "a"])
print("tuple equal", t1 == t2, hash(t1) == hash(t2))
lookup = {t1: "tuple-value"}
print("tuple dict", lookup[t2], t2 in lookup, len(lookup))
tuple_set = {t1, t2}
print("tuple set", len(tuple_set), t1 in tuple_set, t2 in tuple_set)

# pickle roundtrip through importlib-loaded pickle, including nested tuples
nested = ((1, 2), (3, (4, 5)), ("a", (6, 7)))
pickled = pickle.dumps(nested)
loaded = pickle.loads(pickled)
p_a, p_b, p_c = loaded
print(
    "pickle tuple",
    loaded == nested,
    loaded is not nested,
    type(loaded).__name__,
    p_a,
    p_b,
    p_c,
)
(a1, a2), (b1, (b2, b3)), (c1, (c2, c3)) = loaded
print(
    "pickle unpack",
    a1,
    a2,
    b1,
    b2,
    b3,
    c1,
    c2,
    c3,
    type(loaded).__name__,
)

# repr/str and truthiness of empty/non-empty tuples
empty = ()
nonempty = (0,)
print(
    "tuple repr",
    repr(empty),
    str(empty),
    bool(empty),
    len(empty),
    repr(nonempty),
    bool(nonempty),
    repr((1, "a", (2, 3))),
    str((1, "a", (2, 3))),
)


# ===========================================================================
# Codecs
# ===========================================================================

print("== codecs ==")


def show_unicode_error(label, fn):
    try:
        fn()
    except UnicodeError as exc:
        print(
            label,
            type(exc).__name__,
            exc.encoding,
            exc.start,
            exc.end,
            exc.reason,
        )
    else:
        print(label, "no-error")


def show_error_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__)
    else:
        print(label, "no-error")


# UTF-8 valid samples: ASCII, empty, German, Greek, CJK, emoji
utf8_samples = [
    ("ascii", "Hello, UTF-8!"),
    ("empty", ""),
    ("german", "gr\u00fc\u00dfe"),
    ("greek", "\u03b1\u03b2\u03b3"),
    ("cjk", "\u6f22\u5b57"),
    ("emoji", "\U0001f600\U0001f680"),
]
for label, text in utf8_samples:
    encoded = text.encode("utf-8")
    decoded = encoded.decode("utf-8")
    print(
        "utf8",
        label,
        encoded.hex(),
        decoded == text,
        len(encoded),
        len(decoded),
    )

# explicit ascii and latin-1 encode/decode
print(
    "ascii encode",
    "ASCII text 123".encode("ascii").hex(),
    b"ASCII text 123".decode("ascii") == "ASCII text 123",
)
latin_text = "caf\u00e9 \u00fcber"
latin_bytes = latin_text.encode("latin-1")
print(
    "latin1 roundtrip",
    latin_bytes.hex(),
    latin_bytes.decode("latin-1") == latin_text,
)
print("latin1 decode byte", b"caf\xe9".decode("latin-1") == "caf\u00e9")

# utf-8-sig BOM handling
sig_text = "sig \u00e9"
sig_bytes = sig_text.encode("utf-8-sig")
print(
    "utf8-sig encode",
    sig_bytes.hex(),
    sig_bytes.decode("utf-8-sig") == sig_text,
)
print(
    "utf8-sig decode",
    b"\xef\xbb\xbfhello".decode("utf-8-sig") == "hello",
    b"\xef\xbb\xbf".decode("utf-8-sig") == "",
)
print(
    "utf8-sig recode",
    b"\xef\xbb\xbftest".decode("utf-8-sig").encode("utf-8-sig").hex(),
)

# strict decode errors: stable attributes
show_unicode_error(
    "utf8 strict invalid byte",
    lambda: b"a\xffb".decode("utf-8", "strict"),
)
show_unicode_error(
    "utf8 strict continuation",
    lambda: b"\xc3\x28".decode("utf-8"),
)
show_unicode_error(
    "utf8 strict surrogate",
    lambda: b"\xed\xa0\x80".decode("utf-8"),
)

# error handlers on invalid UTF-8 decoding
invalid_utf8 = b"a\xffb"
print("decode ignore", invalid_utf8.decode("utf-8", "ignore") == "ab")
print(
    "decode replace",
    invalid_utf8.decode("utf-8", "replace") == "a\ufffdb",
)
print(
    "decode backslashreplace",
    invalid_utf8.decode("utf-8", "backslashreplace") == "a\\xffb",
)
print(
    "decode surrogateescape",
    invalid_utf8.decode("utf-8", "surrogateescape") == "a\udcffb",
)
print(
    "surrogateescape roundtrip",
    "a\udcffb".encode("utf-8", "surrogateescape") == b"a\xffb",
)
print(
    "decode surrogatepass",
    b"\xed\xa0\x80".decode("utf-8", "surrogatepass") == chr(0xD800),
)
show_error_type(
    "decode surrogatepass invalid",
    lambda: b"\xff".decode("utf-8", "surrogatepass"),
)

# error handlers on ASCII encoding of non-ASCII text
show_unicode_error(
    "ascii strict encode",
    lambda: "caf\u00e9".encode("ascii", "strict"),
)
print(
    "ascii encode ignore",
    "caf\u00e9".encode("ascii", "ignore").hex(),
)
print(
    "ascii encode replace",
    "caf\u00e9".encode("ascii", "replace").hex(),
)
print(
    "ascii encode backslashreplace",
    "caf\u00e9".encode("ascii", "backslashreplace").hex(),
)
show_error_type(
    "ascii surrogateescape non-ascii",
    lambda: "caf\u00e9".encode("ascii", "surrogateescape"),
)

# lone surrogates created with chr()
lone_high = chr(0xD800)
lone_low = chr(0xDCFF)
print(
    "surrogatepass encode",
    lone_high.encode("utf-8", "surrogatepass").hex(),
)
print(
    "surrogatepass decode",
    b"\xed\xa0\x80".decode("utf-8", "surrogatepass") == lone_high,
)
print(
    "surrogateescape encode",
    lone_low.encode("utf-8", "surrogateescape").hex(),
)
print(
    "surrogateescape decode",
    b"\xff".decode("utf-8", "surrogateescape") == lone_low,
)
print(
    "lone ignore",
    lone_high.encode("utf-8", "ignore") == b"",
)
print(
    "lone replace",
    lone_high.encode("utf-8", "replace") == b"?",
)
print(
    "lone backslashreplace",
    lone_high.encode("utf-8", "backslashreplace") == b"\\ud800",
)
show_unicode_error(
    "lone strict encode",
    lambda: lone_high.encode("utf-8"),
)
show_error_type(
    "lone surrogateescape high",
    lambda: lone_high.encode("utf-8", "surrogateescape"),
)

# custom error handler registered via codecs.register_error
custom_calls = []


def custom_error_handler(exc):
    custom_calls.append(type(exc).__name__)
    if isinstance(exc, UnicodeDecodeError):
        return ("<bad>", exc.end)
    if isinstance(exc, UnicodeEncodeError):
        return ("?", exc.end)
    raise exc


codecs.register_error("p46_custom_handler", custom_error_handler)
print(
    "custom decode",
    b"a\xffb".decode("utf-8", "p46_custom_handler") == "a<bad>b",
)
print(
    "custom encode",
    "caf\u00e9".encode("ascii", "p46_custom_handler") == b"caf?",
)
print("custom calls", custom_calls)

# codecs.encode/decode parity with str.encode/bytes.decode
print(
    "codecs encode parity",
    codecs.encode("h\u00e9llo", "utf-8")
    == "h\u00e9llo".encode("utf-8"),
)
print(
    "codecs decode parity",
    codecs.decode(b"h\xc3\xa9llo", "utf-8")
    == b"h\xc3\xa9llo".decode("utf-8"),
)
print(
    "codecs ascii parity",
    codecs.encode("caf\u00e9", "ascii", "replace")
    == "caf\u00e9".encode("ascii", "replace"),
)
print(
    "codecs decode errors parity",
    codecs.decode(b"a\xffb", "utf-8", "ignore")
    == b"a\xffb".decode("utf-8", "ignore"),
)

# incremental UTF-8 decoding
incremental = codecs.getincrementaldecoder("utf-8")()
inc_parts = []
inc_parts.append(incremental.decode(b"h\xc3", False))
inc_parts.append(incremental.decode(b"\xa9llo", False))
inc_parts.append(incremental.decode(b"", True))
print(
    "incremental decode",
    "".join(inc_parts) == "h\u00e9llo",
    len(inc_parts),
    len("".join(inc_parts)),
)

# bytearray decoding
print(
    "bytearray decode",
    bytearray(b"h\xc3\xa9llo").decode("utf-8") == "h\u00e9llo",
)
print(
    "bytearray ascii",
    bytearray(b"abc").decode("ascii") == "abc",
)

# unknown encoding LookupError
try:
    codecs.lookup("p46-no-such-encoding")
except LookupError as exc:
    print("lookup unknown encoding", type(exc).__name__)
try:
    b"abc".decode("p46-no-such-encoding")
except LookupError as exc:
    print("decode unknown encoding", type(exc).__name__)
try:
    "abc".encode("p46-no-such-encoding")
except LookupError as exc:
    print("encode unknown encoding", type(exc).__name__)


# ===========================================================================
# Hashlib
# ===========================================================================

print("== hashlib ==")

for name in ("sha256", "sha1", "md5"):
    empty_hash = hashlib.new(name)
    print("hash empty", name, empty_hash.hexdigest())
    abc_hash = hashlib.new(name, b"abc")
    print(
        "hash abc",
        name,
        abc_hash.hexdigest(),
        abc_hash.digest().hex(),
        len(abc_hash.digest()),
        abc_hash.digest_size,
        abc_hash.block_size,
    )
    print(
        "hash name",
        name,
        abc_hash.name,
        hashlib.new(name, b"abc").hexdigest() == abc_hash.hexdigest(),
    )

# bytes/bytearray/memoryview inputs
buffer_data = b"buffer input 0123456789"
bytes_digest = hashlib.sha256(buffer_data).hexdigest()
bytearray_digest = hashlib.sha256(bytearray(buffer_data)).hexdigest()
memoryview_digest = hashlib.sha256(memoryview(buffer_data)).hexdigest()
print(
    "hash buffer inputs",
    bytes_digest == bytearray_digest,
    bytearray_digest == memoryview_digest,
    len(bytes_digest),
)

# incremental update with various chunk sizes equals one-shot
chunk_data = b"The quick brown fox jumps over the lazy dog. " * 7
chunk_oneshot = hashlib.sha256(chunk_data).hexdigest()
for chunk_size in (1, 3, 7, 64, 1000):
    h = hashlib.sha256()
    for offset in range(0, len(chunk_data), chunk_size):
        h.update(chunk_data[offset : offset + chunk_size])
    print(
        "hash incremental",
        chunk_size,
        h.hexdigest() == chunk_oneshot,
    )

# copy() continues independently
base = hashlib.sha256(b"start")
base_before = base.hexdigest()
copy = base.copy()
base.update(b"-base")
copy.update(b"-copy")
print(
    "hash copy",
    base_before == hashlib.sha256(b"start").hexdigest(),
    base.hexdigest() == hashlib.sha256(b"start-base").hexdigest(),
    copy.hexdigest() == hashlib.sha256(b"start-copy").hexdigest(),
)

# digest() vs hexdigest(), and updates after digest()
h = hashlib.sha256(b"abc")
print(
    "hash digest forms",
    h.digest().hex() == h.hexdigest(),
    len(h.digest()),
    len(h.hexdigest()),
)
h.update(b"def")
print(
    "hash update after digest",
    h.hexdigest() == hashlib.sha256(b"abcdef").hexdigest(),
)

# big deterministic repeat input (128 KiB)
pattern = (
    b"hydro-p46-pattern-0123456789-"
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZ-abcdefghijklmnopqrstuvwxyz\n"
)
big = (pattern * ((131072 // len(pattern)) + 1))[:131072]
print("hash big length", len(big))
for name in ("sha256", "sha1", "md5"):
    print("hash big", name, hashlib.new(name, big).hexdigest())
big_one_shot = hashlib.sha256(big).hexdigest()
h = hashlib.sha256()
for offset in range(0, len(big), 4096):
    h.update(big[offset : offset + 4096])
print("hash big incremental", h.hexdigest() == big_one_shot)


# ===========================================================================
# functools.lru_cache / functools.cache
# ===========================================================================

print("== lru_cache ==")


def show_info(label, wrapper):
    info = wrapper.cache_info()
    print(
        label,
        info.hits,
        info.misses,
        info.maxsize,
        info.currsize,
        len(info),
        info[0],
        info[1],
        tuple(info),
    )


# unbounded cache, cache_clear, cache_parameters
unbounded_calls = []


@functools.lru_cache(maxsize=None)
def unbounded(n):
    unbounded_calls.append(n)
    return n * 10


print("unbounded values", unbounded(1), unbounded(2), unbounded(1))
print("unbounded calls", unbounded_calls)
show_info("unbounded info", unbounded)
unbounded_params = unbounded.cache_parameters()
print(
    "unbounded params",
    unbounded_params["maxsize"],
    unbounded_params["typed"],
    unbounded_params is not unbounded.cache_parameters(),
)
print("unbounded clear", unbounded.cache_clear())
show_info("unbounded cleared", unbounded)
print("unbounded after clear", unbounded(1), unbounded(1))
print("unbounded calls after clear", unbounded_calls)
show_info("unbounded after clear info", unbounded)


# @functools.cache
@functools.cache
def cached(n):
    return n + 1


print("cache values", cached(5), cached(5))
show_info("cache info", cached)
cache_params = cached.cache_parameters()
print("cache params", cache_params["maxsize"], cache_params["typed"])
print("cache clear", cached.cache_clear())
show_info("cache cleared", cached)


# maxsize=0, negative maxsize
zero_calls = []


@functools.lru_cache(maxsize=0)
def zero(n):
    zero_calls.append(n)
    return n * 3


print("zero values", zero(1), zero(1), zero(2))
print("zero calls", zero_calls)
show_info("zero info", zero)
print("zero params", zero.cache_parameters()["maxsize"])

negative_calls = []


@functools.lru_cache(maxsize=-1)
def negative(n):
    negative_calls.append(n)
    return n


print("negative values", negative(1), negative(1), negative(2))
print("negative calls", negative_calls)
show_info("negative info", negative)
print("negative params", negative.cache_parameters()["maxsize"])


# maxsize=1 and maxsize=2: eviction order and LRU refresh
single_calls = []


@functools.lru_cache(maxsize=1)
def single(n):
    single_calls.append(n)
    return n


print("single values", single(1), single(1), single(2), single(1))
print("single calls", single_calls)
show_info("single info", single)

bounded_calls = []


@functools.lru_cache(maxsize=2)
def bounded(n):
    bounded_calls.append(n)
    return n * 100


print(
    "bounded values",
    bounded(1),
    bounded(2),
    bounded(1),
    bounded(3),
    bounded(2),
    bounded(4),
    bounded(1),
)
print("bounded calls", bounded_calls)
show_info("bounded info", bounded)
print("bounded clear", bounded.cache_clear())
show_info("bounded cleared", bounded)
print("bounded after clear", bounded(1), bounded_calls)
show_info("bounded after clear info", bounded)


# typed=True
typed_calls = []


@functools.lru_cache(maxsize=None, typed=True)
def typed(x):
    typed_calls.append(type(x).__name__)
    return x


print(
    "typed values",
    typed(1),
    typed(1.0),
    typed(True),
    typed(1),
    typed("x"),
    typed("x"),
)
print("typed calls", typed_calls)
show_info("typed info", typed)
typed_params = typed.cache_parameters()
print("typed params", typed_params["maxsize"], typed_params["typed"])


# positional multi-arg int/str keys
multi_calls = []


@functools.lru_cache(maxsize=4)
def multi(a, b):
    multi_calls.append((a, b))
    return (a, b)


print(
    "multi values",
    multi(1, "a"),
    multi(1, "a"),
    multi(2, "b"),
    multi(1, "b"),
    multi(1, "a"),
)
print("multi calls", multi_calls)
show_info("multi info", multi)

# keyword calls and positional/keyword key shapes
kw_calls = []


@functools.lru_cache(maxsize=None)
def kw(a, b=0):
    kw_calls.append((a, b))
    return a * 10 + b


print(
    "kw values",
    kw(1, b=2),
    kw(1, b=2),
    kw(a=1, b=2),
    kw(b=2, a=1),
    kw(3, 4),
)
print("kw calls", kw_calls)
show_info("kw info", kw)


# recursive fib through the wrapper
fib_calls = []


@functools.lru_cache(maxsize=None)
def fib(n):
    fib_calls.append(n)
    return n if n < 2 else fib(n - 1) + fib(n - 2)


print("fib value", fib(10), len(fib_calls))
show_info("fib info", fib)


# reentrant call with the same key keeps one entry
reentrant_calls = []
reentrant_flag = [True]


@functools.lru_cache(maxsize=2)
def reentrant(a, b):
    reentrant_calls.append((a, b))
    if reentrant_flag[0]:
        reentrant_flag[0] = False
        return reentrant(a, b)
    return 42


print("reentrant first", reentrant(1, 2))
print("reentrant hit", reentrant(1, 2))
print("reentrant calls", reentrant_calls)
show_info("reentrant info", reentrant)


# unhashable arguments raise TypeError before calling the wrapped function
unhashable_calls = []


@functools.lru_cache(maxsize=None)
def unhashable(x):
    unhashable_calls.append(type(x).__name__)
    return 1


try:
    unhashable([1, 2])
except TypeError as exc:
    print("lru unhashable list", type(exc).__name__)
try:
    unhashable(([1],))
except TypeError as exc:
    print("lru unhashable tuple", type(exc).__name__)
print("lru unhashable calls", len(unhashable_calls))
print("lru unhashable valid", unhashable(1), len(unhashable_calls))
show_info("lru unhashable info", unhashable)


# user object key with deterministic __hash__/__eq__ counters
key_hash_calls = [0]
key_eq_calls = [0]


class CountedKey:
    def __init__(self, item):
        self.item = item

    def __hash__(self):
        key_hash_calls[0] += 1
        return self.item

    def __eq__(self, other):
        key_eq_calls[0] += 1
        return isinstance(other, CountedKey) and self.item == other.item


key_calls = []


@functools.lru_cache(maxsize=2)
def counted(key):
    key_calls.append(key.item)
    return key.item * 10


print(
    "counted miss",
    counted(CountedKey(1)),
    key_hash_calls[0],
    key_eq_calls[0],
)
print(
    "counted miss2",
    counted(CountedKey(2)),
    key_hash_calls[0],
    key_eq_calls[0],
)
show_info("counted info", counted)
print(
    "counted hit",
    counted(CountedKey(1)),
    key_hash_calls[0],
    key_eq_calls[0],
)
show_info("counted hit info", counted)
print(
    "counted evict",
    counted(CountedKey(3)),
    key_hash_calls[0],
    key_eq_calls[0],
)
print("counted calls", key_calls)
show_info("counted evict info", counted)


# __wrapped__ and copied metadata
def original_fn(x):
    """doc for lru wrapper"""
    return x * 2


wrapped_fn = functools.lru_cache(maxsize=None)(original_fn)
print(
    "wrapped identity",
    wrapped_fn.__wrapped__ is original_fn,
    wrapped_fn.__name__ == original_fn.__name__,
    wrapped_fn.__doc__ == original_fn.__doc__,
    wrapped_fn.__module__ == original_fn.__module__,
)
print("wrapped result", wrapped_fn(4), wrapped_fn(4))
show_info("wrapped info", wrapped_fn)


# descriptor binding through __get__
def box_add(self, n):
    return self.base + n


wrapped_method = functools.lru_cache(maxsize=None)(box_add)


class Box:
    def __init__(self, base):
        self.base = base

    add = wrapped_method


box1 = Box(10)
box2 = Box(20)
print(
    "method values",
    box1.add(5),
    box1.add(5),
    box2.add(5),
    box1.add(7),
)
show_info("method info", wrapped_method)

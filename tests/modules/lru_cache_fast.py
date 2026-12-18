"""Differential semantics for the native ``functools.lru_cache`` fast path.

Prints deterministic output only: no ids/addresses, no raw pickle bytes, no
wrapper reprs and no implementation-specific exception messages. Under
CPython 3.14.9 this is the expected baseline; Hydro must match byte-for-byte.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# functools.py and pickle.py are test scripts; drop it and avoid static imports
# so stdlib modules import instead of the siblings.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import functools
import importlib

pickle = importlib.import_module("pic" + "kle")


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
        tuple(info),
    )


def exception_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__)
    else:
        print(label, "no-error")


# --- unbounded cache, cache_clear, cache_parameters -------------------------
unbounded_calls = []


@functools.lru_cache(maxsize=None)
def unbounded(n):
    unbounded_calls.append(n)
    return n * 10


print("unbounded values", unbounded(1), unbounded(2), unbounded(1))
print("unbounded calls", unbounded_calls)
show_info("unbounded info", unbounded)
params = unbounded.cache_parameters()
print(
    "unbounded params",
    params["maxsize"],
    params["typed"],
    params is not unbounded.cache_parameters(),
)
print("unbounded clear", unbounded.cache_clear())
show_info("unbounded cleared", unbounded)
print("unbounded after clear", unbounded(1), unbounded(1))
show_info("unbounded after clear info", unbounded)


# --- @functools.cache and the default maxsize -------------------------------
@functools.cache
def cached(n):
    return n + 1


print("cache values", cached(5), cached(5))
show_info("cache info", cached)
cached_params = cached.cache_parameters()
print("cache params", cached_params["maxsize"], cached_params["typed"])


@functools.lru_cache()
def defaulted(n):
    return n


defaulted(1)
defaulted(1)
show_info("default info", defaulted)
default_params = defaulted.cache_parameters()
print("default params", default_params["maxsize"], default_params["typed"])


# --- bounded caches: eviction order and LRU refresh --------------------------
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
    bounded(3),
    bounded(1),
)
print("bounded calls", bounded_calls)
show_info("bounded info", bounded)


@functools.lru_cache(maxsize=1)
def single(n):
    return n


single(1)
single(1)
single(2)
single(1)
single(2)
show_info("single info", single)


zero_calls = []


@functools.lru_cache(maxsize=0)
def zero(n):
    zero_calls.append(n)
    return n


print("zero values", zero(1), zero(1), zero(2))
print("zero calls", zero_calls)
show_info("zero info", zero)
zero_params = zero.cache_parameters()
print("zero params", zero_params["maxsize"], zero_params["typed"])


negative_calls = []


@functools.lru_cache(maxsize=-3)
def negative(n):
    negative_calls.append(n)
    return n


print("negative values", negative(1), negative(1))
print("negative calls", negative_calls)
show_info("negative info", negative)
print("negative params", negative.cache_parameters()["maxsize"])


# --- typed vs untyped keys, single-argument fast types -----------------------
typed_calls = []


@functools.lru_cache(maxsize=None, typed=True)
def typed(n):
    typed_calls.append(type(n).__name__)
    return n


print("typed values", typed(1), typed(1.0), typed(1), typed(True), typed(1.0))
print("typed calls", typed_calls)
show_info("typed info", typed)
typed_params = typed.cache_parameters()
print("typed params", typed_params["maxsize"], typed_params["typed"])


@functools.lru_cache(maxsize=None)
def untyped(n):
    return type(n).__name__


print("untyped values", untyped(1), untyped(1.0), untyped(1), untyped(True), untyped("1"))
show_info("untyped info", untyped)


multi_calls = []


@functools.lru_cache(maxsize=None)
def multi(a, b):
    multi_calls.append((type(a).__name__, type(b).__name__))
    return a + b


print("multi values", multi(1, 2), multi(1.0, 2.0), multi(True, 2))
print("multi calls", multi_calls)
show_info("multi info", multi)


@functools.lru_cache(maxsize=None, typed=True)
def typed_kw(x):
    return type(x).__name__


print("typed kw values", typed_kw(x=1), typed_kw(x=1.0), typed_kw(x=1))
show_info("typed kw info", typed_kw)


# --- keyword ordering and mixed positional/keyword keys ----------------------
kw_calls = []


@functools.lru_cache(maxsize=None)
def kw(a, b=0):
    kw_calls.append((a, b))
    return a * 10 + b


print("kw values", kw(1, b=2), kw(1, b=2), kw(a=1, b=2), kw(b=2, a=1))
print("kw calls", kw_calls)
show_info("kw info", kw)


# --- unhashable arguments raise before calling the wrapped function ---------
unhashable_calls = []


@functools.lru_cache(maxsize=None)
def unhashable(x):
    unhashable_calls.append(x)
    return 1


exception_type("unhashable list", lambda: unhashable([1, 2]))
exception_type("unhashable tuple", lambda: unhashable(([1],)))
print("unhashable calls", len(unhashable_calls))
print("unhashable valid", unhashable(1), len(unhashable_calls))


# --- exceptions inside the wrapped function are not cached -------------------
flaky_calls = []


@functools.lru_cache(maxsize=None)
def flaky(n):
    flaky_calls.append(n)
    if n < 0:
        raise ValueError("bad")
    return n * 2


exception_type("flaky first", lambda: flaky(-1))
print("flaky count one", len(flaky_calls))
exception_type("flaky second", lambda: flaky(-1))
print("flaky count two", len(flaky_calls))
show_info("flaky failed info", flaky)
print("flaky ok", flaky(3))
show_info("flaky ok info", flaky)


# --- recursive calls through the wrapper ------------------------------------
@functools.lru_cache(maxsize=None)
def fib(n):
    return n if n < 2 else fib(n - 1) + fib(n - 2)


print("fib", fib(10))
show_info("fib info", fib)


# --- descriptor binding via __get__ -----------------------------------------
def box_add(self, n):
    return self.base + n


wrapped_box_add = functools.lru_cache(maxsize=None)(box_add)


class Box:
    def __init__(self, base):
        self.base = base

    add = wrapped_box_add


b1 = Box(10)
b2 = Box(20)
print("method values", b1.add(1), b1.add(1), b2.add(1))
show_info("method box info", wrapped_box_add)


# --- __wrapped__ and copied metadata ----------------------------------------
def original(x):
    """doc text"""
    return x + 1


wrapped = functools.lru_cache(maxsize=None)(original)
print("wrapped is", wrapped.__wrapped__ is original)
print(
    "metadata",
    wrapped.__name__,
    wrapped.__qualname__ == original.__qualname__,
    wrapped.__doc__ == original.__doc__,
    wrapped.__module__ == original.__module__,
)
print("wrapped result", wrapped(2))


# --- pickle roundtrip through the module global -----------------------------
@functools.lru_cache(maxsize=None)
def pickled_function(n):
    return n * 7


print("pickle original", pickled_function(6))
loaded = pickle.loads(pickle.dumps(pickled_function))
print("pickle loaded", loaded(6))


# --- maxsize=0 bypasses key creation, hashing and unhashable checks --------
zero_unhashable_calls = []


@functools.lru_cache(maxsize=0)
def zero_unhashable(x):
    zero_unhashable_calls.append(x)
    return x


print("zero unhashable list", zero_unhashable([1, 2]))
print("zero unhashable calls", len(zero_unhashable_calls))
show_info("zero unhashable info", zero_unhashable)

zero_hash_calls = [0]


class ZeroHashKey:
    def __hash__(self):
        zero_hash_calls[0] += 1
        return 1


@functools.lru_cache(maxsize=0)
def zero_hashed(x):
    return "called"


print("zero hash result", zero_hashed(ZeroHashKey()), zero_hash_calls[0])
show_info("zero hash info", zero_hashed)


# --- reentrant duplicate-key insertion keeps one node ---------------------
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
show_info("reentrant info", reentrant)
print("reentrant evict one", reentrant(3, 4), reentrant(5, 6))
show_info("reentrant evicted info", reentrant)
print("reentrant after evict", reentrant(1, 2))
print("reentrant calls", reentrant_calls)
show_info("reentrant final info", reentrant)


# --- custom key hash/eq counting: one __hash__ per wrapper invocation -----
hash_calls = [0]
eq_calls = [0]


class CountedKey:
    def __init__(self, item):
        self.item = item

    def __hash__(self):
        hash_calls[0] += 1
        return self.item

    def __eq__(self, other):
        eq_calls[0] += 1
        return isinstance(other, CountedKey) and self.item == other.item


counted_calls = []


@functools.lru_cache(maxsize=2)
def counted(key):
    counted_calls.append(key.item)
    return key.item * 10


print("counted miss", counted(CountedKey(1)), hash_calls[0], eq_calls[0])
print("counted miss2", counted(CountedKey(2)), hash_calls[0], eq_calls[0])
show_info("counted miss2 info", counted)
print("counted hit", counted(CountedKey(1)), hash_calls[0], eq_calls[0])
show_info("counted hit info", counted)
print("counted evict", counted(CountedKey(3)), hash_calls[0], eq_calls[0])
show_info("counted evict info", counted)
print("counted calls", counted_calls)


# --- cache_clear reentrantly from __eq__ swaps the dict safely -------------
clear_calls = []
clear_target = [None]
clear_armed = [True]


class ClearKey:
    def __init__(self, item):
        self.item = item

    def __hash__(self):
        return self.item

    def __eq__(self, other):
        if isinstance(other, ClearKey):
            if clear_armed[0] and clear_target[0] is not None:
                clear_armed[0] = False
                clear_target[0].cache_clear()
            return self.item == other.item
        return NotImplemented


@functools.lru_cache(maxsize=None)
def clearable(key):
    clear_calls.append(key.item)
    return key.item * 2


clear_target[0] = clearable
print("clear first", clearable(ClearKey(1)), clear_calls)
show_info("clear first info", clearable)
print("clear trigger", clearable(ClearKey(1)), clear_calls)
show_info("clear trigger info", clearable)
print("clear after", clearable(ClearKey(1)), clear_calls)
show_info("clear after info", clearable)

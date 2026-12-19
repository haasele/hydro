#!/usr/bin/env python3
"""Containers and builtin-function micro-benchmarks (P43).

Covers the three pybench programs (deque, Counter + defaultdict,
isinstance/getattr/hasattr on a plain class) plus the container/builtin
hot paths around them. Run under ``taskset -c 2`` against a release AOT build
(``tea build``) or CPython 3.14.9.

Usage:
    python3 benchmarks/hydro/containers.py [--repeats N] [--only a,b]
"""

import collections
import heapq
import sys
import time

WORDS = ["w%d" % (i % 5000) for i in range(200_000)]


class _Plain:
    def __init__(self):
        self.a = 1
        self.b = 2


PLAIN = _Plain()
PLAIN2 = [PLAIN]


def b_deque():
    d = collections.deque()
    for i in range(200_000):
        d.append(i)
    while d:
        d.popleft()


def b_counter():
    collections.Counter(WORDS)
    dd = collections.defaultdict(list)
    for i, x in enumerate(WORDS[:140_000]):
        dd[x].append(i)


def b_introspect():
    for _ in range(100_000):
        isinstance(PLAIN, _Plain)
        getattr(PLAIN, "a")
        hasattr(PLAIN, "zzz")


def b_heap():
    h = []
    for i in range(200_000):
        heapq.heappush(h, (i * 7919) % 200_000)
    for _ in range(200_000):
        heapq.heappop(h)


def b_counter_ctor():
    collections.Counter(WORDS)


def b_defaultdict():
    dd = collections.defaultdict(list)
    for i, x in enumerate(WORDS[:140_000]):
        dd[x].append(i)


def b_len():
    values = [1, 2, 3]
    total = 0
    for _ in range(200_000):
        total += len(values)
    return total


def b_isinstance_tuple():
    total = 0
    for _ in range(100_000):
        total += isinstance(PLAIN, (int, str, list, dict, _Plain))
    return total


def b_getattr_default():
    total = 0
    for _ in range(100_000):
        total += getattr(PLAIN, "a", 0)
        total += getattr(PLAIN, "zzz", 0)
    return total


def b_hasattr_miss():
    total = 0
    for _ in range(200_000):
        total += hasattr(PLAIN, "zzz")
    return total


def b_callable():
    total = 0
    for _ in range(200_000):
        total += callable(PLAIN)
    return total


def b_setattr():
    for i in range(200_000):
        setattr(PLAIN, "a", i)


def b_heap_int():
    h = []
    for i in range(200_000):
        heapq.heappush(h, (i * 7919) % 200_000)
    total = 0
    for _ in range(200_000):
        total += heapq.heappop(h)
    return total


def b_sorted_key():
    return sorted(WORDS[:20_000], key=len)


def b_min_key():
    return min(WORDS[:20_000], key=len)


def b_max_key():
    return max(WORDS[:20_000], key=len)


# (name, function, operation count used for ns/op)
CASES = [
    ("deque", b_deque, 400_000),
    ("counter", b_counter, 340_000),
    ("introspect", b_introspect, 300_000),
    ("heapq", b_heap, 400_000),
    ("counter_ctor", b_counter_ctor, 200_000),
    ("defaultdict", b_defaultdict, 140_000),
    ("len", b_len, 200_000),
    ("isinstance_tuple", b_isinstance_tuple, 100_000),
    ("getattr_default", b_getattr_default, 200_000),
    ("hasattr_miss", b_hasattr_miss, 200_000),
    ("callable", b_callable, 200_000),
    ("setattr", b_setattr, 200_000),
    ("heapq_int", b_heap_int, 400_000),
    ("sorted_key", b_sorted_key, 20_000),
    ("min_key", b_min_key, 20_000),
    ("max_key", b_max_key, 20_000),
]


def parse_args():
    repeats = 3
    only = None
    args = sys.argv[1:]
    index = 0
    while index < len(args):
        if args[index] == "--repeats" and index + 1 < len(args):
            repeats = int(args[index + 1])
            index += 2
        elif args[index] == "--only" and index + 1 < len(args):
            only = {part.strip() for part in args[index + 1].split(",") if part.strip()}
            index += 2
        else:
            index += 1
    return repeats, only


def main():
    repeats, only = parse_args()
    for name, case, ops in CASES:
        if only is not None and name not in only:
            continue
        case()  # warm up and validate
        best = None
        for _ in range(repeats):
            start = time.perf_counter_ns()
            case()
            elapsed = time.perf_counter_ns() - start
            if best is None or elapsed < best:
                best = elapsed
        ms = best / 1_000_000.0
        print("%s %.2f ms %.1f ns/op" % (name, ms, best / ops))


if __name__ == "__main__":
    main()

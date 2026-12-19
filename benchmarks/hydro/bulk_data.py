#!/usr/bin/env python3
"""Bulk-data micro-benchmarks (P49).

Copies the pybench programs for sorting, text-line files, base64/zlib, string
concatenation, regex findall/sub and pickle, with a ``time.perf_counter``
harness (best of five). Run under ``taskset -c 2`` against a release AOT build
(``tea build``) or CPython 3.14.9.

Usage:
    python3 benchmarks/hydro/bulk_data.py [--repeats N] [--only a,b]
"""

import base64
import functools
import pickle
import random
import re
import sys
import tempfile
import time
import zlib

_EMAIL = re.compile(r"\b[\w.]+@[\w.]+\.(?:com|org)\b")
_TEXT = None
_RAND_LIST = None
_BLOB = None
_RECORDS = None


def _text():
    global _TEXT
    if _TEXT is None:
        rnd = random.Random(2)
        words = [
            "alpha",
            "beta",
            "gamma",
            "delta",
            "python",
            "async",
            "loop",
            "mail@example.com",
            "foo_bar",
            "42",
            "3.14",
            "lorem",
            "ipsum",
            "user@host.org",
        ]
        _TEXT = " ".join(rnd.choice(words) for _ in range(60_000))
    return _TEXT


def _rand_list():
    global _RAND_LIST
    if _RAND_LIST is None:
        rnd = random.Random(3)
        _RAND_LIST = [rnd.random() for _ in range(150_000)]
    return _RAND_LIST


def _blob():
    global _BLOB
    if _BLOB is None:
        rnd = random.Random(6)
        _BLOB = bytes(rnd.getrandbits(8) for _ in range(256)) * 4096
    return _BLOB


def _records():
    global _RECORDS
    if _RECORDS is None:
        rnd = random.Random(5)
        _RECORDS = [
            {
                "id": i,
                "name": f"user{i}",
                "score": rnd.random() * 100,
                "tags": ["a", "b", "c"][: i % 4],
                "nested": {"x": i, "y": [i, i + 1], "ok": i % 2 == 0},
            }
            for i in range(4000)
        ]
    return _RECORDS


def b_sort_float():
    sorted(_rand_list())


def b_sort_key():
    rnd = random.Random(4)
    data = [(rnd.randint(0, 1000), rnd.random(), str(i)) for i in range(80_000)]
    data.sort(key=lambda t: (t[0], -t[1]))


def b_textfile():
    with tempfile.TemporaryFile("w+", encoding="utf-8") as f:
        for i in range(80_000):
            f.write(f"line {i} some text here\n")
        f.seek(0)
        n = 0
        for _ in f:
            n += 1


def b_base64():
    base64.b64decode(base64.b64encode(_blob()))


def b_zlib():
    zlib.decompress(zlib.compress(_blob(), 6))


def b_concat():
    s = ""
    for i in range(80_000):
        s += "x"
    b = bytearray()
    for i in range(80_000):
        b += b"y"


def b_regex():
    t = _text()
    _EMAIL.findall(t)
    re.sub(r"\d+(?:\.\d+)?", "<N>", t)


def b_pickle():
    pickle.loads(pickle.dumps(_records(), protocol=pickle.HIGHEST_PROTOCOL))


CASES = [
    ("sort_float", b_sort_float),
    ("sort_key", b_sort_key),
    ("textfile", b_textfile),
    ("base64", b_base64),
    ("zlib", b_zlib),
    ("concat", b_concat),
    ("regex", b_regex),
    ("pickle", b_pickle),
]


def parse_args():
    repeats = 5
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
    for name, case in CASES:
        if only is not None and name not in only:
            continue
        case()  # warm up and validate
        best = None
        for _ in range(repeats):
            start = time.perf_counter()
            case()
            elapsed = time.perf_counter() - start
            if best is None or elapsed < best:
                best = elapsed
        print("%s %.2f ms" % (name, best * 1000.0))


if __name__ == "__main__":
    main()

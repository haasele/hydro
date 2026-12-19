"""P46 micros: generators, tuples, codecs, hashing and lru_cache.

One micro per measured item. Run under ``taskset -c 2`` against CPython 3.14.9
(``uv run --python 3.14.9 python -I benchmarks/hydro/gen_tuple_codec.py``) or
a release Hydro AOT binary. Each case reports the best of 5 internal runs.
"""

import functools
import hashlib
import time


def best_ns(case, n, repeats=5, warmup=1000):
    if n > warmup:
        case(warmup)
    best = None
    for _ in range(repeats):
        start = time.perf_counter_ns()
        result = case(n)
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    return best, result


def best_ms(case, n, repeats=5):
    best = None
    for _ in range(repeats):
        start = time.perf_counter_ns()
        result = case(n)
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    return best, result


# --- generators -----------------------------------------------------------


def counter(n):
    i = 0
    while i < n:
        yield i
        i += 1


def gen_resume(n):
    g = counter(n)
    total = 0
    while True:
        try:
            total += next(g)
        except StopIteration:
            break
    return total


def pipeline_source(n):
    i = 0
    while i < n:
        yield i
        i += 1


def pipeline_stage1(src):
    for x in src:
        yield x * 2


def pipeline_stage2(src):
    for x in src:
        if x % 3:
            yield x + 1


def gen_pipeline(n):
    total = 0
    for x in pipeline_stage2(pipeline_stage1(pipeline_source(n))):
        total += x
    return total


# --- tuples ---------------------------------------------------------------


def pair(a, b):
    return a, b


def tuple_pack_unpack(n):
    total = 0
    a = 0
    b = 1
    for i in range(n):
        x, y = pair(a, b)
        a, b = b, a + 1
        total += x
    return total


def tuple_swap(n):
    a = 0
    b = 1
    for _ in range(n):
        a, b = b, (a + b) % 1000003
    return a


# --- unicode codecs -------------------------------------------------------


_CODEC_TEXT = (
    "The quick brown fox jumps over the lazy dog. "
    "Grüße aus Köln: 日本語テキストと Ελληνικά και русский текст. "
    "Emoji: 😀🚀✨ repeated payload for codec throughput.\n"
) * 24
_CODEC_BYTES = _CODEC_TEXT.encode("utf-8")


def utf8_encode(n):
    total = 0
    for _ in range(n):
        payload = _CODEC_TEXT.encode("utf-8")
        total += len(payload)
    return total


def utf8_decode(n):
    total = 0
    for _ in range(n):
        text = _CODEC_BYTES.decode("utf-8")
        total += len(text)
    return total


# --- hashing --------------------------------------------------------------


_SHA_DATA = b"hydro-sha256-benchmark-payload-" * 32
_SHA_DATA = _SHA_DATA * ((1 << 20) // len(_SHA_DATA))


def sha256_1m_x8(n):
    total = 0
    for _ in range(n):
        total += len(hashlib.sha256(_SHA_DATA).digest())
    return total


# --- slicing --------------------------------------------------------------


_SLICE_TEXT = "abcdefghij" * 64


def slice_str(n):
    s = _SLICE_TEXT
    total = 0
    for i in range(n):
        total += len(s[3:400:2])
    return total


# --- lru_cache + recursion ------------------------------------------------


@functools.lru_cache(maxsize=None)
def fib(n):
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)


def lru_recursion(n):
    total = 0
    for i in range(n):
        total += fib(i % 60)
    return total


def main():
    best, result = best_ns(gen_resume, 300_000)
    print(f"generator_resume {best / 300_000:.1f} ns/resume ({result})")

    best_ms_val, result = best_ms(gen_pipeline, 300_000)
    print(f"generator_pipeline {best_ms_val / 1e6:.2f} ms ({result})")

    best, result = best_ns(tuple_pack_unpack, 300_000)
    print(f"tuple_pack_unpack {best / 300_000:.1f} ns/op ({result})")

    best, result = best_ns(tuple_swap, 300_000)
    print(f"tuple_swap {best / 300_000:.1f} ns/op ({result})")

    best, result = best_ns(utf8_encode, 2000)
    print(f"utf8_encode {best / 2000:.1f} ns/op ({len(_CODEC_BYTES) * 2000 / best:.2f} GB/s, {result})")

    best, result = best_ns(utf8_decode, 2000)
    print(f"utf8_decode {best / 2000:.1f} ns/op ({len(_CODEC_BYTES) * 2000 / best:.2f} GB/s, {result})")

    best_ms_val, result = best_ms(sha256_1m_x8, 8)
    print(f"sha256_1m_x8 {best_ms_val / 1e6:.2f} ms ({result})")

    best, result = best_ns(slice_str, 50_000)
    print(f"slice_str {best / 50_000:.1f} ns/op ({result})")

    best, result = best_ns(lru_recursion, 100_000)
    print(f"lru_recursion {best / 100_000:.1f} ns/call ({result})")


if __name__ == "__main__":
    main()

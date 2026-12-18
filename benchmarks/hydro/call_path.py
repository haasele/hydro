#!/usr/bin/env python3
"""Per-call overhead benchmark for the Python call path (P29).

Measures ns per operation for the hot call shapes covered by `tests/modules/
call_fast.py` against CPython 3.14.9. Run under `taskset -c 2` against a
release build (Hydro AOT via `tea build`, or `tea infuse`).

Usage:
    python3 benchmarks/hydro/call_path.py            # CPython
    /tmp/call_path.bin                               # Hydro AOT
"""

import asyncio
import functools
import sys
import time


class A:
    def __init__(self):
        self.x = 1

    def m(self):
        return self.x

    def m2(self, a, b=2):
        return a + b

    def mk(self, a, b=2, *, c=3):
        return a + b + c

    @property
    def p(self):
        return self.x

    @p.setter
    def p(self, value):
        self.x = value

    @classmethod
    def cm(cls, value):
        return value

    @staticmethod
    def sm(value):
        return value


class B(A):
    def m(self):
        return super().m()


class C:
    def __call__(self, value):
        return value + 1


class P:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Empty:
    def __init__(self):
        pass


class N:
    def m(self):
        return 1

    @property
    def p(self):
        return 1


def f(x):
    return x + 1


def fk(a, b=2, *, c=3):
    return a + b + c


def fv(*args):
    return len(args)


def fib(k):
    if k < 2:
        return k
    return fib(k - 1) + fib(k - 2)


lam = lambda x: x + 1


def outer(k):
    return lambda x: x + k


closure = outer(1)


def gen():
    while True:
        yield 1


g = gen()
next(g)  # prime the generator so `send` resumes from its first suspension

g_next = gen()
next(g_next)


def partial_add(a, b):
    return a + b


partial_fn = functools.partial(partial_add, 1)


def case_function(n):
    t = 0
    for i in range(n):
        t += f(1)
    return t


def case_lambda(n):
    t = 0
    for i in range(n):
        t += lam(1)
    return t


def case_closure(n):
    t = 0
    for i in range(n):
        t += closure(1)
    return t


def case_method(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.m()
    return t


def case_method_args(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.m2(1, 2)
    return t


def case_method_defaults(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.m2(1)
    return t


def case_method_kw(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.mk(1, c=4)
    return t


def case_property(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.p
    return t


def case_property_set(n):
    a = A()
    for i in range(n):
        a.p = i
    return a.x


def case_classmethod(n):
    t = 0
    for i in range(n):
        t += A.cm(1)
    return t


def case_staticmethod(n):
    t = 0
    for i in range(n):
        t += A.sm(1)
    return t


def case_super(n):
    b = B()
    t = 0
    for i in range(n):
        t += b.m()
    return t


def case_callable_object(n):
    c = C()
    t = 0
    for i in range(n):
        t += c(1)
    return t


def case_partial(n):
    t = 0
    for i in range(n):
        t += partial_fn(2)
    return t


def case_construct(n):
    for i in range(n):
        P(1, 1)
    return n


def case_construct_empty(n):
    for i in range(n):
        Empty()
    return n


def case_attr_read(n):
    a = A()
    t = 0
    for i in range(n):
        t += a.x
    return t


def case_attr_write(n):
    a = A()
    for i in range(n):
        a.x = i
    return a.x


def case_method_noop(n):
    a = N()
    t = 0
    for i in range(n):
        t += a.m()
    return t


def case_property_noop(n):
    a = N()
    t = 0
    for i in range(n):
        t += a.p
    return t


def case_generator_send(n):
    t = 0
    for i in range(n):
        t += g.send(1)
    return t


def case_generator_next(n):
    t = 0
    for i in range(n):
        t += next(g_next)
    return t


def case_function_kw(n):
    t = 0
    for i in range(n):
        t += fk(1, c=4)
    return t


def case_function_varargs(n):
    t = 0
    for i in range(n):
        t += fv(1, 2)
    return t


def case_bound_method(n):
    a = A()
    m = a.m
    t = 0
    for i in range(n):
        t += m()
    return t


def case_builtin_len(n):
    lst = [1, 2, 3, 4]
    t = 0
    for i in range(n):
        t += len(lst)
    return t


def case_builtin_abs(n):
    t = 0
    for i in range(n):
        t += abs(i)
    return t


def case_builtin_isinstance(n):
    t = 0
    for i in range(n):
        if isinstance(i, int):
            t += 1
    return t


async def _sleep0_worker(count):
    for _ in range(count):
        await asyncio.sleep(0)


async def _sleep0_batch(per, tasks):
    await asyncio.gather(*[_sleep0_worker(per) for _ in range(tasks)])


def case_asyncio_sleep0(n):
    tasks = 4
    per = max(1, n // tasks)
    start = time.perf_counter_ns()
    asyncio.run(_sleep0_batch(per, tasks))
    return time.perf_counter_ns() - start


CASES = [
    ("function", case_function, 2_000_000),
    ("lambda", case_lambda, 2_000_000),
    ("closure", case_closure, 2_000_000),
    ("method", case_method, 1_000_000),
    ("method_args", case_method_args, 1_000_000),
    ("method_defaults", case_method_defaults, 1_000_000),
    ("method_kw", case_method_kw, 1_000_000),
    ("property", case_property, 1_000_000),
    ("property_set", case_property_set, 1_000_000),
    ("classmethod", case_classmethod, 1_000_000),
    ("staticmethod", case_staticmethod, 1_000_000),
    ("super", case_super, 1_000_000),
    ("callable_object", case_callable_object, 1_000_000),
    ("partial", case_partial, 1_000_000),
    ("construct", case_construct, 500_000),
    ("generator_send", case_generator_send, 1_000_000),
    ("generator_next", case_generator_next, 1_000_000),
    ("function_kw", case_function_kw, 2_000_000),
    ("function_varargs", case_function_varargs, 2_000_000),
    ("bound_method", case_bound_method, 1_000_000),
    ("builtin_len", case_builtin_len, 2_000_000),
    ("builtin_abs", case_builtin_abs, 2_000_000),
    ("builtin_isinstance", case_builtin_isinstance, 2_000_000),
]

EXTRA_CASES = [
    ("construct_empty", case_construct_empty, 1_000_000),
    ("attr_read", case_attr_read, 2_000_000),
    ("attr_write", case_attr_write, 2_000_000),
    ("method_noop", case_method_noop, 1_000_000),
    ("property_noop", case_property_noop, 1_000_000),
]


def best_ns(case, n):
    case(n)  # warm up
    best = None
    for _ in range(3):
        start = time.perf_counter_ns()
        case(n)
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    return best / n


def best_fib27_ms():
    result = fib(27)  # warm up
    assert result == 196418
    best = None
    for _ in range(3):
        start = time.perf_counter_ns()
        result = fib(27)
        elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000.0
        assert result == 196418
        if best is None or elapsed_ms < best:
            best = elapsed_ms
    return best


def main():
    for name, case, n in CASES:
        print(f"{name} {best_ns(case, n):.1f}")
    if "--extra" in sys.argv:
        for name, case, n in EXTRA_CASES:
            print(f"{name} {best_ns(case, n):.1f}")
    # Asyncio: the case already returns elapsed ns for one batch.
    case_asyncio_sleep0(40_000)
    best = None
    for _ in range(3):
        elapsed = case_asyncio_sleep0(40_000)
        if best is None or elapsed < best:
            best = elapsed
    print(f"asyncio_sleep0 {best / 40_000:.1f}")
    print(f"fib27 {best_fib27_ms():.1f}")


if __name__ == "__main__":
    main()

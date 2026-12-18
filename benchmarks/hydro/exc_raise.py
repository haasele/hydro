"""Exception raise/catch micro-benchmarks (P27).

Run under Tea JIT (``tea infuse``), Tea AOT (``tea build``) or CPython.
Each line prints ``<variant> <ns/op>``. The first variant is the pybench
"Exceptions: raise / catch" program.
"""

import time


def main_raise_catch(n):
    c = 0
    for i in range(n):
        try:
            raise ValueError("x")
        except ValueError:
            c += 1
    return c


def raise_class(n):
    c = 0
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            c += 1
    return c


def raise_reraise(n):
    c = 0
    for i in range(n):
        try:
            raise ValueError("x")
        except ValueError as e:
            try:
                raise e
            except ValueError:
                c += 1
    return c


def nested_finally(n):
    c = 0
    for i in range(n):
        try:
            try:
                raise ValueError("x")
            finally:
                pass
        except ValueError:
            c += 1
    return c


def except_tuple(n):
    c = 0
    for i in range(n):
        try:
            raise TypeError("x")
        except (ValueError, TypeError):
            c += 1
    return c


def except_as_unused(n):
    c = 0
    for i in range(n):
        try:
            raise ValueError("x")
        except Exception as e:
            c += 1
    return c


def except_as_used(n):
    c = 0
    for i in range(n):
        try:
            raise ValueError("x")
        except Exception as e:
            c += e.args[0] == "x"
    return c


def raise_deep1(n):
    c = 0
    for i in range(n):
        try:
            level1()
        except ValueError:
            c += 1
    return c


def level1():
    raise ValueError("x")


def raise_deep3(n):
    c = 0
    for i in range(n):
        try:
            depth1()
        except ValueError:
            c += 1
    return c


def depth1():
    depth2()


def depth2():
    depth3()


def depth3():
    raise ValueError("x")


def stop_iteration(n):
    c = 0
    it = iter(())
    for i in range(n):
        try:
            next(it)
        except StopIteration:
            c += 1
    return c


def key_error(n):
    c = 0
    d = {}
    for i in range(n):
        try:
            d["missing"]
        except KeyError:
            c += 1
    return c


def no_exception(n):
    c = 0
    for i in range(n):
        try:
            c += 1
        except ValueError:
            c -= 1
    return c


CASES = [
    ("raise_catch", main_raise_catch, 1000000),
    ("raise_class", raise_class, 200000),
    ("raise_reraise", raise_reraise, 200000),
    ("nested_finally", nested_finally, 200000),
    ("except_tuple", except_tuple, 200000),
    ("except_as_unused", except_as_unused, 200000),
    ("except_as_used", except_as_used, 200000),
    ("raise_deep1", raise_deep1, 200000),
    ("raise_deep3", raise_deep3, 200000),
    ("stop_iteration", stop_iteration, 200000),
    ("key_error", key_error, 200000),
    ("no_exception", no_exception, 200000),
]


def measure(name, fn, n):
    fn(1000)
    t = time.perf_counter()
    fn(n)
    elapsed = time.perf_counter() - t
    print(name, round(elapsed / n * 1e9), "ns/op")


for case_name, case_fn, case_n in CASES:
    measure(case_name, case_fn, case_n)

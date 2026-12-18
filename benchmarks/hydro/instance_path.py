import copy
import pickle
import time


class E:
    def __init__(self):
        pass


class A:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class A6:
    def __init__(self):
        self.a = 1
        self.b = 2
        self.c = 3
        self.d = 4
        self.e = 5
        self.f = 6


class S2:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class S6:
    __slots__ = ("a", "b", "c", "d", "e", "f")

    def __init__(self):
        self.a = 1
        self.b = 2
        self.c = 3
        self.d = 4
        self.e = 5
        self.f = 6


class Base:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Sub(Base):
    def __init__(self, a, b):
        super().__init__(a, b)
        self.c = a + b


def make_dc():
    try:
        from dataclasses import dataclass

        @dataclass
        class D:
            x: int
            y: int
            z: int

        return D
    except Exception:
        return None


DC = make_dc()


def c_empty(n):
    for _ in range(n):
        E()
    return n


def c_two(n):
    for i in range(n):
        A(i, i)
    return n


def c_six(n):
    for _ in range(n):
        A6()
    return n


def c_slots2(n):
    for i in range(n):
        S2(i, i)
    return n


def c_slots6(n):
    for _ in range(n):
        S6()
    return n


def c_subclass(n):
    for i in range(n):
        Sub(i, i)
    return n


def c_dataclass(n):
    if DC is None:
        return n
    for i in range(n):
        DC(i, i, i)
    return n


def attr_read(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        total += a.a
    return total


def attr_write(n):
    a = A(1, 2)
    for i in range(n):
        a.a = i
    return a.a


def attr_del_set(n):
    a = A(1, 2)
    for i in range(n):
        del a.a
        a.a = i
    return a.a


def hasattr_loop(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        if hasattr(a, "a"):
            total += 1
    return total


def dict_access(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        total += len(a.__dict__)
    return total


def dict_materialize(n):
    total = 0
    for i in range(n):
        a = A(i, i)
        total += len(a.__dict__)
    return total


def vars_loop(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        total += len(vars(a))
    return total


def copy_loop(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        total += copy.copy(a).a
    return total


def pickle_loop(n):
    a = A(1, 2)
    total = 0
    for _ in range(n):
        total += pickle.loads(pickle.dumps(a)).a
    return total


CASES = [
    ("construct_empty", c_empty, 1_000_000),
    ("construct_two", c_two, 500_000),
    ("construct_six", c_six, 300_000),
    ("construct_slots2", c_slots2, 500_000),
    ("construct_slots6", c_slots6, 300_000),
    ("construct_subclass", c_subclass, 300_000),
    ("construct_dataclass", c_dataclass, 300_000),
    ("attr_read", attr_read, 2_000_000),
    ("attr_write", attr_write, 2_000_000),
    ("attr_del_set", attr_del_set, 500_000),
    ("hasattr", hasattr_loop, 1_000_000),
    ("dict_access", dict_access, 1_000_000),
    ("dict_materialize", dict_materialize, 200_000),
    ("vars", vars_loop, 500_000),
    ("copy", copy_loop, 300_000),
    ("pickle_roundtrip", pickle_loop, 20_000),
]


def best_ns(case, n):
    case(min(n, 10_000))  # warm up
    best = None
    for _ in range(3):
        start = time.perf_counter_ns()
        case(n)
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    return best / n


def main():
    for name, case, n in CASES:
        print(f"{name} {best_ns(case, n):.1f}")


if __name__ == "__main__":
    main()

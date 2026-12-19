import io
import os
import tempfile
import time


def b_memio():
    b = io.BytesIO()
    for i in range(150_000):
        b.write(b"abcd")
    b.seek(0)
    while b.read(16):
        pass
    s = io.StringIO()
    for i in range(50_000):
        s.write("xy")


def list_append(n):
    l = []
    for i in range(n):
        l.append(i)
    return len(l)


def dict_get(n):
    d = {0: 10, 1: 11, 2: 12, 3: 13}
    total = 0
    for i in range(n):
        total += d.get(i & 3)
    return total


def str_upper(n):
    s = "abcd"
    total = 0
    for _ in range(n):
        total += len(s.upper())
    return total


def bytes_literal(n):
    total = 0
    for _ in range(n):
        total += len(b"abcd")
    return total


def bytes_io_write(n):
    b = io.BytesIO()
    for _ in range(n):
        b.write(b"abcd")
    return b.tell()


def bytes_io_read(n):
    b = io.BytesIO(b"abcdefgh" * 256)
    total = 0
    for _ in range(n):
        total += len(b.read(16))
    return total


def bytearray_extend(n):
    ba = bytearray()
    for _ in range(n):
        ba.extend(b"abcd")
    return len(ba)


def file_write(n):
    fd, path = tempfile.mkstemp(prefix="hydro-bench-")
    os.close(fd)
    try:
        f = open(path, "w")
        for _ in range(n):
            f.write("hello world\n")
        f.close()
    finally:
        os.unlink(path)
    return n


CASES = [
    ("list_append", list_append, 300_000),
    ("dict_get", dict_get, 300_000),
    ("str_upper", str_upper, 300_000),
    ("bytes_literal", bytes_literal, 300_000),
    ("bytes_io_write", bytes_io_write, 150_000),
    ("bytes_io_read", bytes_io_read, 150_000),
    ("bytearray_extend", bytearray_extend, 150_000),
    ("file_write", file_write, 50_000),
]


def best_ns(case, n):
    case(min(n, 10_000))
    best = None
    for _ in range(3):
        start = time.perf_counter_ns()
        case(n)
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    return best / n


def main():
    b_memio()
    best = None
    for _ in range(3):
        start = time.perf_counter_ns()
        b_memio()
        elapsed = time.perf_counter_ns() - start
        if best is None or elapsed < best:
            best = elapsed
    print(f"b_memio {best / 1_000_000:.2f} ms")
    for name, case, n in CASES:
        print(f"{name} {best_ns(case, n):.1f}")


if __name__ == "__main__":
    main()

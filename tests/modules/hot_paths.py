"""Fast paths of strings, sets, heaps, caches, exceptions and object layout.

Each section drives a shortcut together with the inputs that have to leave it,
so the output has to stay identical to CPython's.
"""

import asyncio
import concurrent.futures
import contextlib
import functools
import gc
import heapq
import math
import os
import pickle
import signal
import sys
import tempfile
import time
import weakref


def section(name):
    print("==", name)


def attempt(function, *args):
    try:
        return function(*args)
    except Exception as error:
        return f"{type(error).__name__}: {error}"


class Text(str):
    pass


def strings():
    section("strings")
    samples = ["", " ", "a", " a  b\tc\n", "\x1ca\x1db\x1ec\x1fd", "\u2003x\u3000y\x85z", "äß ÄΣ σς", "ŉ ǆ İ"]
    for text in samples:
        print(ascii(text.split()), ascii(text.strip()), ascii(text.lstrip()), ascii(text.rstrip()))
        print(ascii(text.split(None, 1)), ascii(text.rsplit(None, 1)), text.isspace())
        print(ascii(text.upper()), ascii(text.lower()), ascii(text.capitalize()))
    print("a,b,,c".split(","), "a,b,,c".split(",", 1), "a--b--".split("--"), "abc".split("abc"))
    print("aaa".replace("a", "bb"), "aaa".replace("a", "b", 2), "abc".replace("", "-"), "abc".replace("x", "y"))
    print("xxaxx".strip("x"), "xyayx".strip("xy"), "ääbä".strip("ä"), "xxa".lstrip("x"), "axx".rstrip("x"))
    print(type(Text(" a ").strip()).__name__, type(Text("a").upper()).__name__, Text("a b").split())
    # The names are looked up at run time: the compiler rejects such literals.
    for name, arguments in (
        ("split", ("",)),
        ("split", (1,)),
        ("strip", (1,)),
        ("upper", (1,)),
        ("split", (None, None)),
    ):
        print(attempt(getattr("a", name), *arguments))


def text_files():
    section("text files")
    data = b"one\r\ntwo\rthree\nfour" + "ä€😀".encode() * 3 + b"\r\n" + b"x" * 300 + b"\r"
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, "text")
        with open(path, "wb") as file:
            file.write(data)
        for newline in (None, "", "\n", "\r", "\r\n"):
            with open(path, encoding="utf-8", newline=newline) as file:
                print(repr(newline), [ascii(line) for line in file])
            with open(path, encoding="utf-8", newline=newline) as file:
                pieces = iter(lambda: file.read(5), "")
                print([len(piece) for piece in pieces])
        for bad in (b"ok\xff", b"a" * 70 + b"\xc0\x80"):
            print(attempt(bad.decode), ascii(bad.decode("utf-8", "replace")[-3:]))
    long = "ä" * 1000 + "b" * 1000 + "😀" * 300
    print(len(long), len(long.encode()), long.encode().decode() == long)


def sets():
    section("sets")
    print(sorted(set(range(5))), len(set(range(100000))), set(range(0)), set(range(3, -3, -2)) == {3, 1, -1})
    mixed = set([1, True, 1.0, 0, False, "1", b"1", 2**70, 2**70, -1, -2])
    print(len(mixed), 1 in mixed, 2.0**70 in mixed, "1" in mixed, -2 in mixed)
    print(len(set((1, 1, 2, 2))), len(set([1.5, 1.5, 2])), len(set([(1,), (1,), (2,)])))
    left, right = set(range(1000)), set(range(500, 1500))
    print(len(left & right), len(left | right), len(left - right), len(left ^ right), left - left)
    print(attempt(set, [1, [2]]))
    nan = float("nan")
    print(len(set([nan, nan])), len(set([nan, float("nan")])))


def heaps():
    section("heaps")
    heap = []
    for item in [3.5, -1.0, 2, 7.25, 0.0, -0.0, True, 2**60, 1e300, -5]:
        heapq.heappush(heap, item)
    print([heapq.heappop(heap) for _ in range(len(heap))])
    heap = [5.0, float("inf"), 1.0, float("-inf"), 2.5]
    heapq.heapify(heap)
    print(heapq.heappushpop(heap, 0.5), heapq.heapreplace(heap, 9.0), [heapq.heappop(heap) for _ in range(5)])
    heap = [float("nan"), 1.0, 2.0]
    heapq.heappush(heap, 0.5)
    print(heap)
    print(attempt(heapq.heappop, []), attempt(heapq.heappush, [1.0], "a"))
    original = heapq.heappush
    heapq.heappush = lambda heap, item: heap.append(("patched", item))
    heap = []
    heapq.heappush(heap, 1)
    heapq.heappush = original
    heapq.heappush(heap, ("a", 0))
    print(heap)


def native_calls():
    section("native calls")
    original = math.sqrt
    for replacement in (original, lambda value: -value, original):
        math.sqrt = replacement
        print([math.sqrt(value) for value in (4, 9)], math.floor(2.5))
    setattr(math, "extra", 5)
    print(getattr(math, "extra"), math.sqrt(16))
    delattr(math, "extra")
    print(hasattr(math, "extra"))


def caches():
    section("caches")
    for size in (None, 3, 100):
        calls = []

        @functools.lru_cache(maxsize=size)
        def double(value):
            calls.append(value)
            return value * 2

        total = sum(double(index % 200) for index in range(1000))
        print(size, total, len(calls), double.cache_info())
        double.cache_clear()
        print(double(1), double(1.0), double(True), double.cache_info())
    print(attempt(double, []))


class Problem(Exception):
    pass


class Loud(ValueError):
    def __str__(self):
        return "loud " + repr(self.args)


class Broken:
    def __str__(self):
        return "from object"

    def __repr__(self):
        return "<broken>"


def exceptions():
    section("exceptions")
    for error in (ValueError(), ValueError(1), ValueError("a", 2), KeyError("k"), Problem([1]), Loud(3), Loud(Broken())):
        try:
            raise error
        except Exception as caught:
            print(caught is error, str(caught), repr(caught), caught.args)
    values = [1]
    try:
        raise ValueError(values)
    except ValueError as caught:
        values.append(2)
        print(caught.args[0] is values, caught)
    for error in (OSError(2, "gone", "file"), SyntaxError("bad"), ExceptionGroup("g", [ValueError(1)]), StopIteration(4)):
        try:
            raise error
        except BaseException as caught:
            print(repr(caught), caught)
    with contextlib.suppress(ValueError):
        raise ValueError(object)
    first = ValueError(1)

    @contextlib.contextmanager
    def swap():
        try:
            yield
        except ValueError as error:
            raise ValueError(2) from error

    try:
        with swap():
            raise first
    except ValueError as caught:
        print(caught.args, caught.__cause__ is first)


def deep(level):
    return 0 if level == 0 else 1 + deep(level - 1)


def frames():
    section("frames")
    print(deep(10), deep(300), deep(10))

    def numbers(level):
        if level:
            yield level
            yield from numbers(level - 1)

    print(sum(numbers(60)), [sys._getframe().f_code.co_name for _ in range(2)])
    print(attempt(deep, 10**6).split(":")[0], deep(50))


class Wide:
    def __init__(self, count):
        for index in range(count):
            setattr(self, f"field{index}", index)


class Eight:
    def __init__(self):
        self.a, self.b, self.c, self.d = 1, 2, 3, 4
        self.e, self.f, self.g, self.h = 5, 6, 7, 8

    def total(self):
        return self.a + self.b + self.c + self.d + self.e + self.f + self.g + self.h


def attributes():
    section("attributes")
    for count in range(6, 11):
        item = Wide(count)
        del item.field1
        item.field3 = "x"
        item.field1 = "again"
        print(count, list(vars(item).items()))
    item = Eight()
    print(item.total(), list(vars(item)))
    del item.a, item.h
    item.h = 1
    item.a = 2
    print(item.total(), list(vars(item)), attempt(lambda: item.missing))
    item.ninth = 9
    vars(item)["b"] = 20
    print(item.total(), list(vars(item).items()))
    copy = pickle.loads(pickle.dumps(item))
    print(vars(copy) == vars(item), copy.total())


class First:
    def __del__(self):
        print("first gone")


class Second:
    pass


class Third(Second):
    def __del__(self):
        print("third gone")


def finalizers():
    section("finalizers")
    for _ in range(2):
        for kind in (Second, First, Second, Third):
            item = kind()
            item.self = item
            del item
            gc.collect()
    item = Second()
    item.self = item
    kept = weakref.ref(item, lambda reference: print("callback", reference() is None))
    del item
    gc.collect()
    print(kept())
    # A reference that is garbage itself still reaches the callback, with its hash.
    names, item = {}, Outer()
    reference = weakref.ref(item, lambda reference: print("forgotten", names.pop(reference, None)))
    names[reference] = "name"
    names.clear()
    del item, reference
    gc.collect()
    Second.__del__ = lambda self: print("second gone")
    item = Second()
    del item
    gc.collect()
    del Second.__del__


def square(value):
    return value * value


class Outer:
    class Inner:
        def method(self):
            def local():
                pass

            return local


def names():
    section("names")

    print(Outer.Inner.method.__qualname__, Outer.Inner().method().__qualname__, square.__qualname__)
    print(pickle.loads(pickle.dumps(square)) is square)
    square.__qualname__ = "renamed"
    square.__qualname__ = "square"
    print(pickle.loads(pickle.dumps(square))(4))


async def tasks():
    section("tasks")
    loop = asyncio.get_running_loop()
    reports = []
    loop.set_exception_handler(lambda loop, context: reports.append(context["message"]))

    async def fail():
        raise ValueError("lost")

    async def wait():
        await asyncio.sleep(60)

    async def fine(value):
        return value

    print(await asyncio.gather(*(fine(index) for index in range(5))))
    task = asyncio.create_task(fail())
    await asyncio.sleep(0)
    del task
    gc.collect()
    print(reports)
    handled = asyncio.create_task(fail())
    print(repr((await asyncio.gather(handled, return_exceptions=True))[0]))
    del handled
    future = loop.create_future()
    future.set_exception(KeyError("future"))
    del future
    gc.collect()
    print(reports)
    waiting = asyncio.create_task(wait())
    await asyncio.sleep(0)
    waiting.cancel()
    print(repr((await asyncio.gather(waiting, return_exceptions=True))[0]), len(reports))
    queue = asyncio.Queue(maxsize=2)

    async def produce():
        for index in range(6):
            await queue.put(index)

    print(len(asyncio.all_tasks()))
    producer = asyncio.create_task(produce())
    print([await queue.get() for _ in range(6)], queue.empty(), queue.qsize())
    await producer


def blocks():
    section("blocks")
    big = bytes(range(256)) * 4096
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, "blocks")
        for buffering in (-1, 0, 512):
            with open(path, "wb", buffering=buffering) as file:
                print(file.write(b"head"), file.write(big), file.write(b"mid"), file.tell())
                print(file.write(memoryview(big)[:9000]), file.write(b"tail"), file.tell())
                file.seek(2)
                file.write(b"AD")
            with open(path, "rb", buffering=buffering) as file:
                parts = [file.read(4), file.read(len(big)), file.read(3), file.tell()]
                print(parts[0], parts[1] == big, parts[2], parts[3])
                print(file.read(9000) == big[:9000], file.read(1 << 25), file.read(10), file.tell())
                file.seek(-20000, 2)
                rest = file.read(1 << 20)
                print(len(rest), rest[-4:], file.read(5))
        with open(path, "r+b") as file:
            first = file.read(3)
            file.write(big)
            print(first, file.tell(), file.read(3) == big[:0] + b"mid"[2:] + big[:2], file.seek(0), file.read(5))
        with open(path, "ab") as file:
            file.write(b"-")
            file.write(big)
        print(os.path.getsize(path))
        with open(path, "w") as file:
            print(file.write("ä" * 100000), file.write("end"))
        with open(path) as file:
            print(len(file.read(70000)), len(file.read(1 << 20)), repr(file.read(1)))


def signals():
    section("signals")
    reader, writer = os.pipe()
    print(attempt(signal.set_wakeup_fd, -5), attempt(signal.set_wakeup_fd, 10**6))
    print(attempt(signal.set_wakeup_fd, writer).split("fd ")[0])
    os.set_blocking(writer, False)
    print(signal.set_wakeup_fd(writer), signal.signal(signal.SIGUSR1, lambda number, frame: None) is signal.SIG_DFL)
    os.kill(os.getpid(), signal.SIGUSR1)
    print(os.read(reader, 10) == bytes([signal.SIGUSR1]), signal.set_wakeup_fd(-1) == writer)
    signal.signal(signal.SIGUSR1, signal.SIG_DFL)


def started(_):
    return time.monotonic()


def processes():
    section("processes")
    sys.stdout.flush()
    # asyncio's fork hook must not complain in the child.
    reader, writer = os.pipe()
    stderr = os.dup(2)
    os.dup2(writer, 2)
    child = os.fork()
    if child == 0:
        os._exit(7)
    os.dup2(stderr, 2)
    os.close(writer)
    print(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), os.read(reader, 1000))
    with concurrent.futures.ProcessPoolExecutor(2) as pool:
        print(list(pool.map(square, range(6))))
        before = time.monotonic()
        inside = pool.submit(started, 0).result()
        print(before <= inside <= time.monotonic())


def main():
    strings()
    text_files()
    sets()
    heaps()
    native_calls()
    caches()
    exceptions()
    frames()
    attributes()
    finalizers()
    names()
    asyncio.run(tasks())
    blocks()
    signals()
    processes()


if __name__ == "__main__":
    main()

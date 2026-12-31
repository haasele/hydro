"""Activations on the native stack: everything that can look at them."""
import asyncio
import gc
import sys
import threading
import traceback


def lines(tb):
    return [(f.name, f.lineno) for f in traceback.extract_tb(tb)]


# --- live frames -----------------------------------------------------------
def leaf():
    frame = sys._getframe()
    global leaf_line
    first = leaf_line = frame.f_lineno
    second = frame.f_lineno
    return second - first, frame


def middle(tag):
    value = [tag]
    delta, frame = leaf()
    caller = frame.f_back
    return delta, caller.f_code.co_name, sorted(caller.f_locals)[:3], frame, value


delta, name, names, kept, _ = middle("x")
print("live", delta, name, names)
print("after return", kept.f_code.co_name, kept.f_lineno - leaf_line)
print("parent kept", kept.f_back.f_code.co_name, kept.f_back.f_locals["tag"])


# --- recursion limit -------------------------------------------------------
def down(n):
    if n == 0:
        return 0
    return 1 + down(n - 1)


class Node:
    def __init__(self):
        self.calls = 0

    def walk(self, n):
        self.calls += 1
        if n == 0:
            return 0
        return 1 + self.walk(n - 1)

    @property
    def endless(self):
        return self.endless


print("depth", down(400), Node().walk(400))
for attempt in (lambda: down(10**6), lambda: Node().walk(10**6), lambda: Node().endless):
    try:
        attempt()
    except RecursionError as error:
        print("limit", str(error).startswith("maximum recursion depth exceeded"))
print("recovered", down(400), Node().walk(400))

old = sys.getrecursionlimit()
sys.setrecursionlimit(300)
try:
    down(400)
except RecursionError:
    print("lowered limit")
finally:
    sys.setrecursionlimit(old)
print("restored", down(400))

# A raised limit must end in RecursionError or a result, never in a crash.
sys.setrecursionlimit(10**6)
for attempt in (lambda: down(300_000), lambda: Node().walk(300_000)):
    try:
        attempt()
    except RecursionError:
        pass
    print("raised limit survived")
sys.setrecursionlimit(old)


# --- tracebacks ------------------------------------------------------------
def fail(kind):
    values = [1, 2, 3]
    if kind:
        raise ValueError(kind)
    return values


def through(kind):
    try:
        return fail(kind)
    finally:
        pass


try:
    through("boom")
except ValueError as error:
    found = lines(error.__traceback__)[1:]
    print("traceback", [(n, l - found[0][1]) for n, l in found])
    inner = error.__traceback__.tb_next.tb_next.tb_frame
    print("frame locals", inner.f_locals)


def generator():
    yield 1
    fail("in generator")


try:
    for item in generator():
        pass
except ValueError as error:
    print("generator traceback", [n for n, _ in lines(error.__traceback__)])


async def step(n):
    await asyncio.sleep(0)
    if n == 0:
        fail("in coroutine")
    await step(n - 1)


try:
    asyncio.run(step(3))
except ValueError as error:
    names = [n for n, _ in lines(error.__traceback__)]
    print("coroutine traceback", names.count("step"), names[-1])


# --- hooks installed and removed while functions run -----------------------
events = []


def tracer(frame, event, arg):
    if frame.f_code.co_name in ("traced", "helper"):
        events.append((frame.f_code.co_name, event, event != "call" and frame.f_lineno))
    return tracer


def helper(x):
    return x + 1


def traced():
    total = helper(1)
    total += helper(2)
    return total


def install_inside():
    sys.settrace(tracer)
    result = traced()
    sys.settrace(None)
    return result + traced()


print("trace", install_inside())
first = min(line for _, event, line in events if event != "call")
print([(name, event, event != "call" and line - first) for name, event, line in events])

profile = []


def profiler(frame, event, arg):
    if frame.f_code.co_name in ("traced", "helper", "walk"):
        profile.append((frame.f_code.co_name, event))


node = Node()
node.walk(1)
sys.setprofile(profiler)
traced()
node.walk(1)
sys.setprofile(None)
node.walk(1)
print("profile", profile)


# --- exec keeps the caller's location --------------------------------------
def runs_code():
    before = sys._getframe().f_lineno
    exec("a = 1\nb = 2\n\nc = 3\n")
    return sys._getframe().f_lineno - before


print("line after exec", runs_code())


# --- call sites that cache methods and properties --------------------------
class Shape:
    def __init__(self, side):
        self.side = side

    @property
    def area(self):
        return self.side * self.side

    def scaled(self, factor):
        return self.side * factor

    def make(self):
        def local():
            pass

        class Local:
            pass

        return local.__qualname__, Local.__name__


class Square(Shape):
    def scaled(self, factor):
        return super().scaled(factor) + 100

    def relay(self, factor):
        return self.scaled(factor)

    @property
    def area(self):
        return super().area + 1


def use(shape):
    return shape.area, shape.scaled(2)


print("many objects", [use(Shape(n)) for n in range(4)])
print("override", [use(kind(3)) for kind in (Shape, Square, Shape, Square)])
print("super below a direct call", [Square(n).relay(5) for n in range(3)])
print("names", [Shape(1).make() for _ in range(2)])


def scaled_again(self, factor):
    return "patched"


shape = Shape(2)
results = []
for turn in range(4):
    results.append(use(shape))
    if turn == 1:
        Shape.scaled = scaled_again
        Shape.area = property(lambda self: "new area")
    if turn == 2:
        shape.scaled = lambda factor: "own"
print("patched", results)


class Raises:
    @property
    def bad(self):
        raise AttributeError("from getter")

    def broken(self):
        raise KeyError("from method")


for _ in range(3):
    raised = []
    for action in (lambda r: r.bad, lambda r: r.broken()):
        try:
            action(Raises())
        except (AttributeError, KeyError) as error:
            raised.append((type(error).__name__, lines(error.__traceback__)[-1][0]))
    print("raises", raised)


class Attribute:
    def __init__(self):
        for index in range(20):
            setattr(self, f"field{index}", index)

    @property
    def total(self):
        return sum(getattr(self, f"field{index}") for index in range(20))

    def pick(self, index):
        return getattr(self, f"field{index}")


print("large objects", [(a.total, a.pick(7)) for a in (Attribute(), Attribute())])


# --- collections while frames are suspended or running elsewhere -----------
def holder(n):
    data = [str(n) * 3, {"n": n}]
    while True:
        got = yield data
        data = [got, *data[:3]]


holders = [holder(n) for n in range(50)]
for item in holders:
    next(item)
stop = threading.Event()
problems = []


def churn():
    turn = 0
    while not stop.is_set():
        for item in own:
            item.send([turn])
        keep = [[index, str(index)] for index in range(200)]
        if keep[199][1] != "199":
            problems.append(turn)
        turn += 1


own = [holder(n) for n in range(50)]
for item in own:
    next(item)
thread = threading.Thread(target=churn)
thread.start()
for turn in range(40):
    gc.collect()
    for item in holders:
        item.send([turn])
stop.set()
thread.join()
print("collected", problems, [item.send(None)[1:3] for item in holders[:2]])

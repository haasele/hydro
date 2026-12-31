"""Objects go away once the program drops them, wherever it had put them."""

import gc, weakref


class M:
    pass


refs = []
for i in range(100):
    x = M()
    refs.append(weakref.ref(x))
gc.collect()
print("module loop", sum(r() is not None for r in refs) < 10)


def f():
    global y
    y = M()
    refs.append(weakref.ref(y))


refs.clear()
for i in range(100):
    f()
gc.collect()
print("global stmt", sum(r() is not None for r in refs) < 10)
refs.clear()


class C:
    pass


for i in range(100):
    C.a = M()
    refs.append(weakref.ref(C.a))
gc.collect()
print("class attr", sum(r() is not None for r in refs) < 10)
refs.clear()
for i in range(100):
    globals()["zz"] = M()
    refs.append(weakref.ref(globals()["zz"]))
gc.collect()
print("globals()", sum(r() is not None for r in refs) < 10)
refs.clear()
import math

for i in range(100):
    math.foo = M()
    refs.append(weakref.ref(getattr(math, "foo")))
gc.collect()
print("module attr", sum(r() is not None for r in refs) < 10)
refs.clear()
for i in range(100):
    y = M()
    refs.append(weakref.ref(y))
    del y
gc.collect()
print("del", sum(r() is not None for r in refs) < 10)
refs.clear()


def g():
    pass


for i in range(100):
    g.a = M()
    refs.append(weakref.ref(g.a))
gc.collect()
print("func attr", sum(r() is not None for r in refs) < 10)
refs.clear()
for i in range(100):

    def h(a=M()):
        return a

    h.q = M()
    refs.append(weakref.ref(h.q))
    refs.append(weakref.ref(h()))
gc.collect()
print("func", sum(r() is not None for r in refs) < 10)
refs.clear()
import contextvars

cv = contextvars.ContextVar("cv")
for i in range(100):
    t = M()
    cv.set(t)
    refs.append(weakref.ref(t))
gc.collect()
print("ctxvar", sum(r() is not None for r in refs) < 10)
refs.clear()
for i in range(100):

    class K:
        pass

    K().x = 1
    refs.append(weakref.ref(K))
gc.collect()
print("class", sum(r() is not None for r in refs) < 5)


import gc, weakref, asyncio


class M:
    pass


refs = []


def cnt():
    n = sum(r() is not None for r in refs)
    gc.collect()
    m = sum(r() is not None for r in refs)
    refs.clear()
    return n, m


def mk():
    m = M()
    refs.append(weakref.ref(m))
    return m


def a():
    for i in range(100):

        def h(a=mk()):
            return a


def b():
    for i in range(100):

        def h(a=mk()):
            return a

        h()


def c():
    for i in range(100):
        h = lambda a=mk(): a
        h()


def d():
    for i in range(100):

        def h(*, a=mk()):
            return a

        h()


def e():
    for i in range(100):

        def h(a=mk()):
            return a

        refs.append(weakref.ref(h))


for f in (a, b, c, d, e):
    f()
    print(f.__name__, cnt()[1] < 10)
for i in range(100):

    def h(a=mk()):
        return a


print("module", cnt()[1] < 10)
for i in range(100):

    def h2(a=mk()):
        return a

    h2()
print("module called", cnt()[1] < 10)


import asyncio, gc, weakref


class P:
    pass


async def work(p):
    await asyncio.sleep(0)
    return p


async def failing(p):
    await asyncio.sleep(0)
    raise ValueError(p)


async def run(kind):
    refs = []
    for _ in range(100):
        p = P()
        refs.append(weakref.ref(p))
        try:
            await kind(p)
        except ValueError:
            pass
    del p
    await asyncio.sleep(0)
    gc.collect()
    print(kind.__name__, sum(r() is not None for r in refs) < 10, end=" ")
    await asyncio.sleep(0.01)
    gc.collect()
    print(sum(r() is not None for r in refs) < 10)


async def direct(p):
    await work(p)


async def direct_fail(p):
    await failing(p)


async def task(p):
    await asyncio.create_task(work(p))


async def task_fail(p):
    await asyncio.create_task(failing(p))


async def gather(p):
    await asyncio.gather(work(p), work(p))


async def gather_exc(p):
    await asyncio.gather(work(p), failing(p), return_exceptions=True)


async def gather_fail(p):
    await asyncio.gather(work(p), failing(p))


async def wait_for(p):
    await asyncio.wait_for(work(p), 5)


async def wait(p):
    await asyncio.wait([asyncio.create_task(work(p))])


async def timeout(p):
    try:
        await asyncio.wait_for(asyncio.sleep(1, p), 0)
    except TimeoutError:
        pass


async def group(p):
    async with asyncio.TaskGroup() as g:
        g.create_task(work(p))


async def main():
    for k in (
        direct,
        direct_fail,
        task,
        task_fail,
        gather,
        gather_exc,
        gather_fail,
        wait_for,
        wait,
        timeout,
        group,
    ):
        await run(k)


asyncio.run(main())

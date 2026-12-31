"""Hooks of `sys.set_asyncgen_hooks`, and what asyncio does with them."""

import asyncio, sys, gc


def show(*a):
    print(*a)


async def numbers(log):
    try:
        for i in range(5):
            yield i
    finally:
        log.append("closed")


async def slow(log):
    try:
        yield 1
    finally:
        await asyncio.sleep(0)
        log.append("slow closed")


class Loop:
    pass


first = []
final = []
print(sys.get_asyncgen_hooks())
sys.set_asyncgen_hooks(
    firstiter=lambda g: first.append(g.__name__),
    finalizer=lambda g: final.append(g.__name__),
)


def drive(coro):
    try:
        coro.send(None)
    except StopIteration as e:
        return e.value


log = []
g = numbers(log)
print(first)
drive(g.__anext__())
print(first)
drive(g.asend(None))
print(first)
sys.set_asyncgen_hooks(None, None)
del g
gc.collect()
print(final, log)
g = numbers(log)
drive(g.__anext__())
del g
gc.collect()
print(final, log)
kept = []


async def main():
    log = []
    a = numbers(log)
    await anext(a)
    b = slow(log)
    await anext(b)
    kept.extend((a, b))
    kept.append(log)


asyncio.run(main())
print(kept[2])


async def main():
    log = []

    async def use():
        async for x in slow(log):
            break

    await use()
    gc.collect()
    await asyncio.sleep(0.01)
    print(log)
    hooks = sys.get_asyncgen_hooks()
    print(hooks.firstiter is not None, hooks.finalizer is not None)


asyncio.run(main())
print(sys.get_asyncgen_hooks())


async def bad():
    try:
        yield 1
    finally:
        raise ValueError("in close")


async def main():
    asyncio.get_running_loop().set_exception_handler(
        lambda l, c: print(c["message"].split("<")[0], repr(c["exception"]))
    )
    b = bad()
    await anext(b)
    kept.append(b)


asyncio.run(main())

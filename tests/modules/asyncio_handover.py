"""Cancellation that meets a hand-over; every wait must end."""

import asyncio, gc, weakref


async def usable(name, make):
    try:
        result = await asyncio.wait_for(make(), 0.5)
        print(name, "ok", result)
    except TimeoutError:
        print(name, "STUCK")


async def lock_case(waiter):
    lock = asyncio.Lock()
    await lock.acquire()
    task = asyncio.create_task(waiter(lock))
    await asyncio.sleep(0)
    lock.release()
    locked = lock.locked()
    task.cancel()
    await asyncio.wait([task])
    print("handed", locked, task.cancelled(), lock.locked())
    await usable("lock", lock.acquire)


async def by_with(lock):
    async with lock:
        return 1


async def by_acquire(lock):
    await lock.acquire()
    lock.release()


async def second_waiter():
    lock = asyncio.Lock()
    await lock.acquire()
    order = []

    async def user(n):
        async with lock:
            order.append(n)

    tasks = [asyncio.create_task(user(n)) for n in range(4)]
    await asyncio.sleep(0)
    lock.release()
    tasks[0].cancel()
    tasks[2].cancel()
    await asyncio.wait(tasks, timeout=0.5)
    print("next in line", order, lock.locked(), [t.cancelled() for t in tasks])


async def barging():
    lock = asyncio.Lock()
    order = []

    async def user(n):
        for _ in range(2):
            async with lock:
                order.append(n)

    await asyncio.gather(*(user(n) for n in "abc"))
    print("order", "".join(order))


async def leftovers():
    event = asyncio.Event()
    lock = asyncio.Lock()
    await lock.acquire()
    for _ in range(50):
        for make in (event.wait, lock.acquire):
            try:
                await asyncio.wait_for(make(), 0)
            except TimeoutError:
                pass
            task = asyncio.create_task(make())
            await asyncio.sleep(0)
            task.cancel()
            await asyncio.wait([task])
    print("leftovers", repr(event).split("[")[1], repr(lock).split("[")[1])
    coro = lock.acquire()
    coro.close()
    coro = event.wait()
    coro.close()
    lock.release()
    coro = lock.acquire()
    coro.close()
    print("closed", lock.locked(), asyncio.iscoroutine(coro))


async def others():
    semaphore = asyncio.Semaphore(1)
    await semaphore.acquire()
    task = asyncio.create_task(semaphore.acquire())
    await asyncio.sleep(0)
    semaphore.release()
    task.cancel()
    await asyncio.wait([task])
    await usable("semaphore", semaphore.acquire)
    queue = asyncio.Queue()
    getters = [asyncio.create_task(queue.get()) for _ in range(2)]
    await asyncio.sleep(0)
    queue.put_nowait("item")
    getters[0].cancel()
    await asyncio.wait(getters, timeout=0.5)
    print(
        "queue", [t.done() for t in getters], getters[1].done() and getters[1].result()
    )
    condition = asyncio.Condition()

    async def wait():
        async with condition:
            await condition.wait()
            return "woken"

    tasks = [asyncio.create_task(wait()) for _ in range(2)]
    await asyncio.sleep(0)
    async with condition:
        condition.notify()
    tasks[0].cancel()
    async with condition:
        condition.notify()
    done, pending = await asyncio.wait(tasks, timeout=0.5)
    print("condition", len(done), len(pending), condition.locked())
    for t in pending:
        t.cancel()
    try:
        async with asyncio.timeout(0.001):
            async with condition:
                await condition.wait()
    except TimeoutError:
        print("condition timeout", condition.locked())


class Payload:
    pass


async def collected():
    refs = []

    async def work(payload):
        await asyncio.sleep(0)
        return payload

    async def failing(payload):
        await asyncio.sleep(0)
        raise ValueError(payload)

    for _ in range(100):
        payload = Payload()
        refs.append(weakref.ref(payload))
        await asyncio.create_task(work(payload))
        payload = Payload()
        refs.append(weakref.ref(payload))
        await asyncio.gather(work(payload), failing(payload), return_exceptions=True)
        payload = Payload()
        refs.append(weakref.ref(payload))
        await asyncio.wait_for(work(payload), 5)
    del payload
    await asyncio.sleep(0)
    gc.collect()
    print("collected", sum(r() is not None for r in refs) < 20)


async def main():
    await lock_case(by_with)
    await lock_case(by_acquire)
    for case in (second_waiter, barging, leftovers, others, collected):
        await case()


asyncio.run(main())


async def two_loops():
    await lock_of_other.acquire()


lock_of_other = asyncio.Lock()


async def hold():
    await lock_of_other.acquire()
    task = asyncio.create_task(lock_of_other.acquire())
    await asyncio.sleep(0)
    task.cancel()


asyncio.run(hold())
try:
    asyncio.run(asyncio.wait_for(two_loops(), 0.2))
except (RuntimeError, TimeoutError) as error:
    print(type(error).__name__, str(error).split(">")[-1])

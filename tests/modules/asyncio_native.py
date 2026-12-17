import asyncio
import _asyncio

print("surface", sorted(name for name in dir(_asyncio) if not name.startswith("__")))


async def value(x, delay=0):
    await asyncio.sleep(delay)
    return x


async def fail(msg, delay=0):
    await asyncio.sleep(delay)
    raise ValueError(msg)


async def main():
    loop = asyncio.get_running_loop()
    future = asyncio.Future()
    order = []
    future.add_done_callback(lambda fut: order.append("cb1"))
    future.add_done_callback(lambda fut: order.append("cb2"))
    loop.call_soon(lambda: order.append("scheduled"))
    future.set_result(7)
    order.append("after_set")
    await asyncio.sleep(0)
    print("callbacks", order)

    async def child():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            raise
        return "child"

    child_task = asyncio.create_task(child())
    await asyncio.sleep(0)
    print("cancel_return", child_task.cancel("bye"))
    try:
        await child_task
    except asyncio.CancelledError as exc:
        print("cancelled", exc.args)
    print("task_state", child_task.cancelled(), child_task.cancelling())

    task = asyncio.current_task()
    task.cancel("first")
    try:
        await asyncio.sleep(10)
    except asyncio.CancelledError:
        print("counts", task.cancelling(), task.uncancel(), task.cancelling(), task.uncancel())

    results = await asyncio.gather(value(1), fail("x"), value(3, 0.001), return_exceptions=True)
    print(
        "gather_exc",
        [type(result).__name__ if isinstance(result, BaseException) else result for result in results],
    )

    gathered = asyncio.gather(asyncio.sleep(10), value(2))
    await asyncio.sleep(0)
    print("gather_cancel", gathered.cancel())
    try:
        await gathered
    except asyncio.CancelledError:
        print("gather_cancelled", gathered.cancelled())

    async def slow():
        await asyncio.sleep(10)

    try:
        await asyncio.wait_for(slow(), 0.01)
    except TimeoutError:
        print("wait_for_timeout")
    try:
        await asyncio.wait_for(fail("boom"), 1)
    except ValueError as exc:
        print("wait_for_error", exc)
    print("wait_for_value", await asyncio.wait_for(value(5), 1))

    async with asyncio.TaskGroup() as group:
        first = group.create_task(value(1, 0.001))
        second = group.create_task(value(2, 0.002))
    print("tg", first.result(), second.result())

    async def boom():
        await asyncio.sleep(0.001)
        raise ValueError("boom")

    try:
        async with asyncio.TaskGroup() as group:
            group.create_task(asyncio.sleep(10))
            group.create_task(boom())
    except BaseException as exc:
        print("tg_error", type(exc).__name__, [type(e).__name__ + ":" + str(e) for e in exc.exceptions])

    lock = asyncio.Lock()
    lock_order = []
    await lock.acquire()

    async def contender(name):
        async with lock:
            lock_order.append(name)

    contenders = []
    for name in ("a", "b", "c"):
        contenders.append(asyncio.create_task(contender(name)))
        await asyncio.sleep(0)
    lock.release()
    await asyncio.gather(*contenders)
    print("lock_fifo", lock_order)

    event = asyncio.Event()
    seen = []

    async def waiter(number):
        await event.wait()
        seen.append(number)

    waiters = [asyncio.create_task(waiter(number)) for number in (1, 2)]
    await asyncio.sleep(0)
    event.set()
    await asyncio.gather(*waiters)
    print("event", seen)

    queue = asyncio.Queue(maxsize=1)
    produced = []

    async def producer():
        for item in range(3):
            await queue.put(item)
            produced.append(item)

    async def consumer():
        out = []
        while len(out) < 3:
            out.append(await queue.get())
        return out

    consumer_task = asyncio.create_task(consumer())
    producer_task = asyncio.create_task(producer())
    await asyncio.gather(consumer_task, producer_task)
    print("queue", produced, consumer_task.result())

    semaphore = asyncio.Semaphore(1)
    await semaphore.acquire()
    sem_order = []

    async def sem_contender(number):
        await semaphore.acquire()
        sem_order.append(number)
        semaphore.release()

    sem_tasks = []
    for number in (1, 2):
        sem_tasks.append(asyncio.create_task(sem_contender(number)))
        await asyncio.sleep(0)
    semaphore.release()
    await asyncio.gather(*sem_tasks)
    print("sem", sem_order)


asyncio.run(main())

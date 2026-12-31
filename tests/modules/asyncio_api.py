import asyncio
import contextvars
import os
import tempfile
import threading


def check_surface():
    missing = sorted(name for name in asyncio.__all__ if not hasattr(asyncio, name))
    print("surface", len(asyncio.__all__), missing)


async def queue_and_locks():
    queue = asyncio.Queue(maxsize=3)
    lock = asyncio.Lock()
    order = []

    async def producer():
        for value in range(8):
            await queue.put(value)
        await queue.put(None)

    async def consumer():
        while True:
            value = await queue.get()
            if value is None:
                queue.task_done()
                break
            async with lock:
                order.append(value)
            queue.task_done()

    producer_task = asyncio.create_task(producer())
    consumer_task = asyncio.create_task(consumer())
    await consumer_task
    await producer_task
    await queue.join()
    print("queue", order)

    pqueue = asyncio.PriorityQueue()
    for item in (5, 1, 3):
        pqueue.put_nowait(item)
    print("priority", [pqueue.get_nowait() for _ in range(3)])
    lqueue = asyncio.LifoQueue()
    for item in (1, 2, 3):
        lqueue.put_nowait(item)
    print("lifo", [lqueue.get_nowait() for _ in range(3)])

    sem = asyncio.Semaphore(2)
    bounded = asyncio.BoundedSemaphore(2)
    await sem.acquire()
    await bounded.acquire()
    sem.release()
    bounded.release()
    print("sem", sem._value, bounded._value)

    cond = asyncio.Condition()

    async def waiter():
        async with cond:
            await cond.wait_for(lambda: ready)
            return "ready"

    ready = False

    async def notifier():
        nonlocal ready
        await asyncio.sleep(0)
        async with cond:
            ready = True
            cond.notify_all()

    print("condition", await asyncio.gather(waiter(), notifier()))

    barrier = asyncio.Barrier(2)

    async def party():
        await barrier.wait()
        return "done"

    print("barrier", await asyncio.gather(party(), party()))

    # Lock waiters wake in FIFO order.
    fair_lock = asyncio.Lock()
    await fair_lock.acquire()
    fair_order = []

    async def contender(name):
        async with fair_lock:
            fair_order.append(name)

    contenders = []
    for name in ("first", "second", "third"):
        task = asyncio.create_task(contender(name))
        await asyncio.sleep(0)
        contenders.append(task)
    fair_lock.release()
    await asyncio.gather(*contenders)
    print("fair_lock", fair_order)

    # Queue getters waiting on an empty queue wake in FIFO order.
    fair_queue = asyncio.Queue()
    get_order = []

    async def getter(name):
        get_order.append((name, await fair_queue.get()))

    getters = []
    for name in ("g1", "g2", "g3"):
        task = asyncio.create_task(getter(name))
        await asyncio.sleep(0)
        getters.append(task)
    for value in (10, 20, 30):
        fair_queue.put_nowait(value)
    await asyncio.gather(*getters)
    print("fair_queue", get_order)

    # Cancellation while waiting keeps the lock/queue usable and decrements
    # the task cancellation count via uncancel().
    cancel_lock = asyncio.Lock()
    await cancel_lock.acquire()

    async def cancelled_waiter():
        try:
            await cancel_lock.acquire()
        except asyncio.CancelledError:
            task = asyncio.current_task()
            return task.cancelling(), task.uncancel(), task.cancelling()

    waiter_task = asyncio.create_task(cancelled_waiter())
    await asyncio.sleep(0)
    waiter_task.cancel()
    print("cancel_wait", await waiter_task, cancel_lock.locked())
    cancel_lock.release()
    print("cancel_lock_release", cancel_lock.locked())


async def events_and_timeouts():
    left = asyncio.Event()
    right = asyncio.Event()
    seen = []

    async def ping():
        for index in range(3):
            seen.append(("ping", index))
            left.set()
            await right.wait()
            right.clear()

    async def pong():
        for index in range(3):
            await left.wait()
            left.clear()
            seen.append(("pong", index))
            right.set()

    await asyncio.gather(ping(), pong())
    print("pingpong", seen)

    try:
        await asyncio.wait_for(asyncio.sleep(10), 0.01)
    except TimeoutError:
        print("wait_for", "timeout")

    async def slow():
        await asyncio.sleep(10)

    try:
        async with asyncio.timeout(0.01):
            await slow()
    except TimeoutError:
        print("timeout", "expired")

    inner = asyncio.create_task(asyncio.sleep(0.02, result="kept"))
    outer = asyncio.shield(inner)
    outer.cancel()
    try:
        await outer
    except asyncio.CancelledError:
        print("shield", await inner)

    result = await asyncio.gather(
        asyncio.sleep(0.01, result=1),
        asyncio.sleep(0.001, result=2),
    )
    print("gather", result)
    wait_task = asyncio.create_task(asyncio.sleep(0, result=3))
    done, pending = await asyncio.wait(
        [wait_task], return_when=asyncio.ALL_COMPLETED
    )
    print("wait", len(done), len(pending))

    results = []
    async for future in asyncio.as_completed(
        [asyncio.sleep(0.001, result="a"), asyncio.sleep(0.001, result="b")]
    ):
        results.append(await future)
    print("as_completed", sorted(results))


async def queues_shutdown_and_errors():
    queue = asyncio.Queue()
    queue.shutdown()
    try:
        await queue.put(1)
    except asyncio.QueueShutDown:
        print("shutdown put")

    reader = asyncio.StreamReader()
    reader.feed_data(b"abc")
    reader.feed_eof()
    try:
        await reader.readexactly(5)
    except asyncio.IncompleteReadError as exc:
        print("incomplete", exc.partial, exc.expected)

    lock = asyncio.Lock()
    await lock.acquire()
    waiter = asyncio.create_task(lock.acquire())
    await asyncio.sleep(0)
    waiter.cancel()
    try:
        await waiter
    except asyncio.CancelledError:
        print("lock cancel", lock.locked())
    lock.release()
    print("lock", lock.locked())


async def streams_and_servers():
    async def handle(reader, writer):
        data = await reader.read(100)
        writer.write(data.upper())
        await writer.drain()
        writer.close()
        await writer.wait_closed()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    print("server", server.is_serving(), isinstance(port, int))
    async with server:
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        writer.write(b"hello")
        await writer.drain()
        reply = await reader.readexactly(5)
        print("echo", reply)
        writer.close()
        await writer.wait_closed()

    # Closing the server stops accepting but leaves an open connection working.
    async def slow_handle(reader, writer):
        data = await reader.readline()
        writer.write(b"kept:" + data)
        await writer.drain()
        writer.close()
        await writer.wait_closed()

    closing_server = await asyncio.start_server(slow_handle, "127.0.0.1", 0)
    close_port = closing_server.sockets[0].getsockname()[1]
    reader, writer = await asyncio.open_connection("127.0.0.1", close_port)
    closing_server.close()
    writer.write(b"after-close\n")
    await writer.drain()
    print("server_close", await reader.readline())
    writer.close()
    await writer.wait_closed()
    # CPython 3.12+ waits for active connections to finish before returning,
    # so wait_closed() comes after the client closes.
    await closing_server.wait_closed()

    with tempfile.TemporaryDirectory() as directory:
        # A socket address holds 108 bytes; the directory of a deep checkout may
        # need more, its path from here never does.
        path = os.path.relpath(os.path.join(directory, "sock"))

        async def unix_handle(reader, writer):
            data = await reader.readline()
            writer.write(b"line:" + data)
            await writer.drain()
            writer.close()
            await writer.wait_closed()

        unix_server = await asyncio.start_unix_server(unix_handle, path)
        async with unix_server:
            reader, writer = await asyncio.open_unix_connection(path)
            writer.write(b"unix\n")
            await writer.drain()
            print("unix", await reader.readline())
            writer.close()
            await writer.wait_closed()


async def datagrams_and_subprocess():
    loop = asyncio.get_running_loop()
    received = loop.create_future()

    class Protocol(asyncio.DatagramProtocol):
        def datagram_received(self, data, addr):
            if not received.done():
                received.set_result(data)

    transport, _ = await loop.create_datagram_endpoint(
        Protocol, local_addr=("127.0.0.1", 0)
    )
    try:
        addr = transport.get_extra_info("sockname")
        transport.sendto(b"dgram", ("127.0.0.1", addr[1]))
        print("dgram", await asyncio.wait_for(received, 2))
    finally:
        transport.close()

    process = await asyncio.create_subprocess_exec(
        "/bin/echo", "subproc",
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    stdout, stderr = await process.communicate()
    print("subprocess", stdout, stderr, await process.wait())


async def tasks_threads_and_loop():
    loop = asyncio.get_running_loop()
    current = asyncio.current_task()
    print("task", current.get_name().startswith("Task-"), asyncio.current_task(loop) is current)
    print("all_tasks", current in asyncio.all_tasks(loop))

    var = contextvars.ContextVar("var", default="unset")

    async def worker(value):
        var.set(value)
        await asyncio.sleep(0)
        return var.get()

    print("context", await asyncio.gather(worker("a"), worker("b")))

    def threaded():
        return 21 * 2

    print("to_thread", await asyncio.to_thread(threaded))

    box = {}

    async def coro():
        await asyncio.sleep(0)
        return "threadsafe"

    def background():
        box["future"] = asyncio.run_coroutine_threadsafe(coro(), loop)

    thread = threading.Thread(target=background)
    thread.start()
    while "future" not in box:
        await asyncio.sleep(0)
    future = box["future"]
    while not future.done():
        await asyncio.sleep(0)
    print("threadsafe", future.result(timeout=2))
    thread.join()

    async def worker_task():
        seen = []
        loop.call_soon(seen.append, "soon")
        loop.call_later(0, seen.append, "later")
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        return seen

    print("callbacks", await worker_task())


async def main():
    check_surface()
    await queue_and_locks()
    await events_and_timeouts()
    await queues_shutdown_and_errors()
    await streams_and_servers()
    await datagrams_and_subprocess()
    await tasks_threads_and_loop()
    return "done"


print(asyncio.run(main()))

import asyncio
import sys
import time


def parse_count():
    if len(sys.argv) == 1:
        return 200
    count = int(sys.argv[1])
    if count < 1:
        raise SystemExit("N must be positive")
    return count


def report(label, start_ns, operations):
    elapsed_ns = time.perf_counter_ns() - start_ns
    milliseconds = elapsed_ns / 1_000_000.0
    per_op = elapsed_ns / operations if operations else 0.0
    print(f"{label:<20} {milliseconds:9.3f} ms  {per_op:10.1f} ns/op")


async def bench_sleep0(n):
    start = time.perf_counter_ns()
    for _ in range(n):
        await asyncio.sleep(0)
    report("sleep0", start, n)


async def noop(value):
    return value


async def bench_gather(n):
    start = time.perf_counter_ns()
    await asyncio.gather(*(noop(index) for index in range(n)))
    report("gather", start, n)


async def bench_create_task(n):
    start = time.perf_counter_ns()
    for index in range(n):
        task = asyncio.create_task(noop(index))
        await task
    report("create_task_await", start, n)


async def bench_queue(n):
    queue = asyncio.Queue()
    start = time.perf_counter_ns()
    for index in range(n):
        await queue.put(index)
        await queue.get()
    report("queue_put_get", start, n)


async def bench_event(n):
    event = asyncio.Event()
    start = time.perf_counter_ns()
    for _ in range(n):
        event.set()
        await event.wait()
        event.clear()
    report("event_set_wait", start, n)


async def bench_call_soon_chain(n):
    loop = asyncio.get_running_loop()
    done = loop.create_future()

    def step(remaining):
        if remaining <= 0:
            done.set_result(None)
            return
        loop.call_soon(step, remaining - 1)

    start = time.perf_counter_ns()
    loop.call_soon(step, n)
    await done
    report("call_soon_chain", start, n)


async def bench_lock(n):
    lock = asyncio.Lock()

    async def worker(iterations):
        for _ in range(iterations):
            async with lock:
                pass
            await asyncio.sleep(0)

    workers = 4
    per_worker = n // workers
    operations = per_worker * workers
    start = time.perf_counter_ns()
    await asyncio.gather(*(worker(per_worker) for _ in range(workers)))
    report("lock_contention", start, operations)


async def main(n):
    await bench_sleep0(n)
    await bench_gather(n)
    await bench_create_task(n)
    await bench_queue(n)
    await bench_event(n)
    await bench_call_soon_chain(n)
    await bench_lock(n)


asyncio.run(main(parse_count()))

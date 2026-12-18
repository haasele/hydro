import asyncio
import contextvars


rethrow_observed = []
cleanup_observed = []
shutdown_started = {"rethrow": False, "cleanup": False}
leftover_tasks = {}


async def gather_scenarios():
    async def noop(index):
        await asyncio.sleep(0)
        return ("noop", index)

    results = await asyncio.gather(*[noop(i) for i in range(400)])
    print(
        "gather_many",
        len(results),
        results[0],
        results[200],
        results[-1],
        results == [("noop", i) for i in range(400)],
    )

    async def boom(tag):
        await asyncio.sleep(0)
        raise ValueError(tag)

    try:
        await asyncio.gather(noop(1), boom("first-boom"), boom("second-boom"))
    except ValueError as exc:
        print("gather_first_failure", type(exc).__name__, str(exc))

    mixed = await asyncio.gather(
        noop(1),
        boom("kept-boom"),
        noop(3),
        return_exceptions=True,
    )
    print(
        "gather_return_exceptions",
        mixed[0],
        type(mixed[1]).__name__,
        str(mixed[1]),
        mixed[2],
    )

    cancelled_children = []

    async def cancellable(name):
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            cancelled_children.append(name)
            raise

    child_a = asyncio.create_task(cancellable("a"))
    child_b = asyncio.create_task(cancellable("b"))
    outer = asyncio.gather(child_a, child_b)
    await asyncio.sleep(0)
    print("gather_cancel", outer.cancel())
    try:
        await outer
    except asyncio.CancelledError:
        print("gather_cancelled", outer.cancelled())
    while not (child_a.done() and child_b.done()):
        await asyncio.sleep(0)
    print(
        "gather_children",
        child_a.cancelled(),
        child_b.cancelled(),
        sorted(cancelled_children),
    )


async def lock_scenarios():
    lock = asyncio.Lock()
    print("lock_initial", lock.locked())
    counter = 0

    async def worker():
        nonlocal counter
        for _ in range(20):
            async with lock:
                counter += 1
            await asyncio.sleep(0)

    await asyncio.gather(*[worker() for _ in range(10)])
    print("lock_counter", counter, lock.locked())

    # Three queued contenders acquire in FIFO order.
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
    print("fair_lock_waiting", fair_lock.locked())
    fair_lock.release()
    await asyncio.gather(*contenders)
    print("fair_lock", fair_order, fair_lock.locked())

    # Cancelling a queued waiter keeps the lock usable for later waiters.
    cancel_lock = asyncio.Lock()
    await cancel_lock.acquire()

    async def cancelled_waiter():
        try:
            await cancel_lock.acquire()
        except asyncio.CancelledError:
            task = asyncio.current_task()
            return (task.cancelling(), task.uncancel(), task.cancelling(), cancel_lock.locked())

    async def follow_waiter():
        await cancel_lock.acquire()
        cancel_lock.release()
        return "acquired-after-cancel"

    head = asyncio.create_task(cancelled_waiter())
    await asyncio.sleep(0)
    follower = asyncio.create_task(follow_waiter())
    await asyncio.sleep(0)
    head.cancel()
    print("lock_cancel", await head, cancel_lock.locked())
    cancel_lock.release()
    print("lock_after_cancel", await follower, cancel_lock.locked())


async def sleep0_scenarios():
    tasks = 4
    rounds = 250
    trace = []

    async def yielder(index):
        for _ in range(rounds):
            await asyncio.sleep(0)
            trace.append(index)
        return index

    results = await asyncio.gather(*[yielder(i) for i in range(tasks)])
    counts = [trace.count(i) for i in range(tasks)]
    round_robin = all(trace[i] == i % tasks for i in range(len(trace)))
    print("sleep0_total", len(trace), counts, results)
    print(
        "sleep0_pattern",
        "".join(str(value) for value in trace[:16]),
        "".join(str(value) for value in trace[-8:]),
    )
    print("sleep0_roundrobin", round_robin)
    print("sleep0_result", await asyncio.sleep(0, result="zero"))


async def event_scenarios():
    left = asyncio.Event()
    right = asyncio.Event()
    seen = []
    rounds = 300

    async def ping():
        for index in range(rounds):
            await left.wait()
            left.clear()
            seen.append(("ping", index))
            right.set()

    async def pong():
        for index in range(rounds):
            left.set()
            await right.wait()
            right.clear()
            seen.append(("pong", index))

    await asyncio.gather(ping(), pong())
    ping_count = sum(1 for kind, _ in seen if kind == "ping")
    pong_count = len(seen) - ping_count
    trace = "".join("P" if kind == "ping" else "Q" for kind, _ in seen)
    print("event_pingpong", ping_count, pong_count, seen[:3], seen[-3:])
    print("event_trace", trace)

    event = asyncio.Event()
    print("event_flags", event.is_set())
    event.set()
    print("event_set", event.is_set(), await event.wait())
    event.clear()
    print("event_clear", event.is_set())

    # Multiple waiters wake in FIFO order.
    fifo_event = asyncio.Event()
    wait_order = []

    async def waiter(number):
        await fifo_event.wait()
        wait_order.append(number)
        return number

    waiters = []
    for number in (1, 2, 3):
        waiters.append(asyncio.create_task(waiter(number)))
        await asyncio.sleep(0)
    print("event_waiters_pending", fifo_event.is_set(), wait_order)
    fifo_event.set()
    print("event_fifo", wait_order, await asyncio.gather(*waiters))

    # Cancelling a waiter removes it cleanly and leaves the event usable.
    cancel_event = asyncio.Event()

    async def cancelled_event_waiter():
        try:
            await cancel_event.wait()
            return "woke"
        except asyncio.CancelledError:
            task = asyncio.current_task()
            return (
                "cancelled",
                task.cancelling(),
                task.uncancel(),
                task.cancelling(),
                cancel_event.is_set(),
            )

    event_task = asyncio.create_task(cancelled_event_waiter())
    await asyncio.sleep(0)
    event_task.cancel()
    print("event_waiter_cancel", await event_task, cancel_event.is_set())
    cancel_event.set()
    print("event_after_cancel", await cancel_event.wait())


async def timer_scenarios():
    timed_results = await asyncio.gather(
        *[asyncio.sleep(0.002, result=i) for i in range(20)]
    )
    print("timers_gather", timed_results)

    loop = asyncio.get_running_loop()
    order = []

    def mark(tag):
        order.append(tag)

    loop.call_soon(mark, "soon1")
    loop.call_later(0, mark, "later0")
    start = loop.time()
    loop.call_at(start + 0.002, mark, "at1")
    loop.call_soon(mark, "soon2")
    await asyncio.sleep(0.004)
    print("timer_order", order)

    fired = []
    late = loop.call_later(0.002, fired.append, "late")
    late.cancel()
    keep = loop.call_later(0.002, fired.append, "keep")
    print("timer_cancelled_handle", late.cancelled(), keep.cancelled())
    await asyncio.sleep(0.003)
    print("timer_fired", fired)

    async def timer_sleeper():
        await asyncio.sleep(0.5)
        return "late-wake"

    timer_task = asyncio.create_task(timer_sleeper())
    await asyncio.sleep(0)
    timer_task.cancel()
    try:
        await timer_task
    except asyncio.CancelledError:
        print("timer_task_cancel", timer_task.cancelled())

    print("timer_sleep_result", await asyncio.sleep(0.001, result="timer-result"))


async def invariant_scenarios():
    current = asyncio.current_task()
    print("task_default_name", current.get_name().startswith("Task-"))
    current.set_name("fast-main")
    print("task_set_name", current.get_name())

    async def child_name():
        return asyncio.current_task().get_name()

    default_task = asyncio.create_task(child_name())
    default_child = await default_task
    print("task_child_default", default_child.startswith("Task-"))
    custom_task = asyncio.create_task(child_name())
    custom_task.set_name("custom-worker")
    print("task_child_custom", await custom_task, custom_task.get_name())

    var = contextvars.ContextVar("p26_var", default="unset")

    async def context_worker(value):
        before = var.get()
        var.set(value)
        await asyncio.sleep(0)
        return [before, var.get()]

    context_results = await asyncio.gather(
        context_worker("alpha"), context_worker("beta")
    )
    print("contextvars", context_results, var.get())

    async def stack_sleeper():
        await asyncio.sleep(10)

    stack_task = asyncio.create_task(stack_sleeper())
    await asyncio.sleep(0)
    stack = stack_task.get_stack()
    print("task_get_stack", isinstance(stack, list), len(stack) > 0)
    stack_task.cancel()
    try:
        await stack_task
    except asyncio.CancelledError:
        pass

    async def callback_worker():
        loop = asyncio.get_running_loop()
        seen = []
        loop.call_soon(seen.append, "soon")
        loop.call_later(0, seen.append, "later")
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        return seen

    print("callbacks", await callback_worker())


async def leftover_scenarios():
    async def rethrow_task():
        shutdown_started["rethrow"] = True
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            rethrow_observed.append("cancelled")
            raise

    async def cleanup_task():
        shutdown_started["cleanup"] = True
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            cleanup_observed.append("cancelled")
            return "cleaned"

    rethrow = asyncio.create_task(rethrow_task())
    cleanup = asyncio.create_task(cleanup_task())
    leftover_tasks["rethrow"] = rethrow
    leftover_tasks["cleanup"] = cleanup
    while not (shutdown_started["rethrow"] and shutdown_started["cleanup"]):
        await asyncio.sleep(0)


async def main():
    await gather_scenarios()
    await lock_scenarios()
    await sleep0_scenarios()
    await event_scenarios()
    await timer_scenarios()
    await invariant_scenarios()
    await leftover_scenarios()
    return "main-ok"


run_result = asyncio.run(main())
print("run_result", run_result)
print("shutdown_observed", rethrow_observed, cleanup_observed)
rethrow_left = leftover_tasks["rethrow"]
cleanup_left = leftover_tasks["cleanup"]
print(
    "shutdown_states",
    rethrow_left.cancelled(),
    cleanup_left.cancelled(),
    cleanup_left.result(),
)

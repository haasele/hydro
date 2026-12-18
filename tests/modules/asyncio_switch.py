import asyncio
import contextvars


async def callback_and_yield_scenarios():
    loop = asyncio.get_running_loop()
    trace = []

    def emit(tag, requeue=False):
        trace.append(tag)
        if requeue:
            loop.call_soon(emit, tag + "+")

    loop.call_soon(emit, "a")
    loop.call_soon(emit, "b", True)
    loop.call_soon(emit, "c")
    loop.call_soon(emit, "d", True)
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    print("call_soon_fifo", trace)

    yield_trace = []

    async def yielder(name, rounds):
        for index in range(rounds):
            yield_trace.append(f"{name}{index}")
            await asyncio.sleep(0)
        return name

    results = await asyncio.gather(
        yielder("x", 3),
        yielder("y", 3),
        yielder("z", 3),
    )
    print("sleep0_trace", yield_trace)
    print("sleep0_results", results)
    print("sleep0_value", await asyncio.sleep(0, result="zero"))


async def cancellation_scenarios():
    async def never_started():
        return "ran"

    early = asyncio.create_task(never_started())
    print("cancel_before_ret", early.cancel())
    try:
        await early
    except asyncio.CancelledError as exc:
        print(
            "cancel_before",
            early.cancelled(),
            early.cancelling(),
            exc.args,
        )

    async def suppress_sleeper():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            task = asyncio.current_task()
            counts = (task.cancelling(), task.uncancel(), task.cancelling())
            await asyncio.sleep(0)
            return counts

    suppress = asyncio.create_task(suppress_sleeper())
    await asyncio.sleep(0)
    print("cancel_during_ret", suppress.cancel())
    print(
        "cancel_during_suppressed",
        await suppress,
        suppress.cancelled(),
        suppress.cancelling(),
    )

    async def reraising_sleeper():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            task = asyncio.current_task()
            task.uncancel()
            raise

    reraiser = asyncio.create_task(reraising_sleeper())
    await asyncio.sleep(0)
    reraiser.cancel()
    try:
        await reraiser
    except asyncio.CancelledError:
        print(
            "cancel_during_reraise",
            reraiser.cancelled(),
            reraiser.cancelling(),
        )

    async def cancel_myself():
        asyncio.current_task().cancel()
        await asyncio.sleep(0)

    gather_cancel = asyncio.gather(
        cancel_myself(),
        asyncio.sleep(0, result=9),
    )
    try:
        await gather_cancel
    except asyncio.CancelledError:
        print("gather_child_cancel", gather_cancel.cancelled())

    async def cancel_myself_recorded():
        asyncio.current_task().cancel()
        await asyncio.sleep(0)

    recorded = await asyncio.gather(
        cancel_myself_recorded(),
        asyncio.sleep(0, result=9),
        return_exceptions=True,
    )
    print(
        "gather_child_cancel_recorded",
        [
            (type(item).__name__, str(item))
            if isinstance(item, BaseException)
            else item
            for item in recorded
        ],
    )


async def contextvar_scenarios():
    var = contextvars.ContextVar("p33_var", default="unset")
    var.set("root")

    async def worker(tag):
        before = var.get()
        var.set(tag)
        await asyncio.sleep(0)
        return (before, var.get())

    first = asyncio.create_task(worker("one"))
    var.set("updated")
    second = asyncio.create_task(worker("two"))

    first_result = await first
    second_result = await second
    print(
        "context_tasks",
        first_result,
        second_result,
        var.get(),
    )
    print(
        "context_task_copy",
        first.get_context().get(var),
        second.get_context().get(var),
        var.get(),
    )

    seen_callback = []

    def read_callback():
        seen_callback.append(var.get())

    var.set("captured")
    asyncio.get_running_loop().call_soon(read_callback)
    var.set("changed")
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    print("context_call_soon", seen_callback, var.get())

    seen_done = []

    def gather_callback(fut):
        seen_done.append((var.get(), fut.result()))

    var.set("gather-callback")
    gathered = asyncio.gather(
        asyncio.sleep(0, result="g1"),
        asyncio.sleep(0, result="g2"),
    )
    gathered.add_done_callback(gather_callback)
    var.set("after-add")
    gathered_results = await gathered
    await asyncio.sleep(0)
    print(
        "context_gather_callback",
        seen_done,
        gathered_results,
        var.get(),
    )


async def gather_scenarios():
    async def value(tag, delay=0):
        await asyncio.sleep(delay)
        return tag

    async def fail(tag):
        await asyncio.sleep(0)
        raise ValueError(tag)

    print(
        "gather_empty",
        await asyncio.gather(),
    )
    print(
        "gather_results",
        await asyncio.gather(value("a"), value("b", 0)),
    )

    try:
        await asyncio.gather(
            value("kept", 0),
            fail("first"),
            fail("second"),
        )
    except ValueError as exc:
        print("gather_first_exception", type(exc).__name__, str(exc))

    mixed = await asyncio.gather(
        value("ok"),
        fail("kept-error"),
        return_exceptions=True,
    )
    print(
        "gather_return_exceptions",
        [
            (type(item).__name__, str(item))
            if isinstance(item, BaseException)
            else item
            for item in mixed
        ],
    )


async def taskgroup_scenarios():
    collected = []

    async def add(tag):
        await asyncio.sleep(0)
        collected.append(tag)
        return tag

    async with asyncio.TaskGroup() as group:
        group.create_task(add("alpha"))
        group.create_task(add("beta"))
    print("taskgroup_ok", collected)

    survivor_cancelled = []

    async def survivor():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            survivor_cancelled.append("cancelled")
            raise

    async def fail(tag):
        await asyncio.sleep(0)
        raise ValueError(tag)

    try:
        async with asyncio.TaskGroup() as group:
            group.create_task(survivor())
            group.create_task(fail("one"))
            group.create_task(fail("two"))
    except BaseExceptionGroup as exc:
        entries = sorted(
            (type(item).__name__, str(item))
            for item in exc.exceptions
        )
        print(
            "taskgroup_error",
            type(exc).__name__,
            entries,
            survivor_cancelled,
        )


async def wait_for_scenarios():
    print(
        "wait_for_none",
        await asyncio.wait_for(asyncio.sleep(0, result="untimed"), None),
    )

    slow_cancelled = []

    async def slow():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            slow_cancelled.append("cancelled")
            raise

    try:
        await asyncio.wait_for(slow(), 0.02)
    except TimeoutError as exc:
        print("wait_for_timeout", type(exc).__name__)
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    print("wait_for_timeout_child", slow_cancelled)

    async def stubborn():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            return "suppressed"

    print(
        "wait_for_suppressed",
        await asyncio.wait_for(stubborn(), 0.02),
    )

    async def raising():
        await asyncio.sleep(0)
        raise ValueError("inner-error")

    try:
        await asyncio.wait_for(raising(), None)
    except ValueError as exc:
        print("wait_for_inner_error", type(exc).__name__, str(exc))


async def queue_scenarios():
    queue = asyncio.Queue()
    for item in (1, 2, 3):
        await queue.put(item)
    print(
        "queue_fifo",
        [await queue.get() for _ in range(3)],
        queue.empty(),
    )

    bounded = asyncio.Queue(maxsize=2)
    bounded.put_nowait("a")
    bounded.put_nowait("b")
    print("queue_fill", bounded.qsize())

    putter_seen = []

    async def putter():
        await bounded.put("c")
        putter_seen.append(bounded.qsize())

    put_task = asyncio.create_task(putter())
    await asyncio.sleep(0)
    print(
        "queue_backpressure",
        bounded.qsize(),
        putter_seen,
        put_task.done(),
    )
    print("queue_gets", await bounded.get(), await bounded.get())
    await asyncio.sleep(0)
    print(
        "queue_resumed",
        bounded.qsize(),
        putter_seen,
        put_task.done(),
    )
    print("queue_last", await bounded.get(), bounded.qsize())
    bounded.task_done()
    bounded.task_done()
    bounded.task_done()
    await bounded.join()
    print("queue_joined", bounded.qsize(), bounded.empty())

    join_queue = asyncio.Queue()
    processed = []

    async def consumer():
        for _ in range(3):
            item = await join_queue.get()
            processed.append(item)
            join_queue.task_done()

    worker = asyncio.create_task(consumer())
    for item in ("x", "y", "z"):
        await join_queue.put(item)
    await join_queue.join()
    await worker
    print("queue_task_done_join", processed, join_queue.empty())


async def event_scenarios():
    preset = asyncio.Event()
    print("event_initial", preset.is_set())
    preset.set()
    print("event_preset", preset.is_set(), await preset.wait())
    preset.clear()
    print("event_cleared", preset.is_set())

    event = asyncio.Event()
    wake_order = []

    async def waiter(number):
        await event.wait()
        wake_order.append(number)
        return number

    waiters = []
    for number in (1, 2, 3):
        waiters.append(asyncio.create_task(waiter(number)))
        await asyncio.sleep(0)
    print("event_waiters_pending", event.is_set(), wake_order)
    event.set()
    print("event_waiters_results", await asyncio.gather(*waiters))
    print("event_waiters_order", event.is_set(), wake_order)


async def lock_scenarios():
    lock = asyncio.Lock()
    await lock.acquire()
    fifo = []

    async def contender(number):
        async with lock:
            fifo.append(number)

    contenders = []
    for number in (1, 2, 3):
        contenders.append(asyncio.create_task(contender(number)))
        await asyncio.sleep(0)
    print("lock_waiting", lock.locked(), fifo)
    lock.release()
    await asyncio.gather(*contenders)
    print("lock_fifo", fifo, lock.locked())

    cancel_lock = asyncio.Lock()
    await cancel_lock.acquire()

    async def queued_cancelled():
        try:
            await cancel_lock.acquire()
            return "acquired"
        except asyncio.CancelledError:
            task = asyncio.current_task()
            return (
                "cancelled",
                task.cancelling(),
                task.uncancel(),
                task.cancelling(),
                cancel_lock.locked(),
            )

    async def follower():
        async with cancel_lock:
            return "follow-acquired"

    cancelled_waiter = asyncio.create_task(queued_cancelled())
    await asyncio.sleep(0)
    follow_waiter = asyncio.create_task(follower())
    await asyncio.sleep(0)
    cancelled_waiter.cancel()
    print("lock_cancel_waiter", await cancelled_waiter)
    print(
        "lock_before_release",
        cancel_lock.locked(),
        follow_waiter.done(),
    )
    cancel_lock.release()
    print(
        "lock_after_release",
        await follow_waiter,
        cancel_lock.locked(),
    )


async def main():
    await callback_and_yield_scenarios()
    await cancellation_scenarios()
    await contextvar_scenarios()
    await gather_scenarios()
    await taskgroup_scenarios()
    await wait_for_scenarios()
    await queue_scenarios()
    await event_scenarios()
    await lock_scenarios()
    return "main-ok"


print("run", asyncio.run(main()))

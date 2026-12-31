"""asyncio behaviour, one line per observation; compared with CPython."""
import asyncio
import contextvars
import gc
import inspect
import sys
import threading
import time
import traceback

log = []


def show(name, *values):
    print(name, *values)


def attempt(name, make):
    try:
        value = make()
    except BaseException as error:
        value = f"{type(error).__name__}: {error}"
    show(name, value)


# --- running plain awaitables
attempt("run sleep0", lambda: asyncio.run(asyncio.sleep(0)))
attempt("run sleep0 value", lambda: asyncio.run(asyncio.sleep(0, "v")))
attempt("run sleep", lambda: asyncio.run(asyncio.sleep(0.02, "v")))
attempt("run int", lambda: asyncio.run(1))
attempt("run function", lambda: asyncio.run(asyncio.sleep))


async def value(x, delay=0):
    await asyncio.sleep(delay)
    return x


async def fail(error, delay=0):
    await asyncio.sleep(delay)
    raise error


async def nested_run():
    coro = value(1)
    try:
        asyncio.run(coro)
    finally:
        coro.close()


attempt("nested run", lambda: asyncio.run(nested_run()))


# --- sleep objects
async def sleeps():
    s = asyncio.sleep(0, 5)
    show("sleep iscoroutine", asyncio.iscoroutine(s), inspect.isawaitable(s))
    show("sleep await", await s)
    try:
        await s
    except RuntimeError as error:
        show("sleep twice", error)
    a, b = asyncio.sleep(0), asyncio.sleep(0)
    show("sleep distinct", a is not b, await a, await b)
    show("sleep task", await asyncio.create_task(asyncio.sleep(0, 7)))
    show("sleep gather", await asyncio.gather(asyncio.sleep(0, 1), asyncio.sleep(0, 2), asyncio.sleep(0.02, 3)))
    show("sleep wait_for", await asyncio.wait_for(asyncio.sleep(0, 8), 1))
    show("sleep negative", await asyncio.sleep(-1, "n"))
    for bad in (float("nan"), "x", None):
        try:
            await asyncio.sleep(bad)
        except Exception as error:
            show("sleep bad", type(error).__name__)
    c = asyncio.sleep(0)
    c.close()
    try:
        await c
    except RuntimeError as error:
        show("sleep closed", error)


attempt("sleeps done", lambda: asyncio.run(sleeps()))


# --- coroutines
async def reuse():
    coro = value(3)
    show("coro", await coro)
    try:
        await coro
    except RuntimeError as error:
        show("coro twice", error)
    coro = value(1)
    task = asyncio.create_task(coro)
    await task
    show("task twice", await task, task.result())


attempt("reuse done", lambda: asyncio.run(reuse()))


# --- order of execution
async def order():
    out = []

    async def worker(name, count):
        for index in range(count):
            out.append(f"{name}{index}")
            await asyncio.sleep(0)

    loop = asyncio.get_running_loop()
    tasks = [asyncio.create_task(worker(n, 3)) for n in "abc"]
    loop.call_soon(out.append, "soon")
    loop.call_later(0, out.append, "later0")
    loop.call_at(loop.time() - 1, out.append, "past")
    await asyncio.gather(*tasks)
    show("order", " ".join(out))
    out.clear()
    now = loop.time()
    for index, delay in enumerate((0.06, 0.02, 0.04, 0.02)):
        loop.call_at(now + delay, out.append, index)
    await asyncio.sleep(0.2)
    show("timer order", out)
    out.clear()
    handles = [loop.call_later(0.02 * i, out.append, i) for i in range(6)]
    handles[2].cancel()
    handles[4].cancel()
    show("handles", handles[2].cancelled(), handles[3].cancelled(), handles[0].when() <= handles[1].when())
    await asyncio.sleep(0.4)
    show("timer cancel", out)


attempt("order done", lambda: asyncio.run(order()))


# --- cancellation
async def cancellation():
    async def stubborn():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError as error:
            log.append(("cancelled", error.args))
            return "kept"

    task = asyncio.create_task(stubborn())
    await asyncio.sleep(0)
    show("cancel", task.cancel("why"), task.cancelling(), task.cancelled())
    show("cancel result", await task, log, task.cancelled(), task.cancel())
    log.clear()

    task = asyncio.create_task(value(1, 10))
    show("cancel before start", task.cancel("early"))
    try:
        await task
    except asyncio.CancelledError as error:
        show("cancelled", error.args, task.cancelled(), task.done())
    try:
        task.result()
    except asyncio.CancelledError as error:
        show("result", error.args)
    try:
        task.exception()
    except asyncio.CancelledError as error:
        show("exception", error.args)

    async def outer(inner):
        return await inner

    inner = asyncio.create_task(value(1, 10))
    task = asyncio.create_task(outer(inner))
    await asyncio.sleep(0)
    await asyncio.sleep(0)
    task.cancel()
    await asyncio.wait([task])
    show("cancel passes on", task.cancelled(), inner.cancelled())

    inner = asyncio.create_task(value("shielded", 0.1))
    task = asyncio.create_task(outer(asyncio.shield(inner)))
    await asyncio.sleep(0)
    task.cancel()
    await asyncio.wait([task])
    show("shield", task.cancelled(), await inner)

    async def uncancel():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            current = asyncio.current_task()
            return current.cancelling(), current.uncancel(), current.uncancel()

    task = asyncio.create_task(uncancel())
    await asyncio.sleep(0)
    task.cancel()
    task.cancel()
    show("uncancel", await task)

    async def swallow_loop():
        rounds = 0
        while True:
            try:
                await asyncio.sleep(0.02)
                return rounds
            except asyncio.CancelledError:
                rounds += 1

    task = asyncio.create_task(swallow_loop())
    for _ in range(3):
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        task.cancel()
    show("swallow", await task)


attempt("cancellation done", lambda: asyncio.run(cancellation()))


# --- timeouts
async def timeouts():
    try:
        async with asyncio.timeout(0.02) as scope:
            await asyncio.sleep(10)
    except TimeoutError as error:
        show("timeout", scope.expired(), type(error.__cause__).__name__, asyncio.current_task().cancelling())
    async with asyncio.timeout(None) as scope:
        show("timeout none", scope.when())
        scope.reschedule(asyncio.get_running_loop().time() + 5)
        show("rescheduled", scope.expired(), repr(scope).startswith("<Timeout [active]"))
    try:
        await asyncio.wait_for(value(1, 10), 0.02)
    except TimeoutError as error:
        show("wait_for", repr(error), type(error.__cause__).__name__)
    show("wait_for ok", await asyncio.wait_for(value(9), None))
    try:
        await asyncio.wait_for(fail(KeyError("k")), 1)
    except KeyError as error:
        show("wait_for error", error)
    try:
        await asyncio.wait_for(value(1), 0)
    except TimeoutError:
        show("wait_for zero", "TimeoutError")
    try:
        async with asyncio.timeout(0.02):
            try:
                async with asyncio.timeout(1):
                    await asyncio.sleep(1)
            except TimeoutError:
                show("nested timeout", "inner")
    except TimeoutError:
        show("nested timeout", "outer")


attempt("timeouts done", lambda: asyncio.run(timeouts()))


# --- gather, wait, as_completed
async def groups():
    show("gather empty", await asyncio.gather())
    out = await asyncio.gather(value(1, 0.04), value(2), fail(ValueError("x")), return_exceptions=True)
    show("gather mixed", out)
    slow = asyncio.create_task(value("slow", 0.06))
    try:
        await asyncio.gather(slow, fail(OSError("first")), fail(ValueError("second"), 0.02))
    except OSError as error:
        show("gather error", error, slow.done())
    show("gather sibling", await slow)
    coro = value("same")
    show("gather same", await asyncio.gather(coro, coro))
    group = asyncio.gather(value(1, 1), value(2, 1))
    await asyncio.sleep(0)
    group.cancel()
    try:
        await group
    except asyncio.CancelledError:
        show("gather cancel", group.cancelled())
    tasks = [asyncio.create_task(value(i, 0.02 * (3 - i))) for i in range(3)]
    done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
    show("wait first", sorted(t.result() for t in done), len(pending))
    done, pending = await asyncio.wait(tasks)
    show("wait all", sorted(t.result() for t in done), len(pending))
    done, pending = await asyncio.wait([asyncio.create_task(value(1, 5))], timeout=0.02)
    show("wait timeout", len(done), len(pending))
    for task in pending:
        task.cancel()
    show("as_completed", [await f for f in asyncio.as_completed([value(3, 0.12), value(1), value(2, 0.06)])])
    seen = []
    async for task in asyncio.as_completed([value(3, 0.12), value(1), value(2, 0.06)]):
        seen.append(await task)
    show("as_completed async", seen)
    try:
        await asyncio.wait([value(1)])
    except TypeError as error:
        show("wait coroutine", error)


attempt("groups done", lambda: asyncio.run(groups()))


# --- TaskGroup
async def task_groups():
    async with asyncio.TaskGroup() as group:
        a = group.create_task(value(1), name="named")
        b = group.create_task(value(2))
        show("group name", a.get_name())
    show("group", a.result() + b.result())
    hurt = []

    async def victim():
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            hurt.append("cancelled")
            raise

    try:
        async with asyncio.TaskGroup() as group:
            group.create_task(victim())
            group.create_task(fail(ValueError("one"), 0))
            group.create_task(fail(KeyError("two"), 0))
    except* ValueError as errors:
        show("except* value", errors.exceptions, hurt)
    except* KeyError as errors:
        show("except* key", errors.exceptions)
    try:
        async with asyncio.TaskGroup() as group:
            group.create_task(victim())
            await asyncio.sleep(0)
            raise RuntimeError("body")
    except ExceptionGroup as error:
        show("group body", error, error.exceptions, hurt)
    try:
        coro = value(1)
        group.create_task(coro)
    except RuntimeError as error:
        coro.close()
        show("group closed", str(error).split(">")[-1])


attempt("task_groups done", lambda: asyncio.run(task_groups()))


# --- futures and callbacks
async def futures():
    loop = asyncio.get_running_loop()
    future = loop.create_future()
    out = []
    future.add_done_callback(lambda f: out.append(("a", f.result())))
    twice = lambda f: out.append("twice")
    future.add_done_callback(twice)
    future.add_done_callback(twice)
    show("removed", future.remove_done_callback(twice))
    loop.call_soon(future.set_result, 4)
    show("future", future.done(), await future, out)
    await asyncio.sleep(0)
    show("future later", out, repr(future))
    for action in (lambda: future.set_result(1), lambda: future.set_exception(ValueError()), lambda: loop.create_future().result(), lambda: loop.create_future().exception()):
        try:
            action()
        except asyncio.InvalidStateError as error:
            show("invalid", error)
    try:
        loop.create_future().set_exception(StopIteration())
    except TypeError as error:
        show("stop iteration", error)
    future = loop.create_future()
    future.set_exception(ValueError)
    show("exception class", repr(future.exception()))
    future = loop.create_future()
    show("cancel future", future.cancel("m"), future.cancel(), future.cancelled())
    try:
        await future
    except asyncio.CancelledError as error:
        show("cancelled future", error.args)
    other = asyncio.wrap_future(__import__("concurrent.futures", fromlist=["x"]).Future())
    show("wrapped", asyncio.isfuture(other), other.cancel())
    task = asyncio.create_task(value(1), name="n")
    show("task repr", repr(task).split("coro=")[0], task.get_name(), task.get_coro().__name__)
    task.set_name(12)
    show("set_name", repr(task.get_name()))
    for call in (task.set_result, task.set_exception):
        try:
            call(1)
        except RuntimeError as error:
            show("task set", error)
    await task
    show("task done", repr(task).split("coro=")[0], task.exception())


attempt("futures done", lambda: asyncio.run(futures()))


# --- exceptions keep identity, traceback and attributes
class Custom(Exception):
    pass


async def raises():
    error = Custom("c", 1)
    error.extra = [1]
    try:
        await asyncio.create_task(fail(error))
    except Custom as caught:
        caught.more = 2
        show("identity", caught is error, caught.extra, caught.more, caught.args)
        show("frames", [f.name for f in traceback.extract_tb(caught.__traceback__)])
    try:
        await fail(ValueError("v"))
    except ValueError as caught:
        caught.y = 5
        show("attribute", caught.y)
    try:
        try:
            await fail(ValueError("v"))
        finally:
            await asyncio.sleep(0)
            show("finally", type(sys.exc_info()[1]).__name__)
    except ValueError:
        show("after", type(sys.exc_info()[1]).__name__)
    show("outside", sys.exc_info()[1])

    async def handler():
        try:
            raise KeyError("held")
        except KeyError:
            await asyncio.sleep(0)
            return type(sys.exc_info()[1]).__name__

    show("isolation", await asyncio.gather(handler(), value(sys.exc_info()[1])))


attempt("raises done", lambda: asyncio.run(raises()))


# --- errors reach the loop's handler
async def reported():
    loop = asyncio.get_running_loop()
    seen = []
    loop.set_exception_handler(lambda loop, context: seen.append((context["message"], repr(context.get("exception")))))

    def boom():
        raise ValueError("callback")

    loop.call_soon(boom)
    await asyncio.sleep(0)
    task = asyncio.create_task(fail(KeyError("lost")))
    await asyncio.sleep(0.02)
    del task
    gc.collect()
    show("handler", [message.split(" ")[0] for message, _ in seen], [error for _, error in seen])


attempt("reported done", lambda: asyncio.run(reported()))


# --- context variables
variable = contextvars.ContextVar("variable", default="unset")


async def contexts():
    variable.set("parent")

    async def child():
        before = variable.get()
        variable.set("child")
        await asyncio.sleep(0)
        return before, variable.get()

    show("context", await asyncio.create_task(child()), variable.get(), await child(), variable.get())
    context = contextvars.copy_context()
    context.run(variable.set, "other")
    show("context arg", await asyncio.create_task(child(), context=context), context[variable])
    seen = []
    asyncio.get_running_loop().call_soon(lambda: seen.append(variable.get()), context=context)
    await asyncio.sleep(0)
    show("context callback", seen)


attempt("contexts done", lambda: asyncio.run(contexts()))


# --- locks and friends
async def primitives():
    lock = asyncio.Lock()
    out = []

    async def user(name):
        async with lock:
            out.append(name)
            await asyncio.sleep(0)
            out.append(name)

    await asyncio.gather(*(user(n) for n in "abc"))
    show("lock", "".join(out), lock.locked())
    try:
        lock.release()
    except RuntimeError as error:
        show("release", error)
    await lock.acquire()
    waiters = [asyncio.create_task(lock.acquire()) for _ in range(3)]
    await asyncio.sleep(0)
    waiters[0].cancel()
    lock.release()
    show("lock cancel", (await asyncio.wait(waiters[:2]))[1], waiters[0].cancelled(), waiters[1].result(), lock.locked(), repr(lock).split("[")[1])
    lock.release()
    await waiters[2]
    lock.release()

    semaphore = asyncio.Semaphore(2)
    active = [0, 0]

    async def limited():
        async with semaphore:
            active[0] += 1
            active[1] = max(active)
            await asyncio.sleep(0)
            active[0] -= 1

    await asyncio.gather(*(limited() for _ in range(7)))
    show("semaphore", active, semaphore.locked())
    bounded = asyncio.BoundedSemaphore(1)
    try:
        bounded.release()
    except ValueError as error:
        show("bounded", error)

    event = asyncio.Event()
    waits = [asyncio.create_task(event.wait()) for _ in range(3)]
    await asyncio.sleep(0)
    event.set()
    event.clear()
    show("event", await asyncio.gather(*waits), event.is_set())

    condition = asyncio.Condition()
    ready = []

    async def consumer(n):
        async with condition:
            await condition.wait_for(lambda: len(ready) > n)
            return n, len(ready)

    consumers = [asyncio.create_task(consumer(n)) for n in range(2)]
    for item in range(2):
        await asyncio.sleep(0)
        async with condition:
            ready.append(item)
            condition.notify_all()
    show("condition", await asyncio.gather(*consumers))

    barrier = asyncio.Barrier(2)
    show("barrier", sorted(await asyncio.gather(barrier.wait(), barrier.wait())), barrier.n_waiting)

    queue = asyncio.Queue(maxsize=2)

    async def produce():
        for index in range(5):
            await queue.put(index)
        queue.shutdown()

    async def consume():
        got = []
        while True:
            try:
                got.append(await queue.get())
            except asyncio.QueueShutDown:
                return got
            queue.task_done()

    show("queue", (await asyncio.gather(produce(), consume()))[1], queue.empty())
    queue = asyncio.PriorityQueue()
    for item in (3, 1, 2):
        queue.put_nowait(item)
    show("priority", [queue.get_nowait() for _ in range(3)])
    queue = asyncio.LifoQueue(1)
    queue.put_nowait(1)
    try:
        queue.put_nowait(2)
    except asyncio.QueueFull:
        show("full", queue.qsize())
    queue.get_nowait()
    try:
        queue.get_nowait()
    except asyncio.QueueEmpty:
        show("empty", queue.full())
    getter = asyncio.create_task(queue.get())
    await asyncio.sleep(0)
    getter.cancel()
    await asyncio.wait([getter])
    await queue.put("x")
    show("queue after cancel", await queue.get())
    try:
        queue.task_done()
        queue.task_done()
        queue.task_done()
    except ValueError as error:
        show("task_done", error)


attempt("primitives done", lambda: asyncio.run(primitives()))


# --- async generators
async def generators():
    out = []

    async def numbers():
        try:
            for index in range(5):
                await asyncio.sleep(0)
                yield index
        finally:
            await asyncio.sleep(0)
            out.append("closed")

    show("agen", [x async for x in numbers()], [x async for x in numbers() if x % 2])
    generator = numbers()
    async for item in generator:
        if item == 1:
            break
    await generator.aclose()
    show("aclose", out)
    generator = numbers()
    await anext(generator)
    try:
        await generator.athrow(KeyError("in"))
    except KeyError as error:
        show("athrow", error, out)
    show("anext default", await anext(numbers().__class__ and empty(), "end"))
    leftover = numbers()
    await anext(leftover)
    log.append(leftover)
    log.append(out)


async def empty():
    return
    yield


attempt("generators done", lambda: asyncio.run(generators()))
show("asyncgens shut down", log[1])
log.clear()


# --- threads and executors
async def threads():
    loop = asyncio.get_running_loop()
    main = threading.get_ident()
    show("to_thread", await asyncio.to_thread(lambda: threading.get_ident() != main))
    variable.set("carried")
    show("to_thread context", await asyncio.to_thread(variable.get))
    try:
        await loop.run_in_executor(None, int, "x")
    except ValueError as error:
        show("executor error", error)
    event = asyncio.Event()
    threading.Thread(target=lambda: loop.call_soon_threadsafe(event.set)).start()
    show("threadsafe", await asyncio.wait_for(event.wait(), 5))
    future = await asyncio.to_thread(asyncio.run_coroutine_threadsafe, value(6), loop)
    show("run_coroutine_threadsafe", await asyncio.wrap_future(future))
    show("many", sum(await asyncio.gather(*(asyncio.to_thread(int, i) for i in range(50)))))


attempt("threads done", lambda: asyncio.run(threads()))


# --- the loop itself
def loops():
    loop = asyncio.new_event_loop()
    show("loop", loop.run_until_complete(value(2)), loop.is_running(), loop.is_closed())
    out = []
    loop.call_soon(out.append, 1)
    loop.call_soon(loop.stop)
    loop.call_soon(out.append, 2)
    loop.run_forever()
    show("stop", out)
    loop.close()
    for action in (lambda: loop.call_soon(print), loop.run_forever):
        try:
            action()
        except RuntimeError as error:
            show("closed", error)
    try:
        asyncio.get_running_loop()
    except RuntimeError as error:
        show("no loop", error)
    with asyncio.Runner() as runner:
        show("runner", runner.run(value(1)), runner.run(value(2)), runner.get_loop().is_closed())

    async def left_over():
        async def background():
            try:
                await asyncio.sleep(10)
            finally:
                out.append("cleaned")

        task = asyncio.create_task(background())
        await asyncio.sleep(0)
        return len(asyncio.all_tasks()), task in asyncio.all_tasks()

    out.clear()
    show("left over", asyncio.run(left_over()), out)

    async def exits():
        raise SystemExit(3)

    attempt("system exit", lambda: asyncio.run(exits()))


attempt("loops done", loops)


# --- eager tasks
async def eager():
    loop = asyncio.get_running_loop()
    loop.set_task_factory(asyncio.eager_task_factory)
    out = []

    async def quick():
        out.append("ran")
        return 1

    task = asyncio.create_task(quick())
    show("eager", task.done(), out, await task)
    task = asyncio.create_task(value(2))
    show("eager later", task.done(), await task)
    loop.set_task_factory(None)


attempt("eager done", lambda: asyncio.run(eager()))


# --- subprocess and streams
async def io():
    async def echo(reader, writer):
        while line := await reader.readline():
            writer.write(line.upper())
            await writer.drain()
        writer.close()

    server = await asyncio.start_server(echo, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    writer.writelines([b"one\n", b"two\n"])
    show("stream", await reader.readexactly(8))
    writer.write(b"x" * 200000 + b"\n")
    await writer.drain()
    try:
        await reader.readline()
    except ValueError as error:
        show("limit", str(error)[:40])
    writer.close()
    await writer.wait_closed()
    server.close()
    await server.wait_closed()
    reader = asyncio.StreamReader()
    reader.feed_data(b"abc|def")
    reader.feed_eof()
    show("until", await reader.readuntil(b"|"), reader.at_eof(), await reader.read(), reader.at_eof())
    try:
        await reader.readexactly(2)
    except asyncio.IncompleteReadError as error:
        show("incomplete", error)
    process = await asyncio.create_subprocess_exec("cat", stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
    show("subprocess", await process.communicate(b"data"), process.returncode)
    process = await asyncio.create_subprocess_shell("exit 3")
    show("shell", await process.wait())


attempt("io done", lambda: asyncio.run(io()))


# --- awaitable protocol
class Awaitable:
    def __init__(self, inner):
        self.inner = inner

    def __await__(self):
        result = yield from self.inner.__await__()
        return result, "wrapped"


async def protocol():
    show("awaitable", await Awaitable(value(1)), await asyncio.gather(Awaitable(value(2))))
    show("ensure", await asyncio.ensure_future(Awaitable(value(3))))

    class Bad:
        def __await__(self):
            return 5

    class Odd:
        def __await__(self):
            yield 5

    for bad in (Bad(), Odd()):
        try:
            await bad
        except (TypeError, RuntimeError) as error:
            show("bad await", type(error).__name__, str(error).split("<")[0].strip(), str(error).endswith("5") )

    async def self_wait():
        await asyncio.current_task()

    try:
        await asyncio.create_task(self_wait())
    except RuntimeError as error:
        show("self await", str(error).split("<")[0].strip())


attempt("protocol done", lambda: asyncio.run(protocol()))


# --- structure of a deep await chain
async def deep(n):
    if n == 0:
        await asyncio.sleep(0)
        return 0
    return 1 + await deep(n - 1)


show("deep", asyncio.run(deep(300)))


async def many():
    return sum(await asyncio.gather(*(value(i) for i in range(2000))))


show("many", asyncio.run(many()))

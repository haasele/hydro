"""asyncio thread hand-offs: contexts copied across threads and callbacks."""
import asyncio
import contextvars
import threading

var = contextvars.ContextVar("var", default="unset")


def square(value):
    return value * value


async def get_var_later():
    await asyncio.sleep(0)
    return var.get()


async def main():
    loop = asyncio.get_running_loop()

    values = []
    for index in range(3):
        values.append(await loop.run_in_executor(None, square, index))
    print("executor", values)

    var.set("main-context")
    print("to_thread_context", await asyncio.to_thread(lambda: var.get()))

    done = loop.create_future()

    def thread_callback():
        var.set("from-thread")
        loop.call_soon_threadsafe(
            lambda: None if done.done() else done.set_result(var.get())
        )

    thread = threading.Thread(target=thread_callback)
    thread.start()
    print("callback_context", await done)
    thread.join()

    box = {}

    def thread_coro():
        var.set("worker-context")
        box["future"] = asyncio.run_coroutine_threadsafe(get_var_later(), loop)

    thread = threading.Thread(target=thread_coro)
    thread.start()
    while "future" not in box:
        await asyncio.sleep(0)
    future = box["future"]
    while not future.done():
        await asyncio.sleep(0)
    print("coroutine_threadsafe", future.result())
    thread.join()

    # A worker-thread Context is a Context of the same class that the loop
    # thread's Handle._run accepts (no "argument must be a Context object").
    def make_context():
        context = contextvars.copy_context()
        return type(context) is contextvars.Context

    print("context_type", await loop.run_in_executor(None, make_context))


asyncio.run(main())

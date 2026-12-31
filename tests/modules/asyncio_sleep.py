"""`asyncio.sleep` is a coroutine function; what it returns is a coroutine."""
import asyncio, inspect, types, time
def show(*a): print(*a)
show(asyncio.sleep.__name__, asyncio.iscoroutinefunction(asyncio.sleep), inspect.iscoroutinefunction(asyncio.sleep))
c = asyncio.sleep(0, "x")
show(type(c) is types.CoroutineType, inspect.iscoroutine(c), asyncio.iscoroutine(c), c.__name__)
c.close(); show(c.cr_running)
c = asyncio.sleep(0, "x")
show(c.send(None))
try: c.send(None)
except StopIteration as e: show("stop", e.value)
try: c.send(None)
except RuntimeError as e: show(e)
async def bad(d):
    try: show(await asyncio.sleep(d, d))
    except Exception as e: show(type(e).__name__, e)
async def main():
    for d in (0, -1, 0.001, float("nan"), True): await bad(d)
    show(await asyncio.create_task(asyncio.sleep(0.01, "task")))
    show(await asyncio.wait_for(asyncio.sleep(0.01, "wf"), 5))
    t = asyncio.create_task(asyncio.sleep(10)); await asyncio.sleep(0.01)
    show(len(asyncio.get_running_loop()._scheduled)); t.cancel()
    try: await t
    except asyncio.CancelledError as e: show("cancelled", t.cancelled())
    show([h._cancelled for h in asyncio.get_running_loop()._scheduled])
    s = time.perf_counter(); show(await asyncio.gather(*(asyncio.sleep(0.05 * (3 - i), i) for i in range(3))))
    show(0.14 < time.perf_counter() - s < 5)
    s = asyncio.sleep(0.01); await s
    try: await s
    except RuntimeError as e: show(e)
    h = asyncio.get_running_loop().call_later(10, print); show(h._repr_info()[0], h.when() > 0, repr(h)[:12]); h.cancel(); show(repr(h)[:22])
asyncio.run(main())
try: asyncio.sleep(1).send(None)
except RuntimeError as e: show(e)

"""Native coroutine functions answer `iscoroutinefunction` like CPython's."""
import warnings; warnings.simplefilter("ignore")
import inspect, asyncio, functools
print(inspect.iscoroutinefunction(asyncio.sleep), inspect.iscoroutinefunction(asyncio.Lock.acquire), inspect.iscoroutinefunction(asyncio.Lock().acquire), inspect.iscoroutinefunction(asyncio.Lock.__aenter__), inspect.iscoroutinefunction(asyncio.Event().wait), inspect.iscoroutinefunction(asyncio.Event().set), inspect.iscoroutinefunction(print), inspect.iscoroutinefunction(functools.partial(asyncio.sleep, 1)))

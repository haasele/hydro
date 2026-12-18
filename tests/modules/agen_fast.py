"""Differential semantics for async-generator method awaitables.

The script prints deterministic output only: type names, values and event
lists. No addresses, ids or interpreter-specific warning text. Under CPython
3.14.9 it is the expected baseline; Hydro must match its stdout byte-for-byte.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# copy.py and pickle.py are test scripts; drop it and avoid static imports so
# stdlib modules import instead of the siblings.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import asyncio


async def basic_items():
    for value in range(5):
        yield value


async def echo_sends():
    received = []
    for value in range(4):
        sent = yield value
        received.append(sent)
    yield received


async def catch_throw():
    try:
        yield "start"
    except ValueError:
        yield "caught"
    yield "after"


async def no_catch():
    yield 1


async def cleanup_gen(events):
    try:
        yield 1
        yield 2
    finally:
        events.append("finally")


async def fresh_close():
    yield 1


async def async_cleanup_gen(events):
    try:
        yield "open"
    finally:
        await asyncio.sleep(0)
        events.append("async-finally")


async def slow_items():
    for value in range(4):
        await asyncio.sleep(0)
        yield value * 10


async def outer_items():
    for value in range(3):
        yield value


async def inner_items(base):
    for offset in range(2):
        yield base * 10 + offset


async def main():
    # Basic async for and async for/else.
    values = []
    async for value in basic_items():
        values.append(value)
    else:
        values.append("else")
    print("basic_for_else", values)

    prefix = []
    async for value in basic_items():
        if value == 2:
            break
        prefix.append(value)
    else:
        prefix.append("else")
    print("break_skips_else", prefix)

    # Manual __anext__, StopAsyncIteration and reuse of one awaitable.
    manual = basic_items()
    first = await manual.__anext__()
    second = await manual.__anext__()
    rest = []
    while True:
        try:
            rest.append(await manual.__anext__())
        except StopAsyncIteration:
            break
    print("manual_anext", first, second, rest)

    try:
        await manual.__anext__()
    except StopAsyncIteration:
        print("manual_stop", "StopAsyncIteration")

    reusable = basic_items()
    awaitable = reusable.__anext__()
    print("reuse_first", await awaitable)
    try:
        await awaitable
    except Exception as exc:
        print("reuse_error", type(exc).__name__)

    # asend delivers values into the yield expression.
    sends = echo_sends()
    sent_back = [
        await sends.__anext__(),
        await sends.asend("a"),
        await sends.asend("b"),
        await sends.asend("c"),
        await sends.asend(None),
    ]
    print("asend_values", sent_back)

    just_started = no_catch()
    try:
        await just_started.asend(99)
    except Exception as exc:
        print("asend_started", type(exc).__name__)
    print("asend_started_next", await just_started.__anext__())

    # athrow caught, uncaught, just-started and on an exhausted generator.
    caught = catch_throw()
    print("athrow_first", await caught.__anext__())
    print("athrow_caught", await caught.athrow(ValueError("boom")))
    print("athrow_after", await caught.__anext__())

    propagated = no_catch()
    await propagated.__anext__()
    try:
        await propagated.athrow(ValueError("unhandled"))
    except Exception as exc:
        print("athrow_uncaught", type(exc).__name__)
    try:
        await propagated.__anext__()
    except StopAsyncIteration:
        print("athrow_uncaught_done", "StopAsyncIteration")

    fresh_throw = no_catch()
    try:
        await fresh_throw.athrow(ValueError("fresh"))
    except Exception as exc:
        print("athrow_fresh", type(exc).__name__)
    try:
        await fresh_throw.__anext__()
    except StopAsyncIteration:
        print("athrow_fresh_done", "StopAsyncIteration")

    finished = no_catch()
    print("finished_first", await finished.__anext__())
    try:
        await finished.__anext__()
    except StopAsyncIteration:
        print("finished_eof", "StopAsyncIteration")
    print("athrow_finished", await finished.athrow(ValueError("late")))

    # aclose on a suspended generator, an exhausted generator and a fresh one.
    events = []
    closing = cleanup_gen(events)
    print("aclose_first", await closing.__anext__())
    print("aclose_result", await closing.aclose(), events)
    try:
        await closing.__anext__()
    except StopAsyncIteration:
        print("aclose_stop", "StopAsyncIteration")

    closed_finished = cleanup_gen(events)
    await closed_finished.__anext__()
    await closed_finished.aclose()
    print("aclose_finished", events)

    fresh = fresh_close()
    print("aclose_fresh_result", await fresh.aclose())
    try:
        await fresh.__anext__()
    except StopAsyncIteration:
        print("aclose_fresh_stop", "StopAsyncIteration")

    exhausted_events = []
    exhausted = cleanup_gen(exhausted_events)
    await exhausted.__anext__()
    await exhausted.__anext__()
    try:
        await exhausted.__anext__()
    except StopAsyncIteration:
        print("exhausted_stop", "StopAsyncIteration")
    print("aclose_exhausted", await exhausted.aclose(), exhausted_events)

    async_events = []
    async_closing = async_cleanup_gen(async_events)
    print("async_finally_first", await async_closing.__anext__())
    print("async_finally_close", await async_closing.aclose(), async_events)

    # async for with break inside explicit aclose cleanup runs the finally block.
    managed_events = []

    async def managed():
        try:
            yield 10
            yield 20
            yield 30
        finally:
            managed_events.append("managed-finally")

    iterator = managed()
    collected = []
    try:
        async for value in iterator:
            collected.append(value)
            if value == 20:
                break
    finally:
        await iterator.aclose()
    print("aclosing_break", collected, managed_events)

    # finally blocks run on normal exhaustion too.
    normal_events = []
    async for value in cleanup_gen(normal_events):
        pass
    print("finally_normal", normal_events)

    # An async generator that awaits asyncio.sleep(0) between yields.
    interleaved = []
    async for value in slow_items():
        interleaved.append(value)
    print("sleep_interleaved", interleaved)

    # Nested async for loops.
    nested = []
    async for outer in outer_items():
        async for inner in inner_items(outer):
            nested.append((outer, inner))
    print("nested", nested)

    # Python-visible awaitable type names.
    probe = basic_items()
    anext_awaitable = probe.__anext__()
    print("type_anext", type(anext_awaitable).__name__)
    await anext_awaitable

    probe = basic_items()
    asend_awaitable = probe.asend(None)
    print("type_asend", type(asend_awaitable).__name__)
    await asend_awaitable

    probe = basic_items()
    athrow_awaitable = probe.athrow(ValueError("x"))
    print("type_athrow", type(athrow_awaitable).__name__)
    try:
        await athrow_awaitable
    except Exception as exc:
        print("type_athrow_raised", type(exc).__name__)

    probe = basic_items()
    aclose_awaitable = probe.aclose()
    print("type_aclose", type(aclose_awaitable).__name__)
    await aclose_awaitable


asyncio.run(main())

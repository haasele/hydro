"""Loopback asyncio TCP echo and process-pool IPC latency benchmark.

The two workloads mirror pybench's `a_tcp` and `c_ipc` (2000-message TCP echo
over loopback and a warm ProcessPoolExecutor map over 200 items).  The pool is
warmed before timing so worker spawn is excluded, like pybench's `measure`.

Usage:
    python3 benchmarks/hydro/net_latency.py
"""

import asyncio
import concurrent.futures as cf
import statistics
import time


async def a_tcp():
    async def handle(r, w):
        try:
            while True:
                w.write(await r.readexactly(16))
                await w.drain()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            w.close()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    r, w = await asyncio.open_connection("127.0.0.1", port)
    msg = b"x" * 16
    for _ in range(2000):
        w.write(msg)
        await w.drain()
        await r.readexactly(16)
    w.close()
    await w.wait_closed()
    server.close()
    await server.wait_closed()


b_tcp_echo = a_tcp


def _fib(n):
    return n if n < 2 else _fib(n - 1) + _fib(n - 2)


_POOL = None


def _pool():
    global _POOL
    if _POOL is None:
        _POOL = cf.ProcessPoolExecutor(4)
        list(_POOL.map(_fib, [1] * 4))   # warm the workers
    return _POOL


def c_ipc():
    list(_pool().map(abs, range(-100, 100)))


b_ipc = c_ipc


async def _measure_tcp(runs):
    warm_start = time.perf_counter()
    await b_tcp_echo()
    warm_ms = (time.perf_counter() - warm_start) * 1000.0
    print(f"tcp_echo_warmup_ms={warm_ms:.3f}")
    times = []
    for index in range(runs):
        start = time.perf_counter()
        await b_tcp_echo()
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        times.append(elapsed_ms)
        print(f"tcp_echo_run{index + 1}_ms={elapsed_ms:.3f}")
    return times


def _measure_ipc(runs):
    warm_start = time.perf_counter()
    b_ipc()
    warm_ms = (time.perf_counter() - warm_start) * 1000.0
    print(f"ipc_warmup_ms={warm_ms:.3f}")
    times = []
    for index in range(runs):
        start = time.perf_counter()
        b_ipc()
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        times.append(elapsed_ms)
        print(f"ipc_run{index + 1}_ms={elapsed_ms:.3f}")
    return times


def _report(label, times):
    best = min(times)
    median = statistics.median(times)
    print(f"{label}_best_ms={best:.3f}")
    print(f"{label}_median_ms={median:.3f}")
    print(f"{label}_ms={best:.3f}")


def main():
    runs = 3
    try:
        tcp_times = asyncio.run(_measure_tcp(runs))
        _report("tcp_echo", tcp_times)

        _pool()   # warm worker processes before timing IPC round trips
        ipc_times = _measure_ipc(runs)
        _report("ipc", ipc_times)
    finally:
        if _POOL is not None:
            _POOL.shutdown(wait=True)


if __name__ == "__main__":
    main()

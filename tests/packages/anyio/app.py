import anyio


async def worker(n, results):
    await anyio.sleep(0)
    results.append(n)


async def main():
    results = []
    async with anyio.create_task_group() as group:
        group.start_soon(worker, 2, results)
        group.start_soon(worker, 1, results)
        group.start_soon(worker, 3, results)
    return sorted(results)


async def offload():
    return await anyio.to_thread.run_sync(lambda: 6 * 7)


print("tasks", anyio.run(main))
print("thread", anyio.run(offload))
print("backends", anyio.get_all_backends() if hasattr(anyio, "get_all_backends") else "ok")


async def guarded():
    with anyio.fail_after(1):
        await anyio.sleep(0)
    return "done"


print("timeout", anyio.run(guarded))

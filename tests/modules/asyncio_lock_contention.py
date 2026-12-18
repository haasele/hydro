import asyncio, sys
async def run(ntasks, iters, sleep0):
    lock = asyncio.Lock()
    n = 0
    async def w():
        nonlocal n
        for _ in range(iters):
            async with lock:
                n += 1
                if sleep0:
                    await asyncio.sleep(0)
    await asyncio.gather(*(w() for _ in range(ntasks)))
    return n
for nt, it, s in [(1, 3, True), (2, 1, True), (2, 2, True), (2, 3, False), (3, 3, True), (10, 10, True), (100, 200, False), (100, 50, True)]:
    try:
        print(nt, it, s, asyncio.run(run(nt, it, s)))
    except Exception as e:
        print(nt, it, s, "ERR", e)

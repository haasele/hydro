import asyncio


async def one(value):
    await asyncio.sleep(0)
    return value


async def main():
    results = await asyncio.gather(one(1), one(2))
    print(results)
    async with asyncio.TaskGroup() as tg:
        tg.create_task(one(3))
    return "done"


print(asyncio.run(main()))

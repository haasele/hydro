import asyncio

import sniffio

print("thread", sniffio.thread_local.name)


async def main():
    print("current", sniffio.current_async_library())
    return sniffio.current_async_library_cvar.get()


with asyncio.Runner() as runner:
    print("result", runner.run(main()))
print("module", sniffio.__name__)

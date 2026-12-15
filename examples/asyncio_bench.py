"""Async producer/consumer, lock, event ping-pong and loopback echo benchmark."""

import asyncio


async def main():
    queue = asyncio.Queue(maxsize=100)
    lock = asyncio.Lock()
    total = 0

    async def producer(count):
        for value in range(count):
            await queue.put(value)
        await queue.put(None)

    async def consumer():
        nonlocal total
        while True:
            value = await queue.get()
            if value is None:
                break
            async with lock:
                total += value
            queue.task_done()

    await asyncio.gather(producer(1000), consumer())
    await queue.join()
    print("queue_sum", total)

    ping = asyncio.Event()
    pong = asyncio.Event()
    rounds = []

    async def ping_side():
        for index in range(100):
            rounds.append(index)
            ping.set()
            await pong.wait()
            pong.clear()

    async def pong_side():
        for _ in range(100):
            await ping.wait()
            ping.clear()
            pong.set()

    await asyncio.gather(ping_side(), pong_side())
    print("ping_pong", len(rounds))

    async def handle(reader, writer):
        data = await reader.read(64)
        writer.write(data)
        await writer.drain()
        writer.close()
        await writer.wait_closed()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    async with server:
        for index in range(20):
            reader, writer = await asyncio.open_connection("127.0.0.1", port)
            payload = f"message-{index}".encode()
            writer.write(payload)
            await writer.drain()
            echoed = await reader.readexactly(len(payload))
            assert echoed == payload
            writer.close()
            await writer.wait_closed()
    print("echo", "ok")


asyncio.run(main())

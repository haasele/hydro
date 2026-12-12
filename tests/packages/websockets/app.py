import asyncio

import websockets


async def echo(websocket):
    message = await websocket.recv()
    await websocket.send(message.upper())


async def main():
    async with websockets.serve(echo, "127.0.0.1", 0) as server:
        port = server.sockets[0].getsockname()[1]
        async with websockets.connect(f"ws://127.0.0.1:{port}") as client:
            await client.send("hello")
            return await client.recv()


print("echo", asyncio.run(main()))
print("version", websockets.__version__)

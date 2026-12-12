import asyncio

from aiohttp import ClientSession, web


async def hello(request):
    return web.json_response({"path": request.path, "query": request.query.get("q")})


async def main():
    app = web.Application()
    app.router.add_get("/demo", hello)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    async with ClientSession() as session:
        async with session.get(f"http://127.0.0.1:{port}/demo", params={"q": "x"}) as response:
            data = await response.json()
            status = response.status
    await runner.cleanup()
    return status, data


print("result", asyncio.run(main()))

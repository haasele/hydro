"""asyncio streams echo: a temporary memoryview must not block the buffer resize."""
import asyncio
async def handle(reader, writer):
    for _ in range(3):
        data = await reader.read(100)
        writer.write(data.upper())
        await writer.drain()
    writer.close()
async def main():
    srv = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = srv.sockets[0].getsockname()[1]
    r, w = await asyncio.open_connection("127.0.0.1", port)
    out = []
    for i in range(3):
        w.write(b"hello%d" % i)
        await w.drain()
        out.append(await r.read(100))
    w.close()
    srv.close()
    print(out)
asyncio.run(main())

buf = bytearray(b"abcdef")
head = bytes(memoryview(buf)[:3])
del buf[:3]
print(head, bytes(buf))
view = memoryview(buf)
try:
    del buf[:1]
except BufferError as error:
    print("BufferError", error)
view.release()
del buf[:1]
print(bytes(buf))

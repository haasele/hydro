"""Async streams, thread hand-off and process/subprocess pipe round trips."""
import asyncio
import concurrent.futures as cf
import contextvars
import multiprocessing
from multiprocessing.connection import Pipe
import subprocess
import threading


def _pipe_child(connection):
    while True:
        message = connection.recv()
        if message is None:
            break
        connection.send(message)
    connection.close()


def _triple(value):
    return value * 3


async def _streams_suite():
    done = {
        b"E": asyncio.Event(),
        b"P": asyncio.Event(),
        b"O": asyncio.Event(),
        b"H": asyncio.Event(),
        b"B": asyncio.Event(),
        b"C": asyncio.Event(),
    }
    release = asyncio.Event()

    async def handle(reader, writer):
        mode = None
        try:
            mode = await reader.readexactly(1)
            if mode == b"E":
                while True:
                    size = (await reader.readexactly(1))[0]
                    payload = await reader.readexactly(size)
                    reply = payload[::-1]
                    writer.write(bytes([len(reply)]) + reply)
                    await writer.drain()
            elif mode == b"P":
                writer.write(b"abcdef")
                await writer.drain()
            elif mode == b"O":
                writer.write(b"ghijkl")
                await writer.drain()
            elif mode == b"H":
                data = await reader.read()
                eof = await reader.read()
                at_eof = reader.at_eof()
                reply = (
                    f"data={data.decode()} eof={eof == b''} at_eof={at_eof}"
                ).encode("utf-8")
                writer.write(reply)
                await writer.drain()
            elif mode == b"B":
                writer.write(b"R")
                await writer.drain()
                await release.wait()
                count = 0
                all_z = True
                while True:
                    chunk = await reader.read(1 << 16)
                    if not chunk:
                        break
                    count += len(chunk)
                    if chunk.count(b"z") != len(chunk):
                        all_z = False
                reply = (
                    b"ack "
                    + str(count > 0).encode()
                    + b" "
                    + str(all_z).encode()
                )
                writer.write(reply)
                await writer.drain()
            elif mode == b"C":
                await reader.read()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            writer.close()
            event = done.get(mode)
            if event is not None:
                event.set()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]

    async def open_mode(mode):
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        writer.write(mode)
        await writer.drain()
        return reader, writer

    # Many small framed messages; the server reverses each payload.
    reader, writer = await open_mode(b"E")
    count = 200
    mismatches = 0
    for index in range(count):
        payload = bytes([65 + (index % 26)]) * (1 + (index % 7))
        writer.write(bytes([len(payload)]) + payload)
        await writer.drain()
        size = (await reader.readexactly(1))[0]
        reply = await reader.readexactly(size)
        if reply != payload[::-1]:
            mismatches += 1
    writer.close()
    await writer.wait_closed()
    await done[b"E"].wait()
    print("echo", count, mismatches)

    # Partial reads: 6 bytes, read 2 then the remaining 4, then EOF.
    reader, writer = await open_mode(b"P")
    first = await reader.readexactly(2)
    middle = await reader.readexactly(4)
    rest = await reader.read(10)
    at_eof = reader.at_eof()
    writer.close()
    await writer.wait_closed()
    await done[b"P"].wait()
    print("partial", first, middle, rest, at_eof)

    # readexactly overrun: only 6 bytes arrive before EOF.
    reader, writer = await open_mode(b"O")
    try:
        await reader.readexactly(10)
        print("overrun", "no-error")
    except asyncio.IncompleteReadError as error:
        print("overrun", type(error).__name__, error.partial, error.expected)
    writer.close()
    await writer.wait_closed()
    await done[b"O"].wait()

    # Half-close: write_eof lets the server observe data then EOF.
    reader, writer = await open_mode(b"H")
    writer.write(b"half-close")
    await writer.drain()
    writer.write_eof()
    reply = await reader.read()
    writer.close()
    await writer.wait_closed()
    await done[b"H"].wait()
    print("half_close", reply.decode())

    # Backpressure: fill the transport write buffer while the server is not
    # reading, so drain() must wait until the server is released.
    reader, writer = await open_mode(b"B")
    await reader.readexactly(1)
    transport = writer.transport
    transport.set_write_buffer_limits(high=0, low=0)
    chunk = b"z" * (1 << 16)
    written = 0
    limit = 64 * 1024 * 1024
    while transport.get_write_buffer_size() == 0 and written < limit:
        writer.write(chunk)
        written += len(chunk)
    drain_task = asyncio.create_task(writer.drain())
    await asyncio.sleep(0)
    pending = not drain_task.done()
    release.set()
    await drain_task
    writer.write_eof()
    ack = await reader.read()
    writer.close()
    await writer.wait_closed()
    await done[b"B"].wait()
    print("backpressure", pending, ack.decode())

    # Cancellation while a read is pending and no data arrives.
    reader, writer = await open_mode(b"C")
    task = asyncio.create_task(reader.read(1))
    await asyncio.sleep(0)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError as error:
        print("cancel_mid_read", type(error).__name__)
    else:
        print("cancel_mid_read", "no-cancel")
    writer.close()
    await writer.wait_closed()
    await done[b"C"].wait()

    server.close()
    await server.wait_closed()

    # call_soon_threadsafe from worker threads; the loop wakes with no timers.
    loop = asyncio.get_running_loop()
    variable = contextvars.ContextVar("net_latency_var", default="unset")
    results = []
    state = {"pending": 0}
    finished = loop.create_future()
    expected = 9

    def record(item):
        results.append(item)
        state["pending"] += 1
        if state["pending"] == expected and not finished.done():
            finished.set_result(sorted(results))

    def record_args(index, tag):
        record(("args", index, tag))

    def make_worker(index):
        def run():
            variable.set(f"thread-{index}")
            loop.call_soon_threadsafe(record_args, index, "one")
            loop.call_soon_threadsafe(record_args, index, "two")

            def no_args():
                record(("noargs", index, variable.get()))

            loop.call_soon_threadsafe(no_args)

        return run

    threads = [threading.Thread(target=make_worker(index)) for index in range(3)]
    for thread in threads:
        thread.start()
    outcome = await finished
    for thread in threads:
        thread.join()
    print("threadsafe", outcome)


def _run_sync_suite():
    parent, child = Pipe()
    process = multiprocessing.Process(target=_pipe_child, args=(child,))
    process.start()
    child.close()
    count = 50
    received_sum = 0
    mismatches = 0
    for index in range(count):
        value = index * 13 - 7
        parent.send(value)
        reply = parent.recv()
        received_sum += reply
        if reply != value:
            mismatches += 1
    parent.send(None)
    process.join()
    parent.close()
    print("mp_pipe", count, received_sum, mismatches, process.exitcode)

    payload = "".join("line-%d\n" % index for index in range(50)).encode()
    sub = subprocess.Popen(
        ["/bin/cat"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    out, err = sub.communicate(payload)
    print("subprocess", sub.returncode, len(out), out == payload, err == b"")

    with cf.ProcessPoolExecutor(2) as executor:
        print("pool_map", list(executor.map(_triple, range(-5, 6))))


async def main_async():
    await _streams_suite()


def main():
    asyncio.run(main_async())
    _run_sync_suite()


if __name__ == "__main__":
    main()

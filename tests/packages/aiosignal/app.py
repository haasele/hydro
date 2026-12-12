import asyncio

from aiosignal import Signal


class Sender:
    pass


async def main():
    signal = Signal(Sender)
    seen = []

    async def receiver(sender, *args):
        seen.append((type(sender).__name__, args))

    signal.append(receiver)
    print("len", len(signal))
    signal.freeze()
    print("frozen", signal.frozen)
    await signal.send(Sender(), 1, 2)
    await signal.send(Sender(), 3)
    print("seen", seen)
    try:
        signal.append(receiver)
    except RuntimeError as exc:
        print("append_error", str(exc))


asyncio.run(main())

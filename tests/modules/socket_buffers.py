"""`send` and `sendall` take any contiguous buffer."""

import socket, types

a, b = socket.socketpair()
for data in (
    b"ab",
    bytearray(b"cd"),
    memoryview(b"ef"),
    memoryview(bytearray(b"ghij"))[1:3],
    memoryview(b"klmn")[2:],
):
    for name in ("send", "sendall"):
        try:
            print(name, getattr(a, name)(data), b.recv(10))
        except Exception as e:
            print(name, type(e).__name__, e)


def plain(value, offset=1):
    return value + offset


def other():
    return None


p = types.FunctionType(plain.__code__, {"name": 1})
try:
    print(p(1, 2))
except Exception as e:
    print("p", e)
pair = (3, 4)
other.__code__ = plain.__code__
try:
    print(other(*pair))
except Exception as e:
    print("other", e)

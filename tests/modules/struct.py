import struct

print(struct.pack(">i", 1))
print(struct.pack("<i", 1))
print(struct.pack(">h", -2))
print(struct.pack(">I", 4294967295))
print(struct.pack(">q", -3))
print(struct.pack(">d", 1.5))
print(struct.pack(">f", 1.5))
print(struct.pack(">?", True))
print(struct.pack(">c", b"x"))
print(struct.pack(">4s", b"abc"))
print(struct.pack(">2s", b"abc"))
print(struct.pack("4x"))
print(struct.pack(">bBhHiI", 1, 2, 3, 4, 5, 6))
print(struct.pack(">2i", 7, 8))
print(struct.pack(">ii", 1, 2))
try:
    struct.pack(">ii", 1, 2, 3, 4)
except struct.error as exc:
    print(type(exc).__name__)

print(struct.unpack(">i", b"\x00\x00\x00\x01"))
print(struct.unpack(">ii", struct.pack(">ii", -1, 2)))
print(struct.unpack(">4s", b"abcd"))
print(struct.unpack(">?", b"\x01"))
print(struct.unpack_from(">i", b"\x00\x00\x00\x07rest"))
buf = bytearray(8)
print(struct.pack_into(">i", buf, 4, 9), bytes(buf))
print(struct.unpack_from(">i", buf, 4))

print(struct.calcsize(">i"), struct.calcsize(">ii"), struct.calcsize("4s"), struct.calcsize("4x"))
fmt = struct.Struct(">hi")
print(fmt.size, fmt.format, fmt.pack(1, 2), fmt.unpack(b"\x00\x01\x00\x00\x00\x02"))
print(fmt.pack_into(bytearray(6), 0, 3, 4))

print(struct.pack("=i", 1))
print(struct.pack("@i", 1))
try:
    struct.pack(">i", "x")
except struct.error as exc:
    print(type(exc).__name__, str(exc))
try:
    struct.pack(">i", 2**40)
except struct.error as exc:
    print(type(exc).__name__)
try:
    struct.unpack(">i", b"xx")
except struct.error as exc:
    print(type(exc).__name__, str(exc))
try:
    struct.calcsize("Z")
except struct.error as exc:
    print(type(exc).__name__)
try:
    struct.pack(">2i", 1)
except struct.error as exc:
    print(type(exc).__name__)

for value in [b"", b"abc", b"\x00" * 7]:
    assert struct.unpack(">%ds" % len(value), struct.pack(">%ds" % len(value), value))[0] == value
print("roundtrip ok")
print(list(struct.iter_unpack(">H", b"\x00\x01\x00\x02")))

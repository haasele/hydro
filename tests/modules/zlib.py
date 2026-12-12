import zlib

data = b"hello world hello world"
for level in [0, 1, 6, 9]:
    compressed = zlib.compress(data, level)
    print(level, compressed, zlib.decompress(compressed) == data)
print(zlib.compress(b"")[:2])
print(zlib.decompress(zlib.compress(b"")))
print(zlib.crc32(b"abc"))
print(zlib.crc32(b""), zlib.crc32(b"abc", 123))
print(zlib.adler32(b"abc"))
print(zlib.adler32(b"abc", 1))

co = zlib.compressobj(9)
out = co.compress(b"abc") + co.compress(b"def") + co.flush()
print(out, zlib.decompress(out))
co = zlib.compressobj()
out = co.compress(b"abc") + co.flush(zlib.Z_SYNC_FLUSH)
print(zlib.decompressobj().decompress(out) == b"abc")
do = zlib.decompressobj()
print(do.decompress(zlib.compress(b"abcdef")), do.eof, do.unused_data)
print(do.flush())

print(zlib.Z_NO_COMPRESSION, zlib.Z_BEST_SPEED, zlib.Z_BEST_COMPRESSION)
print(zlib.Z_DEFAULT_COMPRESSION, zlib.Z_SYNC_FLUSH, zlib.Z_FINISH)
print(zlib.Z_NO_FLUSH, zlib.Z_SYNC_FLUSH, zlib.Z_FINISH)
print(zlib.Z_DEFAULT_STRATEGY, zlib.Z_FILTERED, zlib.Z_HUFFMAN_ONLY)
try:
    zlib.decompress(b"not zlib data")
except zlib.error as exc:
    print(type(exc).__name__)
try:
    zlib.compress(b"abc", 99)
except zlib.error as exc:
    print(type(exc).__name__)
try:
    zlib.decompress(b"x", 1, 1)
except zlib.error as exc:
    print(type(exc).__name__)

for payload in [b"", b"a", b"abc" * 100]:
    for level in [0, 1, 9]:
        assert zlib.decompress(zlib.compress(payload, level)) == payload
print("roundtrip ok")
print(zlib.decompress(zlib.compress(b"x"), bufsize=1))

import gzip
import io

data = b"hello world " * 20
compressed = gzip.compress(data, mtime=0)
print(compressed[:2] == b"\x1f\x8b")
print(int.from_bytes(compressed[4:8], "little"))
print(gzip.decompress(compressed) == data)
print(gzip.compress(b"", mtime=0)[:2])
print(gzip.decompress(gzip.compress(b"", mtime=0)))
print(gzip.decompress(gzip.compress(b"x", compresslevel=1, mtime=0)))
print(len(gzip.compress(data, compresslevel=1, mtime=0)) < len(gzip.compress(data, compresslevel=9, mtime=0)))

buf = io.BytesIO()
with gzip.GzipFile(fileobj=buf, mode="wb", mtime=0) as writer:
    writer.write(b"abc")
    writer.write(b"def")
raw = buf.getvalue()
print(raw[:2] == b"\x1f\x8b", int.from_bytes(raw[4:8], "little"))
print(gzip.decompress(raw))

buf.seek(0)
with gzip.GzipFile(fileobj=buf, mode="rb") as reader:
    print(reader.read())
    print(reader.read())

buf2 = io.BytesIO(compressed)
with gzip.GzipFile(fileobj=buf2, mode="rb") as reader:
    print(reader.read(11))
    print(len(reader.read()))
    print(reader.readline())

print(gzip.open is not None)
print(gzip.BadGzipFile.__name__)
try:
    gzip.decompress(b"not gzip")
except (gzip.BadGzipFile, OSError, EOFError) as exc:
    print(type(exc).__name__)
try:
    gzip.decompress(compressed[:-4])
except (gzip.BadGzipFile, OSError, EOFError) as exc:
    print(type(exc).__name__)
print(gzip.compress(b"abc", mtime=0)[3] == 0)
print(gzip.decompress(gzip.compress(b"abc", mtime=123)) == b"abc")
print(hasattr(gzip.GzipFile, "mtime"))
print(gzip.decompress(gzip.compress(data, mtime=0))[:5])

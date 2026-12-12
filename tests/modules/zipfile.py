import io
import zipfile

buf = io.BytesIO()
info = zipfile.ZipInfo("a.txt", date_time=(2020, 1, 2, 3, 4, 6))
info.compress_type = zipfile.ZIP_STORED
with zipfile.ZipFile(buf, "w") as zf:
    zf.writestr(info, b"hello")
    zf.writestr("dir/b.txt", b"world")
    zf.comment = b"archive"

raw = buf.getvalue()
print(raw[:4])
print(zipfile.is_zipfile(io.BytesIO(raw)))
buf.seek(0)
with zipfile.ZipFile(buf) as zf:
    print(sorted(zf.namelist()))
    print(zf.read("a.txt"))
    print(zf.read("dir/b.txt"))
    print(zf.comment)
    print(len(zf.infolist()))
    got = zf.getinfo("a.txt")
    print(got.filename, got.file_size, got.compress_size, got.date_time)
    print(zf.testzip())
    print(b"a.txt" in zf.namelist())
    print(zf.open("a.txt").read())
    with zf.open("dir/b.txt") as handle:
        print(handle.read(2), handle.read())

buf.seek(0)
with zipfile.ZipFile(buf) as zf:
    print(zf.read("a.txt").decode())

buf2 = io.BytesIO()
with zipfile.ZipFile(buf2, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("c.txt", b"compress me " * 10)
buf2.seek(0)
with zipfile.ZipFile(buf2) as zf:
    print(zf.read("c.txt") == b"compress me " * 10)
    print(zf.getinfo("c.txt").compress_type)

print(zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED, zipfile.ZIP_BZIP2, zipfile.ZIP_LZMA)
print(zipfile.ZipInfo("x").filename)
print(zipfile.ZipInfo("x").date_time)
print(zipfile.BadZipFile.__name__)
try:
    zipfile.ZipFile(io.BytesIO(b"not zip"))
except zipfile.BadZipFile as exc:
    print(type(exc).__name__)
try:
    zipfile.ZipFile(io.BytesIO(raw)).read("missing")
except KeyError as exc:
    print(type(exc).__name__)

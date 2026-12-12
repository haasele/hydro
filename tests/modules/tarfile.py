import io
import tarfile

buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode="w") as tar:
    data = b"hello tar"
    info = tarfile.TarInfo("a.txt")
    info.size = len(data)
    info.mtime = 0
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mode = 0o644
    tar.addfile(info, io.BytesIO(data))

    data2 = b"second"
    info2 = tarfile.TarInfo("dir/b.txt")
    info2.size = len(data2)
    info2.mtime = 0
    info2.uid = info2.gid = 0
    info2.uname = info2.gname = ""
    tar.addfile(info2, io.BytesIO(data2))

raw = buf.getvalue()
print(raw[257:262])
print(tarfile.is_tarfile(io.BytesIO(raw)) if hasattr(tarfile, "is_tarfile") else "skip")
buf.seek(0)
with tarfile.open(fileobj=buf) as tar:
    print(sorted(tar.getnames()))
    print(len(tar.getmembers()))
    member = tar.getmember("a.txt")
    print(member.name, member.size, member.mtime, member.mode, member.isfile())
    print(tar.extractfile("a.txt").read())
    print(tar.extractfile("dir/b.txt").read())
    print([m.name for m in tar.getmembers()])
    print([m.name for m in tar if m.isfile()])

print(tarfile.USTAR_FORMAT, tarfile.GNU_FORMAT, tarfile.PAX_FORMAT)
print(tarfile.REGULAR_TYPES != 0)
print(tarfile.TarInfo("x").type)
print(tarfile.TarInfo("x").size)
print(tarfile.TarInfo("x").isfile())
print(tarfile.TarInfo("x").isdir())
print(tarfile.TarError.__name__)
try:
    tarfile.open(fileobj=io.BytesIO(b"not a tar"))
except tarfile.TarError as exc:
    print(type(exc).__name__)
with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
    names = tar.getnames()
    print(names == ["a.txt", "dir/b.txt"])
    print(tar.getmember("a.txt").uid, tar.getmember("a.txt").uname)

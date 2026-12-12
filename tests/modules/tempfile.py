import os
import shutil
import tempfile

with tempfile.TemporaryDirectory() as directory:
    print(os.path.isdir(directory))
    print(os.path.basename(directory).startswith("tmp"))
print(os.path.exists(directory))

with tempfile.TemporaryFile() as handle:
    print(handle.write(b"abc"))
    handle.seek(0)
    print(handle.read())
    print(handle.name if hasattr(handle, "name") else "no name")

with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as handle:
    handle.write("text")
    handle.seek(0)
    print(handle.read())

with tempfile.SpooledTemporaryFile(max_size=8) as handle:
    handle.write(b"abc")
    print(handle._rolled if hasattr(handle, "_rolled") else "no rolled")
    handle.write(b"0123456789")
    print(handle._rolled if hasattr(handle, "_rolled") else "no rolled")
    handle.seek(0)
    print(handle.read())

with tempfile.NamedTemporaryFile(delete=False) as handle:
    name = handle.name
    handle.write(b"named")
    print(os.path.exists(name))
print(os.path.exists(name))
print(open(name, "rb").read())
os.unlink(name)

fd, path = tempfile.mkstemp()
os.write(fd, b"mkstemp")
os.close(fd)
print(open(path, "rb").read())
os.unlink(path)

path = tempfile.mkdtemp()
print(os.path.isdir(path))
shutil.rmtree(path)

print(tempfile.gettempdir().startswith("/"))
print(tempfile.gettempprefix() == "tmp")
print(tempfile.tempdir)
tempfile.tempdir = "/tmp"
print(tempfile.tempdir)
tempfile.tempdir = None
print(tempfile.gettempdir() == "/tmp")

with tempfile.TemporaryDirectory(prefix="pre", suffix=".sfx") as directory:
    base = os.path.basename(directory)
    print(base.startswith("pre"), base.endswith(".sfx"))

with tempfile.NamedTemporaryFile(mode="w+", encoding="utf-8", suffix=".txt") as handle:
    print(handle.name.endswith(".txt"))
    handle.write("data")
    handle.seek(0)
    print(handle.read())

print(tempfile.NamedTemporaryFile.__name__)
print(tempfile.TemporaryDirectory.__name__)
print(callable(tempfile.TemporaryDirectory))

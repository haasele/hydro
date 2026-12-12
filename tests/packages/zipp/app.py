import io
import zipfile

import zipp

buffer = io.BytesIO()
with zipfile.ZipFile(buffer, "w") as archive:
    archive.writestr("root.txt", "root")
    archive.writestr("dir/a.txt", "alpha")
    archive.writestr("dir/b.py", "print('b')")
buffer.seek(0)

root = zipp.Path(zipfile.ZipFile(buffer))
print("names", sorted(child.name for child in root.iterdir()))
print("read", root.joinpath("dir/a.txt").read_text())
print("glob", sorted(path.name for path in root.glob("dir/*.py")))
print("exists", root.joinpath("root.txt").exists(), root.joinpath("missing").exists())
print("suffix", root.joinpath("dir/b.py").suffix)
print("is_file", root.joinpath("dir/a.txt").is_file())

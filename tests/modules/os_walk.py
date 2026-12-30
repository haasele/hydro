import os
import tempfile
from pathlib import Path


def show(root, walk):
    for directory, dirs, files in walk:
        print(os.path.relpath(directory, root), sorted(dirs), sorted(files))


with tempfile.TemporaryDirectory() as root:
    base = Path(root)
    (base / "a" / "deep").mkdir(parents=True)
    (base / ".hidden" / "inner").mkdir(parents=True)
    (base / "b").mkdir()
    for name in ["top.txt", "a/one.txt", "a/deep/two.txt", ".hidden/three.txt"]:
        (base / name).write_text("x")
    os.symlink(base / "a", base / "link")

    # Editing the list in place prunes the walk and sets its order.
    seen = []
    for directory, dirs, files in os.walk(base):
        dirs[:] = sorted((d for d in dirs if not d.startswith(".")), reverse=True)
        seen.append((os.path.relpath(directory, root), list(dirs), sorted(files)))
    print(seen)

    print(sorted(os.path.relpath(d, root) for d, _, _ in os.walk(root)))
    print(sorted(os.path.relpath(d, root) for d, _, _ in os.walk(root, followlinks=True)))
    order = [os.path.relpath(d, root) for d, _, _ in os.walk(base / "a", topdown=False)]
    print(order)
    show(root, os.walk(str(base / "b")))
    print([(type(d), names, files) for d, names, files in os.walk(os.fsencode(base / "a"))][1][1:])

    directory, dirs, files = next(os.walk(base / "a"))
    print(dirs, files)

    errors = []
    print(list(os.walk(base / "missing", onerror=errors.append)))
    print([type(error).__name__ for error in errors])
    print(list(os.walk(base / "missing")))
    try:
        os.walk(3).__next__()
    except TypeError:
        print("TypeError")

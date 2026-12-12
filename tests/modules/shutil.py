import os
import shutil
import tempfile

root = tempfile.mkdtemp()
try:
    src = os.path.join(root, "src.txt")
    with open(src, "w", encoding="utf-8") as handle:
        handle.write("hello")
    dst = os.path.join(root, "dst.txt")
    print(shutil.copyfile(src, dst) == dst, open(dst).read())
    dst2 = os.path.join(root, "dst2.txt")
    print(shutil.copy(src, dst2) == dst2, open(dst2).read())
    dst3 = os.path.join(root, "dst3.txt")
    print(shutil.copy2(src, dst3) == dst3, open(dst3).read())
    print(shutil.copymode(src, dst))

    tree = os.path.join(root, "tree")
    shutil.copytree(root, tree, ignore=shutil.ignore_patterns("tree", "dst*"))
    print(os.path.isdir(tree), os.path.exists(os.path.join(tree, "src.txt")))
    shutil.rmtree(tree)
    print(os.path.exists(tree))

    moved = os.path.join(root, "moved.txt")
    shutil.move(dst, moved)
    print(os.path.exists(dst), open(moved).read())

    usage = shutil.disk_usage(root)
    print(usage.total > 0, usage.free >= 0, usage.used >= 0)

    print(shutil.which("/bin/echo"))
    print(shutil.which("definitely-not-a-command-xyz"))
    print(shutil.get_terminal_size().columns >= 1)
    print(shutil.os is os)
    print(shutil.rmtree.__name__)
    print(shutil.copyfileobj is not None)
finally:
    shutil.rmtree(root, ignore_errors=True)

try:
    shutil.copyfile("/definitely/not/here", "/tmp/x")
except FileNotFoundError as exc:
    print(type(exc).__name__)
try:
    shutil.rmtree("/definitely/not/here")
except FileNotFoundError as exc:
    print(type(exc).__name__)
try:
    shutil.copytree("/definitely/not/here", "/tmp/x")
except FileNotFoundError as exc:
    print(type(exc).__name__)
print(shutil.Error.__name__, shutil.SameFileError.__name__)
print(shutil.ignore_patterns("*.tmp")("d", ["a.tmp", "b.txt"]))
print(shutil.make_archive is not None)

import glob
import os
import tempfile

print(glob.has_magic("*"), glob.has_magic("?"), glob.has_magic("["), glob.has_magic("a"))
print(glob.escape("a*b?c[d]"))
print(glob.escape("plain"))

with tempfile.TemporaryDirectory() as root:
    for name in ["a.txt", "b.py", "c.txt", "d.dat"]:
        with open(os.path.join(root, name), "w") as handle:
            handle.write(name)
    os.mkdir(os.path.join(root, "sub"))
    with open(os.path.join(root, "sub", "e.txt"), "w") as handle:
        handle.write("e")

    def names(pattern, **kwargs):
        return sorted(os.path.basename(p) for p in glob.glob(os.path.join(root, pattern), **kwargs))

    print(names("*.txt"))
    print(names("*"))
    print(names("?.txt"))
    print(names("[ab].*"))
    print(names("[!a].*"))
    print(names("sub/*.txt"))
    print(names("none*"))
    print(names("**/*.txt", recursive=True))
    print(names("**", recursive=True))
    print(sorted(os.path.basename(p) for p in glob.iglob(os.path.join(root, "*.txt"))))
    print(glob.escape(os.path.join(root, "a*")).endswith("a[*]"))
    print(names("a*"))

print(glob.glob("/definitely/not/a/path/*"))
print(list(glob.iglob("/definitely/not/a/path/*")))
print(glob.glob("/", root_dir="/"))
print(glob.glob("*", root_dir="/") != [])
print(glob.glob("a*"))
print(glob.glob.__name__, glob.iglob.__name__)
print(glob.os is os)

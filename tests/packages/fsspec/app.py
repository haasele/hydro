import fsspec

filesystem = fsspec.filesystem("memory")
filesystem.pipe("/alpha.txt", b"hello")
with filesystem.open("/beta.txt", "w") as handle:
    handle.write("world")
print("ls", sorted(filesystem.ls("/", detail=False)))
print("cat", filesystem.cat("/alpha.txt"))
print("isdir", filesystem.isdir("/"))
filesystem.mkdir("/dir")
filesystem.pipe("/dir/nested.txt", b"nested")
print("walk", sorted(filesystem.find("/")))
with filesystem.open("/beta.txt") as handle:
    print("read", handle.read())
print("exists", filesystem.exists("/alpha.txt"), filesystem.exists("/missing"))

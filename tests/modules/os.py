import os

print(os.sep, os.altsep, os.curdir, os.pardir, os.linesep == "\n")
print(os.name, os.path.sep == "/")
print(isinstance(os.getcwd(), str))
print(os.getpid() > 0, os.getppid() >= 0)
print(os.urandom(4).__len__())
print(os.cpu_count() >= 1)
print(os.path.exists("/"))
print(os.listdir("/") != [])
print(sorted(k for k in os.environ if k == "PATH"))
print(os.environ.get("DEFINITELY_NOT_SET", "default"))
print(os.devnull)
print(os.path.join("a", "b"))
print(os.getenv("DEFINITELY_NOT_SET", "fallback"))
print(os.fspath("x"))
print(os.fsdecode(b"x"), os.fsencode("x"))
print(os.stat("/").st_mode > 0 if hasattr(os.stat("/"), "st_mode") else "no mode")
print(os.access("/", os.R_OK))
print(os.path.isdir("/"), os.path.isfile("/"))
print(os.path.split("/a/b"))
print(os.sep.join(["a", "b"]))
print(os.SEEK_SET, os.SEEK_CUR, os.SEEK_END)
print(os.R_OK, os.W_OK, os.X_OK)
print(os.F_OK)
print(os.EX_OK if hasattr(os, "EX_OK") else "no EX_OK")
print(isinstance(os.environ, dict))
print(os.PathLike.__name__)


class P:
    def __fspath__(self):
        return "pathlike"


print(os.fspath(P()), os.fsdecode(P()))
try:
    os.stat("/definitely/not/here")
except FileNotFoundError as exc:
    print(type(exc).__name__)
try:
    os.environ["DEFINITELY_NOT_SET"]
except KeyError as exc:
    print(type(exc).__name__)
print(os.getcwd() == os.getcwdb().decode())
print(os.path.abspath(".").endswith("/.") is False)
print(os.get_terminal_size is not None)
print(os.pipe is not None)
print(os.close.__name__)

import contextlib
import io


@contextlib.contextmanager
def tagged(name):
    print("enter", name)
    try:
        yield name.upper()
    finally:
        print("exit", name)


with tagged("a") as value:
    print("body", value)

with contextlib.suppress(ValueError):
    raise ValueError("hidden")
with contextlib.suppress(ValueError):
    print("no error")

buf = io.StringIO()
with contextlib.redirect_stdout(buf):
    print("captured")
print(repr(buf.getvalue()))

buf2 = io.StringIO()
with contextlib.redirect_stderr(buf2):
    print("err", file=__import__("sys").stderr)
print(repr(buf2.getvalue()))


class Resource:
    def __init__(self):
        self.closed = False

    def close(self):
        self.closed = True


r = Resource()
with contextlib.closing(r) as same:
    print(same is r, r.closed)
print(r.closed)

order = []
with contextlib.ExitStack() as stack:
    stack.callback(order.append, "first")
    stack.callback(order.append, "second")
    stack.push(lambda *a: order.append("pushed"))
print(order)

with contextlib.nullcontext("x") as v:
    print(v)
with contextlib.nullcontext() as v:
    print(v)

ctx = contextlib.suppress(KeyError)
print(ctx.__class__.__name__)

with contextlib.suppress(TypeError, ValueError):
    raise TypeError("t")


def failing():
    with tagged("f"):
        raise RuntimeError("boom")


try:
    failing()
except RuntimeError as exc:
    print(type(exc).__name__, str(exc))


@contextlib.contextmanager
def maybe(flag):
    if not flag:
        yield None
        return
    yield "yes"


with maybe(False) as v:
    print(v)
with maybe(True) as v:
    print(v)

print(contextlib.AbstractContextManager.__name__)
print(contextlib.ExitStack().close() is None)

try:
    with contextlib.suppress():
        raise ValueError("not suppressed")
except ValueError as exc:
    print("raised", str(exc))

# `await f(...)` runs the body on the awaiting coroutine's stack: results,
# exceptions, cancellation, interleaving and introspection match CPython.
import asyncio, sys, traceback, contextvars, inspect

def show(tag, *v): print(tag, *v)

class Base:
    async def f(self, a, b=2, *c, k=5, **kw): return ("base", a, b, c, k, sorted(kw))
class D(Base):
    async def f(self, a, b=3, *c, k=6, **kw):
        r = await super().f(a, b, *c, k=k, **kw)
        return ("derived",) + r

def local():
    class L(Base):
        async def f(self, *a): 
            await asyncio.sleep(0)
            return await super().f(*a)
    return L()

async def stop(): raise StopIteration(3)
async def err(n):
    if n == 0: raise ValueError("deep")
    await err(n - 1)
async def ident(x): return x
async def slow(x):
    await asyncio.sleep(0.001); return x
async def nest(n):
    if n == 0:
        await asyncio.sleep(0); return 0
    return 1 + await nest(n - 1)
async def ctx_inner():
    try: raise KeyError("inner")
    except KeyError: await asyncio.sleep(0); return repr(sys.exc_info()[1])
async def bare():
    raise
async def fin(log):
    try: await asyncio.sleep(10)
    except asyncio.CancelledError: log.append("cancel"); raise
    finally:
        await asyncio.sleep(0); log.append("fin")
async def outer(log):
    try: await fin(log)
    finally: log.append("outer")
async def agen(n):
    for i in range(n):
        yield await slow(i)
class CM:
    async def __aenter__(self): await asyncio.sleep(0); return "cm"
    async def __aexit__(self, t, v, tb): await asyncio.sleep(0); return t is ValueError
class Aw:
    def __await__(self): yield from asyncio.sleep(0).__await__(); return "aw"
async def ret_aw(): return Aw()
async def closing(log):
    try: await asyncio.sleep(5)
    except GeneratorExit: log.append("gexit"); raise
async def closing_outer(log): await closing(log)
v = contextvars.ContextVar("v", default=0)
async def setv(x): v.set(x); await asyncio.sleep(0); return v.get()
def sync_returns(coro): return coro
def makes_task(): return asyncio.ensure_future(slow("t"))
async def interleave(name, n, out):
    for i in range(n): out.append((name, await step(name, i)))
async def step(name, i):
    await asyncio.sleep(0); return i
async def noargs(): return 1

async def main():
    show("d", await D().f(1), await D().f(1, 2, 3, k=7, z=1))
    show("local", await local().f(1, 9))
    for f in (stop, noargs):
        try: show("r", await f())
        except RuntimeError as e: show("stop", e, repr(e.__cause__))
    try: await err(3)
    except ValueError as e:
        show("tb", [(f.name, f.lineno) for f in traceback.extract_tb(e.__traceback__)])
    for bad in (lambda: ident(), lambda: ident(1, 2)):
        try: await bad()
        except TypeError as e: show("type", e)
    try: await ident()
    except TypeError as e: show("type", e)
    try: await D().f()
    except TypeError as e: show("type", e)
    show("nest", await nest(50), await nest(400))
    try: await nest(100000)
    except RecursionError as e: show("rec", type(e).__name__)
    try: raise OSError("outer")
    except OSError:
        show("ctx", await ctx_inner(), repr(sys.exc_info()[1]))
        try: await bare()
        except OSError as e: show("bare", e)
        try: await err(0)
        except ValueError as e: show("context", repr(e.__context__))
    show("after", sys.exc_info()[1])
    log = []
    t = asyncio.create_task(outer(log)); await asyncio.sleep(0.001); t.cancel()
    try: await t
    except asyncio.CancelledError: log.append("main")
    show("cancel", log)
    show("agen", [x async for x in agen(4)], [await ident(i) for i in range(3)], sum([x async for x in agen(3)]))
    async with CM() as c: show("cm", c); raise ValueError
    show("aw", await (await ret_aw()))
    log = []; c = closing_outer(log); c.send(None); c.close(); show("close", log)
    show("ctxvar", await asyncio.gather(setv(1), setv(2)), v.get())
    show("sync", await sync_returns(slow(4)), await makes_task())
    out = []; await asyncio.gather(interleave("a", 3, out), interleave("b", 3, out)); show("inter", out)
    fn = ident; m = D().f; show("val", await fn(3), await m(4))
    try: await asyncio.wait_for(outer(log), 0.002)
    except TimeoutError: show("timeout", log)
    await graph()
    fr = await frames(); show("frames", fr)
    c = ident(1); show("coro", inspect.iscoroutine(c), await c)
    try: await 3
    except TypeError as e: show("notaw", e)
    async def clos(x, y=v): return (x, y is v, fn is ident)
    show("clos", await clos(1), await (lambda q: ident(q))(5))
    async with asyncio.TaskGroup() as tg:
        ts = [tg.create_task(step("x", i)) for i in range(3)]
    show("tg", [t.result() for t in ts])
    inst = D(); inst.f = ident; show("shadow", await inst.f("s"))
    for o in (D(), Base(), D()): show("poly", (await o.f(1))[0])
async def g_inner(ev): await ev.wait()
async def g_mid(ev): await g_inner(ev)
async def graph():
    ev = asyncio.Event(); t = asyncio.create_task(g_mid(ev)); await asyncio.sleep(0)
    names = [e.frame.f_code.co_name for e in asyncio.capture_call_graph(t).call_stack]
    c = t.get_coro(); inner = c.cr_await
    show("graph", [n for n in names if n != "wait"], c.cr_frame.f_code.co_name, inner.cr_frame.f_code.co_name, inner.__name__)
    ev.set(); await t; show("graph done", c.cr_await, c.cr_frame)
async def frames():
    f = sys._getframe(); r = []
    while f and len(r) < 2: r.append(f.f_code.co_name); f = f.f_back
    return r
asyncio.run(main())
# many suspended tasks with nested awaits, several times: no depth leak
async def many():
    for _ in range(3):
        r = await asyncio.gather(*(nest(3) for _ in range(3000))); show("many", sum(r))
    show("still", await nest(200))
asyncio.run(many())

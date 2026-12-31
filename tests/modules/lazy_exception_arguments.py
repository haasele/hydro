"""Exception arguments are rendered only when asked for; ABC registration."""
class R:
    def __repr__(self): print("repr called"); return "R()"
    def __str__(self): print("str called"); return "R"
def g():
    return R()
    yield
it = g()
try: next(it)
except StopIteration as e: print("caught", type(e.value).__name__)
def h():
    r = yield from g()
    print(type(r).__name__)
    yield 1
list(h())
async def c(): return R()
try: c().send(None)
except StopIteration as e: x = e
print("made"); print(repr(x)); print(str(x))
try: raise ValueError(R())
except ValueError as e: print("caught"); y = e
print("later"); print(e if False else repr(y)); 
for t in (ValueError, KeyError, StopIteration, SystemExit, RuntimeError, AssertionError):
    z = t(R()); print(t.__name__, "made"); print(repr(z)); print(str(z)); print(len(z.args), type(z.args[0]).__name__)
l = [1]; z = ValueError(l); l.append(2); print(z, repr(z), z.args)
import abc, collections.abc as ca
class A(abc.ABC): pass
class P: pass
class Q(P): pass
print(isinstance(Q(), A)); A.register(P); print(isinstance(Q(), A), issubclass(Q, A), isinstance(3, A))
class B1(A): pass
class C1: pass
B1.register(C1); print(isinstance(C1(), A), isinstance(C1(), B1), isinstance(P(), B1))
A.register(int); print(isinstance(3, A), isinstance(True, A), isinstance("", A), isinstance([], ca.Sequence), isinstance({}, ca.Sequence))

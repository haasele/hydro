"""Call-site caches, global cells and set algebra keep CPython semantics.

Every helper below is one attribute, method or global site that several
receivers share, while classes, instances and modules change underneath it.
"""

# receivers of different classes at one site
class P:
    k = 7

    def __init__(s, a):
        s.a = a

    def m(s):
        return ('P.m', s.a)

    def n(s, x=1):
        return x

class Q(P):

    def m(s):
        return ('Q.m',) + super().m()

class S:
    __slots__ = ('a', 'b')

class SD(S):
    pass

def get(o):
    return o.a

def call(o):
    return o.m()

def put(o, v):
    o.a = v

def tryit(f, *a):
    try:
        return f(*a)
    except Exception as e:
        return type(e).__name__ + ': ' + str(e)
p, q = (P(1), Q(2))
print([get(p) for _ in range(3)], [get(x) for x in (p, q, p, q)], [call(x) for x in (p, p, q, q, p)])

# shadowing by instance attribute after caching
for _ in range(3):
    call(p)
p.m = lambda: 'shadow'
print(call(p), call(P(5)))
del p.m
print(call(p))

# class mutation: replace method, add property over data
P.m = lambda s: ('new',)
print(call(p))
P.a = property(lambda s: 'prop', lambda s, v: s.__dict__.__setitem__('seen', v))
print(get(p))
put(p, 9)
print(p.__dict__)
del P.a
print(get(p))

# delete / missing / reinsertion order
r = P(1)
put(r, 2)
r.z = 3
del r.a
print(tryit(get, r))
put(r, 4)
print(r.__dict__, get(r))
r.__dict__['a'] = 5
print(get(r))
put(r, 6)
print(r.__dict__['a'], vars(r))

# slots
s = S()
print(tryit(get, s))
put(s, 1)
put(s, 2)
print(get(s))
t = SD()
put(t, 3)
t.c = 1
print(get(t), t.__dict__)
print(tryit(setattr, s, 'zz', 1))

# __class__ assignment
class A:

    def __init__(s):
        s.x = 1
        s.a = 'A.a'

class B:

    def __init__(s):
        s.a = 'B.a'
        s.x = 2
a, b = (A(), B())
print(get(a), get(b))
a.__class__ = B
print(get(a), get(b), get(B()))
put(a, 0)
print(a.__dict__)

# hooks
class G:

    def __getattr__(s, n):
        return 'ga:' + n

    def __setattr__(s, n, v):
        object.__setattr__(s, n, ('w', v))
g = G()
print(get(g))
put(g, 1)
print(get(g), tryit(call, g))

class H(P):

    def __getattribute__(s, n):
        return 'gab' if n == 'a' else object.__getattribute__(s, n)
print(get(H(1)), get(q))

# code replacement, defaults, arity, recursion
def f1(s):
    return 'f1'

class C:

    def m(s):
        return 'C.m'
c = C()
print(call(c), call(c))
C.m.__code__ = f1.__code__
print(call(c))

class D:

    def m(s, x):
        return x
print(tryit(call, D()))
d = P(1)
print(d.n(), d.n(5), d.n(x=6))

class R:

    def m(s):
        return s.m()
print(tryit(call, R()))

# unpack order
class L:

    def __setattr__(s, n, v):
        print('set', n, v)
        object.__setattr__(s, n, v)
l = L()
l.a, l.b = (1, 2)
l.a, l.b = (l.b, l.a)
x = [0, 0]
i = 0
i, x[i], l.c = (1, 5, i)
print(i, x, l.c)

def boom():
    raise ValueError('boom')
print(tryit(lambda: exec('l.a, l.b = 1, boom()', globals())))

# many attributes, garbage
class W:
    pass
w = W()
for n in range(10):
    setattr(w, 'a%d' % n, n)
w.a = 1
print(get(w), len(w.__dict__))
import gc

def churn():
    t = 0
    for i in range(30000):
        o = P([i])
        o.a = [i, i]
        t += o.a[1] + get(o)[0]
    gc.collect()
    return t
print(churn())
import threading

def work(res, k):
    n = 0
    for i in range(3000):
        o = (P, Q, A, B)[(i + k) % 4](*([i] if (i + k) % 4 < 2 else []))
        put(o, i)
        n += get(o)
    res.append(n)
res = []
ts = [threading.Thread(target=work, args=(res, k)) for k in range(4)]
[t.start() for t in ts]
[t.join() for t in ts]
print(res)

# instances with more attributes than the inline shape holds
class Big:
    kind = 'class'

    def __init__(s, n):
        for i in range(n):
            setattr(s, 'f%d' % i, i)
        s.a = n
        s.b = 0

    def m(s):
        s.b += 1
        return ('Big.m', s.b)

def bump(o):
    o.b = o.b + 1
    return o.b
bs = [Big(n) for n in (0, 3, 6, 9, 30)]
print([[get(o), bump(o), call(o), bump(o)] for o in bs for _ in range(3)])
o = bs[3]
o.m = lambda: 'shadow'
print(call(o), call(bs[4]))
del o.m
print(call(o))
del o.a
print(tryit(get, o), get(bs[4]))
put(o, 'back')
print(get(o), list(o.__dict__)[-2:])
o.__dict__['a'] = 'viadict'
print(get(o))
put(o, 1)
print(o.__dict__['a'])
Big.a = property(lambda s: 'prop')
print([get(o) for o in bs], tryit(put, bs[4], 1))
del Big.a
print([get(o) for o in bs])
del bs[4].f0
print(get(bs[4]), bump(bs[4]), call(bs[4]))

class Big2(Big):

    def m(s):
        return 'Big2.m'
bs[4].__class__ = Big2
print(call(bs[4]), get(bs[4]))

class BL(list):
    pass
y = BL([1])
for n in range(9):
    setattr(y, 'f%d' % n, n)
y.a = 5
print(get(y), get(y), y)
put(y, 6)
print(get(y), len(y))

# native receivers at one call site
from collections import deque
import io

def app(o, x):
    return o.append(x)

def pop(o):
    return o.pop()

def wr(o, x):
    return o.write(x)

def gt(o, k):
    return o.get(k)

class DA(deque):

    def append(s, x):
        super().append(('da', x))

class LA(list):
    pass

class Own:

    def append(s, x):
        return ('own', x)
L, Dq, Sub, La = ([], deque(), DA(), LA())
for i in range(4):
    print([app(o, i) for o in (L, L, Dq, Dq, Sub, La, Own(), bytearray(b''))])
print(L, Dq, Sub, La, [pop(o) for o in (L, Dq, Sub, La)], [tryit(pop, o) for o in (deque(), [], {1})], tryit(app, (), 1), tryit(app, 5, 1))
for i in range(3):
    print([tryit(wr, o, x) for o, x in ((io.BytesIO(), b'ab'), (io.StringIO(), 'xyz'), (io.BytesIO(), 's'), (io.StringIO(), b's'))])
print([tryit(gt, o, 1) for o in ({1: 2}, {}, dict(a=1), Own(), [])])
deque_append_unbounded = deque(maxlen=2)
for i in range(5):
    app(deque_append_unbounded, i)
print(deque_append_unbounded, (3 + 4j).real, (3 + 4j).imag, tryit(lambda: (3 + 4j).foo))

# module globals
gv = 1

def rg():
    return gv

def lz():
    return later
print([rg() for _ in range(3)], tryit(lz), tryit(lz))
gv = 2
print(rg())
later = 5
print(lz())
del gv
print(tryit(rg))
gv = 3
print(rg(), rg())
globals()['gv'] = 4
print(rg())
globals()['fresh'] = 1
g_ = globals()
g_['gv'] = 5
print(rg())
del g_['gv']
print(tryit(rg))
gv = 6
print(rg())

def setg():
    global gv
    gv = 'set'
setg()
print(rg())

# methods that need binding
class Bm:

    def d(s, a, b=2, *c):
        return (a, b, c)

    def g(s, n):
        for i in range(n):
            yield i

    async def co(s, v=1):
        return ('co', v, type(s).__name__)

    def cl(s):
        return [s.d(i) for i in range(2)]

class Bn(Bm):

    async def co(s, v=5):
        return ('bn', await super().co(v))

    def d(s, *a):
        return ('bn',) + super().d(*a)

def run(c):
    try:
        c.send(None)
    except StopIteration as e:
        return e.value

def cd1(o):
    return o.d(1)

def cd4(o):
    return o.d(1, 3, 4, 5)

def cg_(o):
    return list(o.g(3))

def cc(o):
    return run(o.co())
for o in (Bm(), Bm(), Bn(), Bn(), Bm()):
    print(cd1(o), cd4(o), cg_(o), cc(o), o.cl(), tryit(lambda: o.d()))

class Rec:

    def r(s, n=0):
        return s.r(n + 1)
print(tryit(lambda: Rec().r()))

def deep(n):
    yield (0 if n == 0 else sum(deep(n - 1)) + 1)
print(sum(deep(50)), tryit(lambda: sum(deep(100000))))

# random generators, set algebra and overridden module functions
import random, math, builtins
rr = random.Random(5)

def rc(r, seq):
    return (r.choice(seq), r.randint(1, 9), r.randrange(5), r.randrange(2, 20, 3), r.getrandbits(9), r.random())
print([rc(rr, x) for x in ('abc', [1, 2, 3], (4, 5), 'xyz')], tryit(lambda: rc(rr, [])), tryit(lambda: rr.choice(5)))
print(rc(rr, 'abc'))
A, B, C = ({1, 2, 'x', None, True}, {2, 'x', 3.0, (1,)}, {3, 4, 'x', 'y'})

def so(a, b):
    return [sorted(map(repr, z)) for z in (a & b, a | b, a - b, a ^ b)]
print(so(A, B), so(B, C), so(C, A), so(C, set()), so(frozenset(C), A), type(frozenset(C) & frozenset(C)), len(C | C))
D = set(range(50))
D -= set(range(0, 50, 2))
D.discard(7)
D |= {'q'}
print(so(D, set(range(20))), list(set(range(30)) & set(range(10, 40))), D == set(D), 7 in D | {7}, 7 in D)

def ln(x):
    return (len(x), math.sqrt(16.0))
print(ln('abc'))
random.foo = 1
print(ln([1]))
ol, osq = (builtins.len, math.sqrt)
builtins.len = lambda x: 'L'
print(ln([1]))
builtins.len = ol
print(ln([1]))
math.sqrt = lambda x: 'S'
print(ln([1]))
math.sqrt = osq
print(ln([1]))

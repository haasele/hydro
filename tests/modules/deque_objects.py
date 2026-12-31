"""Deques as objects: subclasses, `maxlen`, copies and reference cycles."""
from collections import deque
import copy, pickle
class D(deque):
    def __init__(self, *a): super().__init__(*a); self.tag = 1
class E(Exception, ): pass
d = deque([1, 2, 3], 3); d.append(4); print(d, len(d), bool(d), d.maxlen)
e = D([1]); e.append(2); e.appendleft(0); print(e, e.tag, vars(e), dir(e)[-1], e == deque([0, 1, 2]))
print(copy.copy(e), copy.deepcopy(d), pickle.loads(pickle.dumps(d)))
print(e.popleft(), e.pop(), list(e), list(reversed(e)))
try: deque().pop()
except IndexError as x: print(x)
f = deque.__new__(deque); print(f, len(f), bool(f)); f.append(1); print(f)
d.__init__([9]); print(d, d.maxlen)
d.clear(); print(bool(d), d)
x = deque(); x.append(x); print(x)
q = [deque([i]) for i in range(1000)]; print(sum(i[0] for i in q))
class B(deque):
    def __len__(self): return 0
b = B([1]); print(bool(b), len(b), deque.__len__(b))
for v in (deque([1], 2), D([1])):
    try: v.maxlen = 3
    except AttributeError as x: print(x)
    try: del v.maxlen
    except AttributeError as x: print(x)
class M(deque): maxlen = 7
print(M([1]).maxlen, getattr(deque([1], 2), "maxlen"), hasattr(deque, "maxlen"), "maxlen" in dir(deque()))
import asyncio
l = asyncio.Lock(); print(sorted(vars(l)), sorted(vars(asyncio.Event())))

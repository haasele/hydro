import collections

print(collections.Counter("abracadabra"))
print(collections.Counter(["a", "b", "a"]).most_common())
print(collections.Counter(a=3, b=1).most_common(1))
counter = collections.Counter("aab")
counter.update("abc")
print(counter)
counter.subtract("a")
print(counter)
print(counter.total())
print(counter["z"], counter.get("a"))
print(sorted(counter.elements()))
print(collections.Counter("aab") + collections.Counter("abb"))
print(collections.Counter("aab") - collections.Counter("abb"))
print(collections.Counter("ab") & collections.Counter("bc"))
print(collections.Counter("ab") | collections.Counter("bc"))
print(collections.Counter("ab") == collections.Counter("ba"))
print(list(collections.Counter("aab").items()))

dd = collections.defaultdict(list)
dd["x"].append(1)
dd["x"].append(2)
print(dict(dd), dd.default_factory)
dd2 = collections.defaultdict(int)
print(dd2["missing"], dict(dd2))

od = collections.OrderedDict([("b", 2), ("a", 1)])
od["c"] = 3
print(od)
print(list(od), list(od.items()), list(reversed(od)))
od.move_to_end("b")
print(list(od))
od.move_to_end("b", last=False)
print(list(od))
print(od.popitem())
print(od.popitem(last=False))
od.update({"z": 9})
print(od)

dq = collections.deque([1, 2, 3], maxlen=4)
dq.append(4)
dq.append(5)
print(dq)
dq.appendleft(0)
print(dq)
print(dq.popleft(), dq.pop(), list(dq))
dq.extend([7, 8])
dq.extendleft([6])
print(dq)
dq.rotate(1)
print(dq)
dq.rotate(-1)
print(dq)
print(dq.count(7), dq.index(8) if 8 in dq else -1)
dq.remove(6)
print(dq)
dq.clear()
print(dq, dq.maxlen)
dq2 = collections.deque([1, 2, 3])
dq2.reverse()
print(dq2)
print(repr(collections.deque([], maxlen=2)))

Point = collections.namedtuple("Point", "x y")
p = Point(1, 2)
print(p, p.x, p.y, p[0], p._fields)
print(p._replace(x=9))
print(p._asdict())
print(Point._make([3, 4]))
print(Point(*[5, 6]))
print(tuple(p), list(p))

defaults = collections.namedtuple("D", ["a", "b"], defaults=[0])
print(defaults(1), defaults(1, 2))

cm = collections.ChainMap({"a": 1}, {"b": 2, "a": 9})
print(cm["a"], cm["b"], len(cm), list(cm.keys()))
print(dict(cm))
print(dict(cm.new_child({"c": 3})))
print(cm.maps)
cm["d"] = 4
print(dict(cm))
print(dict(cm.parents))

print(isinstance(collections.deque(), collections.abc.Sequence) if hasattr(collections, "abc") else "no abc")
try:
    collections.namedtuple("Bad", "x y")(1)
except TypeError as exc:
    print(type(exc).__name__)
try:
    collections.deque([1], maxlen=-1)
except ValueError as exc:
    print(type(exc).__name__)
try:
    collections.Counter()["x"] + None
except TypeError as exc:
    print(type(exc).__name__)

# Queue use: `popleft` leaves dead front slots that every other operation must
# fold away transparently (len/bool/index/iteration/extend/rotate/pickling).
q = collections.deque()
for i in range(300):
    q.append(i)
popped = [q.popleft() for _ in range(150)]
print(popped[0], popped[-1], len(q), bool(q), q[0], q[-1], list(q)[:3], 149 in q, 150 in q)
q.append(300)
q.appendleft(-1)
print(len(q), q[0], q[1], q[-1], sum(q))
for _ in range(100):
    q.popleft()
    q.append(0)
q.extend([7, 8])
q.rotate(2)
print(len(q), q[0], q[1], list(q)[-4:], q.count(0), list(reversed(q))[:3])
while q:
    q.popleft()
print(len(q), bool(q))
try:
    q.popleft()
except IndexError as exc:
    print(type(exc).__name__)
bounded = collections.deque(maxlen=3)
for i in range(10):
    bounded.append(i)
    if i % 4 == 3:
        bounded.popleft()
print(list(bounded), len(bounded))

# `bytearray +=` extends in place and accepts every bytes-like operand.
ba = bytearray(b"ab")
alias = ba
ba += b"cd"
ba += bytearray(b"ef")
ba += memoryview(b"gh")
ba += ba[:2]
print(ba, alias is ba, len(ba))
try:
    ba += "text"
except TypeError as exc:
    print(type(exc).__name__, len(ba))

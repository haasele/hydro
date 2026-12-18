import gc

def lits():
    return 1.5, "ab", 1.5, "ab", 0.0, -0.0, ""

a = lits()
print(a[0] is a[2], a[1] is a[3], a[4] == a[5], str(a[4]), str(a[5]), a[6] == "")

def loop(n):
    x = 1.0
    s = ""
    for i in range(n):
        x = x * 1.0000001 + 0.5
        s = "ab" + "cd"
        t = "ab"
        t += "c"            # must not corrupt the shared "ab"
        assert t == "abc" and s == "abcd"
    return round(x, 3), s, t

print(loop(1000))
print(loop(10))

# literals stay valid through many collections
keep = [(1.25, "keep")] * 3
for i in range(200):
    junk = [[i, str(i), float(i)] for _ in range(50)]
    if i % 40 == 0:
        gc.collect()
print(keep, 1.25 is keep[0][0], "keep" == keep[1][1])

def mutate():
    xs = [2.5, 2.5]
    xs[0] += 1.0
    d = {"k": 1.5}
    d["k"] += 1
    return xs, d, 2.5, 1.5

print(mutate())
print(mutate())

import threading
res = []
def worker():
    t = 0.0
    for i in range(2000):
        t += 0.25
        s = "w" + "x"
        assert s == "wx"
    res.append(t)
ths = [threading.Thread(target=worker) for _ in range(4)]
for t in ths: t.start()
for t in ths: t.join()
print(sorted(res))

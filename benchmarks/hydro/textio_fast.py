import os, tempfile, time
d = tempfile.mkdtemp(); p = os.path.join(d, "t.txt")
t = time.perf_counter()
with open(p, "w") as f:
    for i in range(80_000):
        f.write(f"line {i} with some text\n")
t1 = time.perf_counter()
n = 0
with open(p) as f:
    for line in f:
        n += len(line)
t2 = time.perf_counter()
with open(p) as f:
    lines = f.readlines()
t3 = time.perf_counter()
with open(p) as f:
    data = f.read()
t4 = time.perf_counter()
print("write", (t1-t)/80000*1e9, "readiter", (t2-t1)/80000*1e9, "readlines", (t3-t2)/80000*1e9, "read", (t4-t3)*1e3, "ms", n, len(lines), len(data))

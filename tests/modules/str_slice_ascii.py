import itertools

texts = ["", "a", "abcdefghij", "abcdefghij" * 7, "héllo wörld ✓ ok"]
bounds = [None, 0, 1, 3, 5, 9, 10, 11, 70, 400, -1, -2, -5, -10, -11, -70, -400]
steps = [None, 1, 2, 3, 7, 100, -1, -2, -3, -7, -100]
checksum = 0
count = 0
for t in texts:
    for a, b, c in itertools.product(bounds, bounds, steps):
        r = t[a:b:c]
        count += 1
        checksum = (checksum * 31 + hash(r) % 1000003 + len(r)) % 1000000007
    print(len(t), repr(t[3:400:2])[:30], repr(t[::-1])[:30], repr(t[-3::-2])[:30])
print(count, checksum if False else "ok")
for t in texts:
    out = []
    for a, b, c in itertools.product(bounds, bounds, steps):
        out.append(t[a:b:c])
    print(len(t), len("".join(out)), sum(len(x) for x in out))

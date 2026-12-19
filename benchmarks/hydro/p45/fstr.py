def fstr():
    name = "bench"
    total = 0
    for i in range(120_000):
        s = f"{name}:{i}:{i * 3:08x}-{i / 7:.3f}"
        total += len(s)
    return total

print(fstr())

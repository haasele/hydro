def slicing():
    L = list(range(1000))
    total = 0
    for i in range(100_000):
        total += len(L[i % 900:i % 900 + 50])
        total += L[i % 1000]
        total += L[-1]
    return total

print(slicing())

"""Levenshtein DP micro-benchmark: 25000 x 25000 random strings (625M cells)."""
import random
import sys


def make_pair(n: int, seed: int = 42):
    rng = random.Random(seed)
    alphabet = "abcd"
    a = "".join(rng.choice(alphabet) for _ in range(n))
    b = "".join(rng.choice(alphabet) for _ in range(n))
    return a, b


def levenshtein(a, b):
    m, n = len(a), len(b)
    if m < n:
        a, b = b, a
        m, n = n, m
    previous = list(range(n + 1))
    current = [0] * (n + 1)
    for i in range(1, m + 1):
        current[0] = i
        char_a = a[i - 1]
        for j in range(1, n + 1):
            cost = 0 if char_a == b[j - 1] else 1
            current[j] = min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + cost)
        previous, current = current, previous
    return previous[n]


if __name__ == "__main__":
    size = 25000
    args = sys.argv[1:]
    if "--size" in args:
        size = int(args[args.index("--size") + 1])
    a, b = make_pair(size)
    print(levenshtein(a, b))

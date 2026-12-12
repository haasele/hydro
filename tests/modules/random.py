import random

r = random.Random(42)
print(r.random())
print(r.getrandbits(8), r.getrandbits(0), r.getrandbits(16))
print(r.randint(1, 6))
print(r.randrange(10), r.randrange(1, 10), r.randrange(0, 10, 2))
print(r.choice("abcdef"))
print(r.choices("abc", k=5))
print(r.choices([1, 2, 3], weights=[1, 2, 3], k=5))
data = [1, 2, 3, 4, 5]
print(r.sample(data, 3))
print(r.sample(data, 0))
items = list(range(6))
r.shuffle(items)
print(items)
print(r.uniform(1, 2))
print(r.triangular(0, 1))
r2 = random.Random(42)
print(r2.random())
print(r2.getrandbits(8), r2.getrandbits(0), r2.getrandbits(16))

r.seed(1)
a = r.random()
r.seed(1)
b = r.random()
print(a == b)
state = r.getstate()
x = r.random()
r.setstate(state)
print(x == r.random())

r.seed(0)
print([r.randrange(100) for _ in range(5)])

print(random.Random(1).randbytes(4).hex())
print(len(random.Random(2).randbytes(0)))
r = random.Random(3)
print([r.random() for _ in range(3)])

try:
    random.Random(1).randint(5, 1)
except ValueError as exc:
    print(type(exc).__name__, str(exc))
try:
    random.Random(1).choice([])
except IndexError as exc:
    print(type(exc).__name__)
try:
    random.Random(1).sample([1, 2], 3)
except ValueError as exc:
    print(type(exc).__name__)
try:
    random.Random(1).uniform("a", 2)
except TypeError as exc:
    print(type(exc).__name__)
print(random.Random(1).getrandbits(1) in (0, 1))
print(random.Random(1).randrange(5, 5) if False else "skip")
print(random.Random(1).binomialvariate(10, 0.5) if hasattr(random.Random, "binomialvariate") else "no binomial")

"""Floats assigned in a for loop must stay alive across calls that collect garbage."""
import time
def work(n):
    s = 0.0
    for i in range(n): s += i * 0.5
    return s

def in_function():
    bad = 0
    for r in range(3):
        t = time.perf_counter()
        work(200000)
        t2 = time.perf_counter()
        if t2 < t: bad += 1
    return bad

def in_function_float_arith():
    bad = 0
    for r in range(3):
        t = 1.25 * (r + 3)
        work(200000)
        if t != 1.25 * (r + 3): bad += 1
    return bad

print("in function (perf_counter):", in_function())
print("in function (float arith):", in_function_float_arith())

bad = 0
for r in range(3):
    t = time.perf_counter()
    work(200000)
    t2 = time.perf_counter()
    if t2 < t: bad += 1
print("module loop (perf_counter):", bad)

bad = 0
for r in range(3):
    t = 1.25 * (r + 3)
    work(200000)
    if t != 1.25 * (r + 3): bad += 1
print("module loop (float arith):", bad)

bad = 0
r = 0
while r < 3:
    t = 1.25 * (r + 3)
    work(200000)
    if t != 1.25 * (r + 3): bad += 1
    r += 1
print("module while (float arith):", bad)

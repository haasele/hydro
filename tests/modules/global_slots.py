import sys

counter = 5
def read():
    return counter

def helper(x):
    return x + 1

def call():
    return helper(1)

print(read(), call())
counter = 6
print(read())
helper = lambda x: x + 100
print(call())
del counter
try:
    read()
except NameError as e:
    print("NameError", e)
counter = 7
print(read())
for i in range(3):
    counter = counter + i
    print(read())

class K:
    v = 1
def kv():
    return K.v
print(kv())
K.v = 2
print(kv())
K = type("K", (), {"v": 9})
print(kv())

import threading
total = 0
def spin():
    global total
    for _ in range(1000):
        total = total + 1 - 1 + read() * 0
ts = [threading.Thread(target=spin) for _ in range(4)]
for t in ts: t.start()
for t in ts: t.join()
print(total)

def many():
    return [globals()["counter"], read()]
print(many())

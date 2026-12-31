"""Threads have room for as much recursion as the main thread."""
import threading


class Node:
    def __init__(self, depth):
        self.child = Node(depth - 1) if depth else None

    def __repr__(self):
        return f"({self.child!r})" if self.child else "."

    def __eq__(self, other):
        return self.child == other.child


def direct(n):
    return 0 if n == 0 else 1 + direct(n - 1)


def by_key(n):
    return 0 if n == 0 else 1 + max([n - 1], key=by_key) - (n - 1) + (n - 1)


def generated(n):
    if n:
        yield from generated(n - 1)
    yield n


def endless():
    return endless()


def work():
    print("direct", direct(900))
    print("key", by_key(150))
    print("generator", sum(generated(200)))
    print("objects", len(repr(Node(180))), Node(180) == Node(180))
    try:
        endless()
    except RecursionError as error:
        print(error)


def run(target):
    worker = threading.Thread(target=target)
    worker.start()
    worker.join()


run(work)
# A small requested stack still runs ordinary calls.
for size in (65536, 262144, 0):
    print("was", threading.stack_size(size))
    run(lambda: print("small", direct(20), "%s" % [Node(2)]))


def nested(make, depth):
    value = 0
    for _ in range(depth):
        value = make(value)
    return len(repr(value))


for make in (lambda x: [x], lambda x: (x,), lambda x: {1: x}):
    print("repr", nested(make, 600))
    try:
        nested(make, 200_000)
    except RecursionError:
        print("too deep")

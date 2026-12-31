"""The pickler's memo keeps what it has seen alive: an address is never reused."""
import pickle


class Node:
    def __init__(self, child, name):
        self.child = child
        self.name = name


class Reduced:
    def __init__(self, value):
        self.value = value

    def __reduce__(self):
        return Reduced, (["fresh", self.value],)


def churn(count):
    return [[i] for i in range(count)][-1]


class Noisy:
    def __init__(self, value):
        self.value = value

    def __getstate__(self):
        churn(2000)
        return {"value": self.value, "copy": [self.value]}


for depth in (50, 400):
    node = None
    for index in range(depth):
        node = Node(node, f"n{index}")
    for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
        back = pickle.loads(pickle.dumps(node, protocol))
        names = 0
        while back:
            names += back.name == f"n{depth - names - 1}"
            back = back.child
        print(depth, protocol, names)

items = pickle.loads(pickle.dumps([Reduced(i) for i in range(5000)]))
print(all(item.value == ["fresh", i] for i, item in enumerate(items)))
items = pickle.loads(pickle.dumps([Noisy(i) for i in range(300)]))
print(all(item.value == i and item.copy == [i] for i, item in enumerate(items)))

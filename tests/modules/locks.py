"""Locks, conditions, semaphores and events used directly and from many threads."""
import queue
import threading
import time


def show(name, action):
    try:
        print(name, action())
    except BaseException as error:
        print(name, type(error).__name__, error)


for make in (threading.Lock, threading.RLock):
    lock = make()
    print(lock.acquire(), lock.locked(), lock.release(), lock.locked())
    print(lock.__enter__(), lock.__exit__(None, None, None))
    show("release", lock.release)
    show("exit", lambda: lock.__exit__(None, None, None))
    print(lock.acquire(False), lock.acquire(blocking=True, timeout=0.01), lock.release())


def use(lock):
    # One call site that sees several kinds of lock.
    with lock:
        return 1


kinds = [threading.Lock(), threading.RLock(), threading.Condition(),
         threading.Semaphore(2), threading.Condition(threading.Lock())]
print(sum(use(kind) for _ in range(200) for kind in kinds))


class Mine(threading.Condition):
    def __enter__(self):
        print("enter")
        return super().__enter__()


print(use(Mine()))


class Foreign:
    def __init__(self):
        self.calls = []

    def acquire(self, *args):
        self.calls.append("acquire")
        return True

    def release(self):
        self.calls.append("release")

    def locked(self):
        return False

    def __enter__(self):
        self.calls.append("enter")
        return self

    def __exit__(self, *args):
        self.calls.append(("exit", len(args)))


foreign = Foreign()
with threading.Condition(foreign):
    pass
print(foreign.calls)

condition = threading.Condition()
show("condition release", condition.release)
show("condition exit", lambda: condition.__exit__(None, None, None))
show("notify", condition.notify)
with condition:
    print(condition.wait(0.01))

try:
    with threading.Lock() as held:
        raise ValueError("inside")
except ValueError as error:
    print(error, type(held).__name__)



class Manager:
    def __init__(self, name):
        self.name = name

    def __enter__(self):
        return self.name

    def __exit__(self, kind, error, trace):
        return kind is ValueError


class Swapped(Manager):
    def __enter__(self):
        return "swapped " + self.name


def enter(manager):
    # One call site: classes change under it, and so does the method.
    with manager as name:
        raise ValueError
    return name


print([enter(m) for _ in range(3) for m in (Manager("a"), Swapped("b"))])
Manager.__enter__ = lambda self: "patched"
print(enter(Manager("a")), enter(Swapped("b")))
del Manager.__exit__
show("no exit", lambda: enter(Manager("a")))
# Contention: no update and no wakeup may be lost.
total = 0
lock = threading.Lock()


def add():
    global total
    for _ in range(5000):
        with lock:
            total += 1


workers = [threading.Thread(target=add) for _ in range(4)]
for worker in workers:
    worker.start()
for worker in workers:
    worker.join()
print(total)

turn = 0


def play(mine):
    global turn
    for _ in range(1500):
        with condition:
            while turn % 3 != mine:
                condition.wait()
            turn += 1
            condition.notify_all()


workers = [threading.Thread(target=play, args=(i,)) for i in range(3)]
for worker in workers:
    worker.start()
for worker in workers:
    worker.join()
print(turn)

small = queue.Queue(maxsize=1)
seen = []


def drain():
    while (item := small.get()) is not None:
        seen.append(item)
        small.task_done()


worker = threading.Thread(target=drain)
worker.start()
for item in range(3000):
    small.put(item)
small.join()
small.put(None)
worker.join()
print(len(seen), seen == list(range(3000)))

gate = threading.Semaphore(0)
ready = threading.Event()


def wait_gate():
    ready.set()
    for _ in range(1000):
        gate.acquire()


worker = threading.Thread(target=wait_gate)
worker.start()
print(ready.wait(30))
for _ in range(1000):
    gate.release()
worker.join()
print(gate.acquire(False), gate.acquire(timeout=0.01), gate.acquire(timeout=0))
show("semaphore", lambda: gate.acquire(False, 1))

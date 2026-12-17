"""threading.Condition: real mutual exclusion, wait/notify, wait_for, own locks."""
import threading
import time


def check(label, value):
    print(label, value)


# 1. `with cond:` excludes other threads (was a no-op in the Event-backed class).
cond = threading.Condition()
box = [0]


def bump():
    for _ in range(20000):
        with cond:
            current = box[0]
            box[0] = current + 1


threads = [threading.Thread(target=bump) for _ in range(8)]
for t in threads:
    t.start()
for t in threads:
    t.join()
check("exclusion", box[0] == 160000)

# 2. wait / notify hand-off.
cond = threading.Condition()
items = []
got = []


def consumer():
    with cond:
        while not items:
            cond.wait()
        got.append(items.pop())


worker = threading.Thread(target=consumer)
worker.start()
time.sleep(0.05)
with cond:
    items.append("payload")
    cond.notify()
worker.join()
check("handoff", got)

# 3. wait timeout returns False; the lock is held again afterwards.
cond = threading.Condition()
with cond:
    check("timeout", cond.wait(0.02))
    check("owned after wait", cond._is_owned())

# 4. wait_for with a predicate, with and without timeout.
cond = threading.Condition()
state = {"ready": False}


def setter():
    time.sleep(0.05)
    with cond:
        state["ready"] = True
        cond.notify_all()


threading.Thread(target=setter).start()
with cond:
    check("wait_for", cond.wait_for(lambda: state["ready"]))
cond = threading.Condition()
with cond:
    check("wait_for timeout", cond.wait_for(lambda: False, 0.03))

# 5. notify(n) wakes exactly n of the waiters; notify_all wakes the rest.
cond = threading.Condition()
woken = []
ready = []


def sleeper(index):
    with cond:
        ready.append(index)
        cond.wait()
        woken.append(index)


sleepers = [threading.Thread(target=sleeper, args=(i,)) for i in range(4)]
for t in sleepers:
    t.start()
while True:
    with cond:
        if len(ready) == 4:
            break
    time.sleep(0.005)
with cond:
    cond.notify(2)
time.sleep(0.1)
with cond:
    check("after notify(2)", len(woken))
    cond.notify_all()
for t in sleepers:
    t.join()
check("after notify_all", len(woken))

# 6. an explicit lock is honoured, plain Lock and RLock alike.
for factory in (threading.Lock, threading.RLock):
    lock = factory()
    cond = threading.Condition(lock)
    check("explicit lock owned before", cond._is_owned())
    with cond:
        check("explicit lock held", lock.locked())
        check("explicit lock owned", cond._is_owned())
    check("explicit lock released", lock.locked())

# 7. RLock recursion depth is restored across wait().
rlock = threading.RLock()
cond = threading.Condition(rlock)
with cond:
    with cond:
        cond.wait(0.01)
        check("depth restored", rlock._recursion_count())

# 8. using the condition without holding the lock raises like CPython.
cond = threading.Condition()
for name, call in (("wait", lambda: cond.wait(0.01)), ("notify", cond.notify), ("notify_all", cond.notify_all)):
    try:
        call()
    except RuntimeError as exc:
        check("unacquired " + name, str(exc))

# 9. acquire / release delegate to the lock.
cond = threading.Condition()
check("acquire", cond.acquire())
check("acquire nonblocking again", cond.acquire(False))
cond.release()
cond.release()

# 10. concurrent.futures relies on Condition: results are never lost.
import concurrent.futures as cf

pool = cf.ThreadPoolExecutor(8)
seen = []
for round_number in range(40):
    hits = []
    futures = [pool.submit(abs, -i) for i in range(100)]
    for index, future in enumerate(futures):
        future.add_done_callback(lambda _f: hits.append(1))
    deadline = time.time() + 5
    while len(hits) < len(futures) and time.time() < deadline:
        time.sleep(0.001)
    seen.append(len(hits))
check("callbacks", set(seen))
pool.shutdown()

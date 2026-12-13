import threading

print(threading.main_thread() is threading.current_thread())
print(threading.current_thread().name)
lock = threading.Lock()
print(lock.acquire(), lock.locked())
print(lock.acquire(blocking=False))
lock.release()
print(lock.locked())
with lock:
    print(lock.locked())

event = threading.Event()
print(event.is_set())
event.set()
print(event.is_set(), event.wait(0))
event.clear()
print(event.is_set(), event.wait(0))

results = []


def worker(value):
    with lock:
        results.append(value)


threads = [threading.Thread(target=worker, args=(i,)) for i in range(3)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
print(sorted(results))
print([thread.is_alive() for thread in threads])

local = threading.local()
local.value = "main"
seen = []


def local_worker():
    try:
        seen.append(local.value)
    except AttributeError:
        seen.append("unset")
    local.value = "worker"
    seen.append(local.value)


thread = threading.Thread(target=local_worker)
thread.start()
thread.join()
print(seen, local.value)

order = []
started = threading.Event()
release = threading.Event()


def waiter():
    started.set()
    release.wait()
    order.append("worker")


thread = threading.Thread(target=waiter)
thread.start()
started.wait()
order.append("main")
release.set()
thread.join()
print(order)

rlock = threading.RLock()
print(rlock.acquire(), rlock.acquire())
rlock.release()
rlock.release()
print(rlock.locked())

semaphore = threading.Semaphore(1)
print(semaphore.acquire(), semaphore.acquire(False))
semaphore.release()

print(threading.active_count() >= 1)
print(threading.get_ident() > 0)
print(threading.TIMEOUT_MAX > 0)
print(threading.Thread.__name__, threading.Lock.__name__)
print(threading.excepthook is not None)
print(threading.settrace(None) is None)
print(threading.setprofile(None) is None)

result = []


def failing():
    result.append("ran")


t = threading.Thread(target=failing, daemon=True)
t.start()
t.join()
print(result, t.daemon)
print(threading.Barrier(1).parties)


class DaemonlessThread(threading.Thread):
    def __init__(self):
        super().__init__(daemon=False)


subclass_thread = DaemonlessThread()
print(subclass_thread.daemon)
subclass_thread.start()
subclass_thread.join()
print(subclass_thread.is_alive())

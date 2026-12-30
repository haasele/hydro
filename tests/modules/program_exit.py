# The end of a program: `threading` callbacks, joining the threads, `atexit`
# callbacks from the last to the first.
import atexit, sys, threading, time, weakref
from concurrent.futures import ThreadPoolExecutor


def callback(*args, **kwargs):
    print("callback", args, sorted(kwargs.items()))


def bad():
    raise ValueError("reported on stderr")


def nested():
    atexit.register(callback, "from a callback")


class Resource:
    def close(self):
        print("closed")


resource = Resource()
registered = atexit._ncallbacks()
atexit.register(callback, 1, x=2)
atexit.register(bad)
atexit.register(nested)
atexit.register(resource.close)
atexit.register(resource.close)
atexit.unregister(resource.close)


@atexit.register
def decorated():
    print("decorated")


print(atexit._ncallbacks() - registered)
weakref.finalize(resource, print, "finalize")
gate = threading.Event()


def worker():
    gate.wait()
    print("thread done")
    atexit.register(callback, "from a thread")


threading.Thread(target=worker).start()
threading.Thread(target=lambda: time.sleep(60), daemon=True).start()
pool = ThreadPoolExecutor(1)
pool.submit(lambda: (time.sleep(0.1), print("pool job"), gate.set()))
atexit.register(sys.stdout.write, "no newline")
print("main end")
sys.exit(0)

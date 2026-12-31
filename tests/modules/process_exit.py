# The end of child processes: their own `atexit` callbacks and threads, the
# exit code of `SystemExit`, `os.register_at_fork` and executors of the parent.
import atexit
import multiprocessing as mp
import os
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor


def note(*items):
    print(*items, flush=True)


def child(number):
    atexit.register(note, "child atexit", number)
    threading.Thread(
        target=lambda: (time.sleep(0.5), note("child thread", number))
    ).start()
    note("child main", number)
    if number == 2:
        raise SystemExit(5)


def pool_child():
    pool = ThreadPoolExecutor(1)
    note("pool in child", pool.submit(lambda: 7).result())


def run(target, *args):
    process = mp.get_context("fork").Process(target=target, args=args)
    process.start()
    process.join(20)
    note("code", process.exitcode)
    if process.exitcode is None:
        process.kill()


if __name__ == "__main__":
    atexit.register(note, "parent atexit")
    run(child, 1)
    run(child, 2)

    # The worker threads of this pool do not exist in a forked child.
    parent_pool = ThreadPoolExecutor(2)
    note("pool in parent", parent_pool.submit(lambda: 1).result())
    run(pool_child)

    waiting = threading.Event()
    thread = threading.Thread(target=waiting.wait)
    thread.start()
    os.register_at_fork(before=lambda: note("before 1"), after_in_child=lambda: note("child 1"))
    os.register_at_fork(before=lambda: note("before 2"), after_in_child=lambda: note("child 2"))
    pid = os.fork()
    if pid == 0:
        thread.join()
        note("joined", thread.is_alive())
        atexit.register(note, "raw fork child")
        sys.exit(3)
    note("status", os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
    try:
        os.register_at_fork(before=1)
    except TypeError as error:
        note(error)
    waiting.set()
    note("end")

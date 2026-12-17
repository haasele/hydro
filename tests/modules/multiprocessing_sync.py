"""Native `_multiprocessing.SemLock` and multiprocessing synchronization.

Prints deterministic booleans, counts and exception types/messages; all
semaphore names carry the parent pid and are unlinked before exit.
"""
import _multiprocessing
import concurrent.futures as cf
import multiprocessing as mp
import os
import queue
import threading


def _square(value):
    return value * value


def _cube(value):
    return value * value * value


def _queue_producer(q, values):
    for value in values:
        q.put(value)


def _joinable_worker(q, out):
    item = q.get()
    out.put(item * 2)
    q.task_done()


def _main():
    pid = os.getpid()

    # Native SemLock: attributes, counts, values and over-release.
    name = "/mp_sync_%s_sem" % pid
    sem = _multiprocessing.SemLock(1, 2, 2, name, False)
    try:
        print("semlock-attrs", sem.kind, sem.maxvalue, sem.name == name,
              sem._get_value(), sem._count(), sem._is_mine(), sem._is_zero())
        print("semlock-acquire",
              sem.acquire(False), sem.acquire(False), sem.acquire(False),
              sem._get_value(), sem._is_zero(), sem._count(), sem._is_mine())
        sem.release()
        print("semlock-release-1", sem._get_value(), sem._count(), sem._is_mine())
        sem.release()
        print("semlock-release-2", sem._get_value(), sem._count(), sem._is_mine())
        try:
            sem.release()
            print("semlock-release-3", "no-error")
        except ValueError as error:
            print("semlock-release-3", type(error).__name__, str(error))
    finally:
        _multiprocessing.sem_unlink(name)

    # Native SemLock: recursive mutex ownership and depth.
    rec_name = "/mp_sync_%s_rec" % pid
    rec = _multiprocessing.SemLock(0, 1, 1, rec_name, False)
    try:
        print("recursive-start", rec._count(), rec._is_mine(), rec._get_value())
        print("recursive-acquire", rec.acquire(), rec.acquire(), rec._count(),
              rec._is_mine(), rec._get_value())
        rec.release()
        print("recursive-release-1", rec._count(), rec._is_mine())
        rec.release()
        print("recursive-release-2", rec._count(), rec._is_mine(),
              rec._get_value())
        try:
            rec.release()
            print("recursive-release-3", "no-error")
        except AssertionError as error:
            print("recursive-release-3", type(error).__name__, str(error))
    finally:
        _multiprocessing.sem_unlink(rec_name)

    # Native SemLock: non-blocking and timed acquire.
    timeout_name = "/mp_sync_%s_timeout" % pid
    timed = _multiprocessing.SemLock(1, 0, 1, timeout_name, False)
    try:
        print("timeout", timed.acquire(False), timed.acquire(True, 0.02))
        timed.release()
        print("timeout-value", timed._get_value())
    finally:
        _multiprocessing.sem_unlink(timeout_name)

    # Native SemLock._rebuild shares the semaphore with independent bookkeeping.
    rebuild_name = "/mp_sync_%s_rebuild" % pid
    original = _multiprocessing.SemLock(1, 1, 3, rebuild_name, False)
    try:
        original.acquire(False)
        handle = original.handle
        rebuilt = _multiprocessing.SemLock._rebuild(
            handle, 1, 3, original.name)
        print("rebuild", rebuilt.kind, rebuilt.maxvalue,
              rebuilt.name == rebuild_name, rebuilt._get_value(),
              rebuilt._count(), rebuilt.handle == handle)
        original.release()
        rebuilt.acquire(False)
        print("rebuild-shared", original._count(), rebuilt._count(),
              rebuilt._get_value())
    finally:
        _multiprocessing.sem_unlink(rebuild_name)

    # Package wrappers on the default context.
    lock = mp.Lock()
    print("lock", lock.acquire(), lock.acquire(False), lock.locked())
    lock.release()
    print("lock-released", lock.locked())
    with lock:
        print("lock-held", lock.locked())
    print("lock-after-with", lock.locked())

    semaphore = mp.Semaphore(2)
    print("semaphore", semaphore.get_value(), semaphore.acquire(),
          semaphore.acquire(), semaphore.acquire(False),
          semaphore.get_value())
    semaphore.release()
    semaphore.release()
    print("semaphore-release", semaphore.get_value())

    bounded = mp.BoundedSemaphore(1)
    print("bounded", bounded.get_value(), bounded.acquire(),
          bounded.get_value())
    bounded.release()
    try:
        bounded.release()
        print("bounded-over", "no-error")
    except ValueError as error:
        print("bounded-over", type(error).__name__, str(error))

    rlock = mp.RLock()
    print("rlock", rlock.acquire(), rlock.acquire(), rlock.locked())
    rlock.release()
    rlock.release()
    print("rlock-after", rlock.locked())

    # A blocking acquire in another thread honours timeout without blocking
    # this thread.
    result = []

    def timed_acquire():
        result.append(lock.acquire(True, 0.02))

    lock.acquire()
    thread = threading.Thread(target=timed_acquire)
    thread.start()
    thread.join()
    print("thread-timeout", result)
    lock.release()

    # Same-process Queue.
    local_q = mp.Queue()
    local_q.put("one")
    local_q.put(2)
    print("queue-initial", local_q.qsize(), local_q.full())
    print("queue-get", local_q.get(), local_q.get(), local_q.empty())
    local_q.put_nowait([3, 4])
    print("queue-nowait", local_q.get())
    try:
        local_q.get_nowait()
        print("queue-empty", "no-error")
    except queue.Empty:
        print("queue-empty", "Empty")
    local_q.close()
    local_q.join_thread()

    # Queue across a child process.
    cross_q = mp.Queue()
    process = mp.Process(target=_queue_producer, args=(cross_q, [5, 6, 7]))
    process.start()
    values = [cross_q.get() for _ in range(3)]
    process.join()
    print("process-queue", values, process.exitcode)
    cross_q.close()
    cross_q.join_thread()

    # JoinableQueue tracks unfinished tasks across a child process.
    joinable = mp.JoinableQueue()
    out = mp.Queue()
    worker = mp.Process(target=_joinable_worker, args=(joinable, out))
    joinable.put(21)
    worker.start()
    print("joinable-result", out.get())
    joinable.join()
    worker.join()
    print("joinable-joined", worker.exitcode)
    out.close()
    out.join_thread()
    joinable.close()
    joinable.join_thread()

    # ProcessPoolExecutor on the default start method.
    with cf.ProcessPoolExecutor(2) as executor:
        print("pool-map", list(executor.map(_cube, [2, 3, 4])))
        print("pool-submit", executor.submit(_square, 12).result())

    print("done")


if __name__ == "__main__":
    _main()

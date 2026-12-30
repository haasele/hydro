# A collection must not wait for a thread that is blocked in a read.
import os
import sys
import threading

r, w = os.pipe()
os.dup2(r, 0)
pipe_r, pipe_w = os.pipe()


def work(fd, data):
    keep = [[k, str(k)] for k in range(60000)]
    print("worked", len(keep))
    os.write(fd, data)
    os.close(fd)


def during(fd, data, read):
    worker = threading.Thread(target=work, args=(fd, data))
    worker.start()
    print(ascii(read()))
    worker.join()


during(os.dup(w), b"one\n", sys.stdin.readline)
during(os.dup(w), b"two\n", lambda: next(iter(sys.stdin)))
during(os.dup(w), b"three\n", input)
during(w, b"four\n", sys.stdin.read)
during(pipe_w, b"five\n", os.fdopen(pipe_r).readline)

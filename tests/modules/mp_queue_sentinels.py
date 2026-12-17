"""Several workers on one queue each get exactly one sentinel."""
import multiprocessing as mp


def worker(q, r):
    seen = 0
    while True:
        x = q.get()
        if x is None:
            break
        seen += 1
        r.put(x * 2)


if __name__ == "__main__":
    for round_no in range(20):
        q = mp.Queue()
        r = mp.Queue()
        ps = [mp.Process(target=worker, args=(q, r)) for _ in range(3)]
        for p in ps:
            p.start()
        for j in range(12):
            q.put(j)
        got = sorted(r.get() for _ in range(12))
        for _ in ps:
            q.put(None)
        for p in ps:
            p.join()
        assert got == [j * 2 for j in range(12)], got
        assert all(p.exitcode == 0 for p in ps)
    print("ok")

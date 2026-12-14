"""Parallel Levenshtein parity test: sequential, threaded and process pairs
plus tiled anti-diagonal wavefront threads/processes all agree."""
import sys

# The sibling stdlib smoke programs in this directory include a `functools.py`
# that must not shadow the standard library while multiprocessing imports it.
sys.path = [
    entry
    for entry in sys.path
    if not entry.replace("\\", "/").endswith("/tests/modules")
    and entry not in ("tests/modules", ".")
]

import multiprocessing
import random
import threading


def make_pair(n, seed=7):
    rng = random.Random(seed)
    alphabet = "abcd"
    a = "".join(rng.choice(alphabet) for _ in range(n))
    b = "".join(rng.choice(alphabet) for _ in range(n))
    return a, b


def levenshtein(a, b):
    m, n = len(a), len(b)
    if m < n:
        a, b = b, a
        m, n = n, m
    previous = list(range(n + 1))
    current = [0] * (n + 1)
    for i in range(1, m + 1):
        current[0] = i
        char_a = a[i - 1]
        for j in range(1, n + 1):
            cost = 0 if char_a == b[j - 1] else 1
            current[j] = min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + cost)
        previous, current = current, previous
    return previous[n]


def pair_task(pair):
    return levenshtein(pair[0], pair[1])


def pairs_thread_worker(wid, workers, pairs, results):
    for index in range(wid, len(pairs), workers):
        results[index] = levenshtein(pairs[index][0], pairs[index][1])


def run_pairs(method, pairs, workers):
    if method == "serial" or workers <= 1:
        return sum(levenshtein(a, b) for a, b in pairs)
    if method == "threads":
        results = [0] * len(pairs)
        threads = []
        for wid in range(workers):
            thread = threading.Thread(
                target=pairs_thread_worker, args=(wid, workers, pairs, results)
            )
            threads.append(thread)
            thread.start()
        for thread in threads:
            thread.join()
        return sum(results)
    pool = multiprocessing.Pool(workers)
    values = pool.map(pair_task, pairs)
    pool.close()
    pool.join()
    return sum(values)


def tile_task(task):
    bi, bj, i0, j0, h, w, a_slice, b_slice, top, left = task
    previous = top.copy()
    current = [0] * (w + 1)
    right = [0] * h
    for r in range(h):
        current[0] = i0 + r if left is None else left[r]
        ca = a_slice[r]
        for k in range(1, w + 1):
            cost = 0 if ca == b_slice[k - 1] else 1
            current[k] = min(previous[k] + 1, current[k - 1] + 1, previous[k - 1] + cost)
        right[r] = current[w]
        swap = previous
        previous = current
        current = swap
    return bi, bj, previous, right


def wave_thread_worker(wid, workers, barrier, a, b, nr, nc, tile, bottom, right):
    m, n = len(a), len(b)
    for d in range(nr + nc - 1):
        lo = max(0, d - (nc - 1))
        hi = min(nr - 1, d)
        for bi in range(lo, hi + 1):
            if (bi - lo) % workers != wid:
                continue
            bj = d - bi
            i0, j0 = bi * tile + 1, bj * tile + 1
            i1, j1 = min(m, i0 + tile - 1), min(n, j0 + tile - 1)
            h, w = i1 - i0 + 1, j1 - j0 + 1
            top = [j0 - 1 + k for k in range(w + 1)] if bi == 0 else bottom[(bi - 1) * nc + bj]
            left = None if bj == 0 else right[bi * nc + bj - 1]
            _, _, nb, nr2 = tile_task(
                (bi, bj, i0, j0, h, w, a[i0 - 1:i1], b[j0 - 1:j1], top, left)
            )
            bottom[bi * nc + bj] = nb
            right[bi * nc + bj] = nr2
        barrier.wait()


def run_wavefront(method, a, b, workers, tile):
    m, n = len(a), len(b)
    nr = (m + tile - 1) // tile
    nc = (n + tile - 1) // tile
    if method == "serial" or workers <= 1 or nr * nc <= 1:
        return levenshtein(a, b)
    if method == "threads":
        bottom = [None] * (nr * nc)
        right = [None] * (nr * nc)
        barrier = threading.Barrier(workers)
        threads = []
        for wid in range(workers):
            thread = threading.Thread(
                target=wave_thread_worker,
                args=(wid, workers, barrier, a, b, nr, nc, tile, bottom, right),
            )
            threads.append(thread)
            thread.start()
        for thread in threads:
            thread.join()
        return bottom[nr * nc - 1][-1]
    pool = multiprocessing.Pool(workers)
    bottom = [None] * (nr * nc)
    right = [None] * (nr * nc)
    for d in range(nr + nc - 1):
        lo = max(0, d - (nc - 1))
        hi = min(nr - 1, d)
        tasks = []
        for bi in range(lo, hi + 1):
            bj = d - bi
            i0, j0 = bi * tile + 1, bj * tile + 1
            i1, j1 = min(m, i0 + tile - 1), min(n, j0 + tile - 1)
            h, w = i1 - i0 + 1, j1 - j0 + 1
            top = [j0 - 1 + k for k in range(w + 1)] if bi == 0 else bottom[(bi - 1) * nc + bj]
            left = None if bj == 0 else right[bi * nc + bj - 1]
            tasks.append(
                (bi, bj, i0, j0, h, w, a[i0 - 1:i1], b[j0 - 1:j1], top, left)
            )
        values = pool.map(tile_task, tasks)
        for bi, bj, nb, nr2 in values:
            bottom[bi * nc + bj] = nb
            right[bi * nc + bj] = nr2
    pool.close()
    pool.join()
    return bottom[nr * nc - 1][-1]


def main():
    pairs = [make_pair(60, 100 + i) for i in range(4)]
    serial_pairs = run_pairs("serial", pairs, 1)
    threads_pairs = run_pairs("threads", pairs, 3)
    process_pairs = run_pairs("processes", pairs, 3)
    assert threads_pairs == serial_pairs, (threads_pairs, serial_pairs)
    assert process_pairs == serial_pairs, (process_pairs, serial_pairs)

    a, b = make_pair(120, 9)
    serial_wave = run_wavefront("serial", a, b, 1, 32)
    threads_wave = run_wavefront("threads", a, b, 3, 32)
    process_wave = run_wavefront("processes", a, b, 3, 32)
    assert serial_wave == levenshtein(a, b)
    assert threads_wave == serial_wave, (threads_wave, serial_wave)
    assert process_wave == serial_wave, (process_wave, serial_wave)
    print(serial_pairs, serial_wave)


if __name__ == "__main__":
    main()

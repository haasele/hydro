"""Parallel Levenshtein DP benchmark: threading and multiprocessing variants.

Two independent work shapes are supported:

* ``pairs``: many independent string pairs distributed over workers.
* ``wavefront``: one big pair split into square DP tiles; tiles on the same
  anti-diagonal run in parallel with a barrier between tile diagonals.

Every mode prints the same deterministic result as the sequential reference
for the same inputs.
"""
import multiprocessing
import random
import sys
import threading


def make_pair(n, seed=42):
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


# ---------------------------------------------------------------------------
# Many independent pairs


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
                target=pairs_thread_worker,
                args=(wid, workers, pairs, results),
            )
            threads.append(thread)
            thread.start()
        for thread in threads:
            thread.join()
        return sum(results)
    if method == "processes":
        pool = multiprocessing.Pool(workers)
        values = pool.map(pair_task, pairs)
        pool.close()
        pool.join()
        return sum(values)
    raise ValueError("unknown method: " + method)


# ---------------------------------------------------------------------------
# One pair, tiled anti-diagonal wavefront


def wavefront_tile_task(task):
    bi, bj, i0, j0, h, w, a_slice, b_slice, top, left = task
    previous = top.copy()
    current = [0] * (w + 1)
    right = [0] * h
    for r in range(h):
        if left is None:
            cur0 = i0 + r
        else:
            cur0 = left[r]
        current[0] = cur0
        char_a = a_slice[r]
        for k in range(1, w + 1):
            cost = 0 if char_a == b_slice[k - 1] else 1
            current[k] = min(previous[k] + 1, current[k - 1] + 1, previous[k - 1] + cost)
        right[r] = current[w]
        swap = previous
        previous = current
        current = swap
    return bi, bj, previous, right


def wavefront_diagonals(nr, nc):
    for d in range(nr + nc - 1):
        lo = max(0, d - (nc - 1))
        hi = min(nr - 1, d)
        yield d, lo, hi


def wavefront_thread_worker(wid, workers, barrier, a, b, nr, nc, tile, bottom, right):
    m = len(a)
    n = len(b)
    for d in range(nr + nc - 1):
        lo = max(0, d - (nc - 1))
        hi = min(nr - 1, d)
        for bi in range(lo, hi + 1):
            bj = d - bi
            if (bi - lo) % workers != wid:
                continue
            i0 = bi * tile + 1
            j0 = bj * tile + 1
            i1 = min(m, i0 + tile - 1)
            j1 = min(n, j0 + tile - 1)
            h = i1 - i0 + 1
            w = j1 - j0 + 1
            if bi == 0:
                top = [j0 - 1 + k for k in range(w + 1)]
            else:
                top = bottom[(bi - 1) * nc + bj]
            if bj == 0:
                left = None
            else:
                left = right[bi * nc + bj - 1]
            a_slice = a[i0 - 1:i1]
            b_slice = b[j0 - 1:j1]
            idx = bi * nc + bj
            _, _, new_bottom, new_right = wavefront_tile_task(
                (bi, bj, i0, j0, h, w, a_slice, b_slice, top, left)
            )
            bottom[idx] = new_bottom
            right[idx] = new_right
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
                target=wavefront_thread_worker,
                args=(wid, workers, barrier, a, b, nr, nc, tile, bottom, right),
            )
            threads.append(thread)
            thread.start()
        for thread in threads:
            thread.join()
        return bottom[nr * nc - 1][-1]
    if method == "processes":
        pool = multiprocessing.Pool(workers)
        bottom = [None] * (nr * nc)
        right = [None] * (nr * nc)
        for d in range(nr + nc - 1):
            lo = max(0, d - (nc - 1))
            hi = min(nr - 1, d)
            tasks = []
            for bi in range(lo, hi + 1):
                bj = d - bi
                i0 = bi * tile + 1
                j0 = bj * tile + 1
                i1 = min(m, i0 + tile - 1)
                j1 = min(n, j0 + tile - 1)
                h = i1 - i0 + 1
                w = j1 - j0 + 1
                if bi == 0:
                    top = [j0 - 1 + k for k in range(w + 1)]
                else:
                    top = bottom[(bi - 1) * nc + bj]
                if bj == 0:
                    left = None
                else:
                    left = right[bi * nc + bj - 1]
                tasks.append(
                    (
                        bi,
                        bj,
                        i0,
                        j0,
                        h,
                        w,
                        a[i0 - 1:i1],
                        b[j0 - 1:j1],
                        top,
                        left,
                    )
                )
            values = pool.map(wavefront_tile_task, tasks)
            for bi, bj, new_bottom, new_right in values:
                bottom[bi * nc + bj] = new_bottom
                right[bi * nc + bj] = new_right
        pool.close()
        pool.join()
        return bottom[nr * nc - 1][-1]
    raise ValueError("unknown method: " + method)


def parse_args(argv):
    options = {
        "mode": "threads-wavefront",
        "workers": 4,
        "size": 3000,
        "pairs": 4,
        "tile": 128,
        "seed": 42,
    }
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg.startswith("--") and "=" in arg:
            key, value = arg[2:].split("=", 1)
            options[key] = int(value) if key != "mode" else value
        elif arg.startswith("--"):
            key = arg[2:]
            index += 1
            value = argv[index]
            options[key] = int(value) if key != "mode" else value
        else:
            options["mode"] = arg
        index += 1
    return options


def main(argv):
    options = parse_args(argv)
    mode = options["mode"]
    size = int(options["size"])
    workers = int(options["workers"])
    seed = int(options["seed"])
    tile = int(options["tile"])
    if mode.endswith("-pairs"):
        method = mode[:-6]
        pairs = [make_pair(size, seed + i) for i in range(int(options["pairs"]))]
        print(run_pairs(method, pairs, workers))
        return 0
    if mode.endswith("-wavefront"):
        method = mode[:-10]
        a, b = make_pair(size, seed)
        print(run_wavefront(method, a, b, workers, tile))
        return 0
    print("unknown mode: " + mode, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

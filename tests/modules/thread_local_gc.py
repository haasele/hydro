"""Collections while threads create `threading.local` tables and fill sets.

Reading a local for the first time in a thread allocates its dictionary under
the runtime's container lock; a collection that stopped the thread there kept
every other container mutation, and with it the whole program, waiting.
"""
import threading

local = threading.local()
seen = set()


def work(name):
    local.items = []
    for number in range(40):
        seen.add((name, number))
        local.items.append([number])
    return len(local.items)


def start(names, results):
    threads = [
        threading.Thread(target=lambda name=name: results.append(work(name)))
        for name in names
    ]
    for thread in threads:
        thread.start()
    for number in range(400):
        seen.add(("main", number))
    for thread in threads:
        thread.join()


results = []
for group in range(40):
    start([(group, index) for index in range(6)], results)
print(len(seen), len(results), set(results))

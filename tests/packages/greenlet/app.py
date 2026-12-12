from greenlet import getcurrent, greenlet

log = []


def worker(name):
    log.append(f"{name}-1")
    getcurrent().parent.switch("pause")
    log.append(f"{name}-2")
    return "done"


first = greenlet(worker)
second = greenlet(worker)
print("a", first.switch("first"))
print("b", second.switch("second"))
print("a_again", first.switch())
print("b_again", second.switch())
print("log", log)
print("dead", first.dead, second.dead)
print("parent", first.parent is getcurrent())

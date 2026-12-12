import queue

q = queue.Queue()
print(q.empty(), q.qsize(), q.full())
q.put(1)
q.put(2)
print(q.qsize(), q.get(), q.get_nowait())
try:
    q.get_nowait()
except queue.Empty as exc:
    print(type(exc).__name__)
print(q.empty())

q = queue.Queue(maxsize=2)
q.put("a")
q.put("b")
print(q.full())
try:
    q.put_nowait("c")
except queue.Full as exc:
    print(type(exc).__name__)
print(q.get(), q.get())

q = queue.Queue()
q.put("task")
q.task_done()
q.join()
print("joined")

lifo = queue.LifoQueue()
for value in [1, 2, 3]:
    lifo.put(value)
print([lifo.get() for _ in range(3)])

priority = queue.PriorityQueue()
for value in [3, 1, 2]:
    priority.put(value)
print([priority.get() for _ in range(3)])

simple = queue.SimpleQueue()
print(simple.empty())
simple.put("x")
print(simple.get(), simple.empty())
try:
    simple.get_nowait()
except queue.Empty as exc:
    print(type(exc).__name__)
print(simple.empty(), simple.qsize())

q = queue.Queue()
q.put(1)
print(q.get(timeout=0.001))
print(q.get() if False else "skip")
try:
    queue.Queue().get(timeout=0.001)
except queue.Empty as exc:
    print(type(exc).__name__)

print(queue.Queue.__name__, queue.LifoQueue.__name__, queue.PriorityQueue.__name__)
print(queue.Full.__name__, queue.Empty.__name__)
q = queue.Queue(1)
q.put(0)
print(q.full(), q.qsize())
q.get()
q.task_done()
print(q.unfinished_tasks if hasattr(q, "unfinished_tasks") else "no attr")
print(queue.SimpleQueue.qsize.__name__ if hasattr(queue.SimpleQueue, "qsize") else "no qsize")

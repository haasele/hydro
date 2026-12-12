import heapq

h = [5, 1, 3, 2]
heapq.heapify(h)
print(h)
print(heapq.heappop(h))
heapq.heappush(h, 0)
print(h)
print(heapq.heapreplace(h, 9))
print(heapq.heappushpop(h, 4))
print(h)
print(heapq.nlargest(2, [5, 1, 9, 3]))
print(heapq.nsmallest(2, [5, 1, 9, 3]))
print(heapq.nlargest(2, ["a", "bbb", "cc"], key=len))
print(heapq.nsmallest(2, [3, 1, 2], key=lambda x: -x))
print(list(heapq.merge([1, 3], [2, 4])))
print(list(heapq.merge([1, 3], [2, 4], reverse=True)))
print(list(heapq.merge([(1, "a")], [(1, "b")], key=lambda x: x[0])))
print(sorted(heapq.nlargest(5, [1, 2])))
print(heapq.heappush(h, 5) is None)
hh = []
for value in [3, 1, 2]:
    heapq.heappush(hh, value)
print([heapq.heappop(hh) for _ in range(3)])
print(heapq.nlargest(0, [1, 2]), heapq.nsmallest(0, [1, 2]))
print(heapq.nlargest(3, []))
print(list(heapq.merge()))
try:
    heapq.heappop([])
except IndexError as exc:
    print(type(exc).__name__)
try:
    heapq.heapreplace([], 1)
except IndexError as exc:
    print(type(exc).__name__)
try:
    heapq.heappushpop([], 1)
except IndexError as exc:
    print(type(exc).__name__)
print(heapq.nsmallest(2, [(1, "a"), (1, "b"), (0, "c")]))

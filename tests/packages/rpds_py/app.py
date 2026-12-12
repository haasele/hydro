from rpds import HashTrieMap, HashTrieSet, List, Queue

mapping = HashTrieMap({"a": 1, "b": 2}).insert("c", 3)
print("map", sorted(mapping.items()), mapping.get("a"))
print("remove", mapping.remove("a").get("a"))
print("contains", "b" in mapping, "z" in mapping)

listing = List([1, 2, 3]).push_back(4)
print("list", list(listing), listing.first, listing.last)

unique = HashTrieSet([1, 2]).insert(3)
print("set", sorted(unique), 2 in unique)

queue = Queue([1, 2]).enqueue(3)
print("queue", len(queue), queue.peek())

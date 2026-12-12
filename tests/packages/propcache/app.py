from propcache import cached_property, under_cached_property


class Counter:
    def __init__(self):
        self.calls = 0
        self._values = {}

    @cached_property
    def value(self):
        self.calls += 1
        return 42


class Mutable:
    __slots__ = ("_cache",)

    def __init__(self):
        self._cache = {}

    @under_cached_property
    def value(self):
        return 7


counter = Counter()
print("first", counter.value, counter.calls)
print("second", counter.value, counter.calls)

mutable = Mutable()
print("under", mutable.value)
mutable.value = 9
print("assigned", mutable.value)
print("class", Counter.value.__class__.__name__)

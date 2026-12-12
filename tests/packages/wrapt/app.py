import wrapt


@wrapt.decorator
def trace(wrapped, instance, args, kwargs):
    result = wrapped(*args, **kwargs)
    return ("traced", result)


@trace
def add(a, b):
    return a + b


print("decorated", add(1, 2))


class Proxy(wrapt.ObjectProxy):
    def __init__(self, wrapped):
        super().__init__(wrapped)
        self._self_calls = 0

    def append(self, item):
        self._self_calls += 1
        return super().append(item)


proxy = Proxy([1, 2])
proxy.append(3)
print("proxy", list(proxy), proxy._self_calls, isinstance(proxy, list))
print("unwrap", wrapt.unwrap(proxy) is proxy.__wrapped__)

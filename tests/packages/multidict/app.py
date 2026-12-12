from multidict import CIMultiDict, MultiDict, MultiDictProxy

headers = CIMultiDict()
headers.add("Content-Type", "text/plain")
headers.add("X-Tag", "a")
headers.add("X-Tag", "b")
print("get", headers["content-type"])
print("all", headers.getall("x-tag"))
print("keys", list(headers.keys()))
print("len", len(headers))

plain = MultiDict([("a", 1), ("a", 2), ("b", 3)])
print("multi", plain.getall("a"), plain.get("b"))
print("items", list(plain.items()))

proxy = MultiDictProxy(plain)
print("proxy", proxy.getall("a"), isinstance(proxy, MultiDict))

import pprint

data = {"b": [1, 2, {"c": 3}], "a": (1, 2)}
print(pprint.pformat(data))
print(pprint.pformat(data, width=20))
print(pprint.pformat(data, width=20, sort_dicts=False))
print(pprint.pformat(data, indent=4, width=1))
print(pprint.pformat([1, 2, 3], width=10))
print(pprint.pformat("x" * 30, width=10))
print(pprint.pformat({"long": "value" * 5}, width=20))
print(pprint.pformat(list(range(20)), width=30))
print(pprint.pformat({"a": {"b": {"c": [1, 2, 3]}}}, width=15))
print(pprint.pformat(1))
print(pprint.pformat(None))
print(pprint.pformat({}))
print(pprint.pformat([]))
print(pprint.pformat({"x": 1}, compact=True))
print(pprint.pformat([1, 2, 3], compact=False))

pprint.pprint(data)
pprint.pprint(data, width=10)
pprint.pp(data)

pretty = pprint.PrettyPrinter(width=12, indent=2, sort_dicts=False)
print(pretty.pformat({"z": 1, "a": [1, 2, 3, 4]}))
print(pretty.isreadable([1, 2]))
print(pretty.isrecursive([1]))
print(pprint.isreadable({"a": 1}))
print(pprint.isrecursive([1, 2]))
print(pprint.saferepr([1, 2]))
print(pprint.pformat([float("inf"), float("nan")]))

recursive = []
recursive.append(recursive)
print(pprint.pformat(recursive).startswith("[<Recursion on list"))
recursive2 = {}
recursive2["self"] = recursive2
print(pprint.pformat(recursive2).startswith("{'self': <Recursion on dict"))

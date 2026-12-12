from frozenlist import FrozenList

frozen = FrozenList([1, 2])
frozen.append(3)
frozen.extend([4])
print("list", list(frozen), frozen.frozen)
frozen.freeze()
print("frozen", frozen.frozen)
try:
    frozen.append(5)
except RuntimeError as exc:
    print("error", type(exc).__name__)
print("copy", list(frozen[:2]))

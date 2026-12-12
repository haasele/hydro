import warnings

print(issubclass(UserWarning, Warning))
print(issubclass(DeprecationWarning, Warning))
print(issubclass(FutureWarning, Warning))
print(issubclass(RuntimeWarning, Warning))
print(issubclass(SyntaxWarning, Warning))

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    warnings.warn("hello")
    warnings.warn("deprecated", DeprecationWarning)
    warnings.warn("custom", UserWarning)
    print(len(caught))
    print([w.category.__name__ for w in caught])
    print([str(w.message) for w in caught])
    print([w.filename for w in caught][0].endswith("program.py"))
    print(caught[0].lineno > 0)

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("ignore")
    warnings.warn("ignored")
    print(len(caught))

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("error")
    try:
        warnings.warn("raised")
    except UserWarning as exc:
        print(type(exc).__name__, str(exc))

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    warnings.warn_explicit("explicit", UserWarning, "file.py", 10)
    print(len(caught), caught[0].filename, caught[0].lineno)

with warnings.catch_warnings():
    warnings.simplefilter("always")
    warnings.warn("context", stacklevel=1)

with warnings.catch_warnings(record=True) as caught:
    warnings.filterwarnings("always", message="match")
    warnings.warn("match this")
    warnings.warn("other")
    print(len(caught), str(caught[0].message))

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    warnings.showwarning = lambda message, category, filename, lineno, file=None, line=None: print("hook", message, category.__name__)
    warnings.warn("hooked")
    print(len(caught))

print(warnings.warn("returns none") is None)
print(warnings.WarningMessage.__name__)
print(warnings.resetwarnings() is None)
print(warnings.formatwarning(UserWarning("m"), UserWarning, "f.py", 1).startswith("f.py:1: UserWarning: m"))

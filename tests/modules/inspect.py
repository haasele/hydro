import inspect


def sample(a, b=1, *args, c, **kwargs):
    return a


print(inspect.signature(sample))
print(inspect.signature(lambda x, y=2: x + y))
print(str(inspect.signature(print)) if False else "skip builtin")


def annotated(a: int, b: str = "x") -> bool:
    return True


sig = inspect.signature(annotated)
print(list(sig.parameters))
print(sig.parameters["a"].name, sig.parameters["a"].annotation, sig.parameters["a"].kind.name)
print(sig.parameters["b"].default, sig.return_annotation)
print(sig.bind(1), dict(sig.bind(1).arguments))
print(sig.bind_partial().arguments)
print(sig.bind(1, b="y").arguments)


def plain(x, y):
    return x - y


ba = inspect.signature(plain).bind(5, 3)
print(ba.args, ba.kwargs, plain(*ba.args, **ba.kwargs))
print(inspect.getfullargspec(sample).args)
print(inspect.getfullargspec(sample).varargs)
print(inspect.getfullargspec(sample).varkw)
print(inspect.getfullargspec(sample).kwonlyargs)

print(inspect.isfunction(sample), inspect.isclass(int), inspect.ismodule(inspect))
print(inspect.isabstract(int), inspect.isbuiltin(len))
print(inspect.iscoroutinefunction(sample), inspect.isgeneratorfunction(sample))


class Thing:
    x = 1

    def method(self):
        return 2


print(inspect.isclass(Thing), inspect.ismethod(Thing().method))
print(sorted(name for name, _ in inspect.getmembers(Thing, predicate=inspect.isfunction)))
print(inspect.getdoc(Thing) is None)
print(inspect.getcomments(Thing) if hasattr(inspect, "getcomments") else "no getcomments")
print(inspect.isawaitable(1), inspect.isasyncgenfunction(sample))
print(inspect.isroutine(sample), inspect.isroutine(Thing.method))
print(inspect.ismethoddescriptor(list.append))
print(inspect.isdatadescriptor(property(lambda s: 1)))
print(inspect.getmro(Thing)[0].__name__)
print(inspect.getattr_static(Thing, "x"))
print(inspect.globals if False else "skip")
try:
    inspect.signature(42)
except TypeError as exc:
    print(type(exc).__name__)
try:
    inspect.signature(plain).bind(1)
except TypeError as exc:
    print(type(exc).__name__)
try:
    inspect.signature(plain).bind(1, 2, 3)
except TypeError as exc:
    print(type(exc).__name__)
print(inspect.Parameter.POSITIONAL_OR_KEYWORD.name)
print(inspect.Parameter.KEYWORD_ONLY.name)
print(inspect.Signature.empty is inspect.Parameter.empty)

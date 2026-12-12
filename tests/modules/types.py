import types

print(types.FunctionType.__name__, types.MethodType.__name__)
print(types.SimpleNamespace(a=1))
print(types.SimpleNamespace(a=1, b=2).a)
print(types.MappingProxyType({"a": 1})["a"])
print(types.MappingProxyType({"a": 1}).get("b", 2))
print(types.DynamicClassAttribute.__name__)
print(types.ModuleType("m").__name__)
print(types.GeneratorType.__name__)
print(types.CoroutineType.__name__)
print(types.BuiltinFunctionType.__name__)
print(types.BuiltinMethodType.__name__)
print(types.TracebackType.__name__)
print(types.FrameType.__name__)
print(types.CodeType.__name__)
print(types.NoneType, types.EllipsisType, types.NotImplementedType)
print(types.UnionType.__name__)
print(types.GenericAlias.__name__)
print(types.new_class is not None)
print(types.prepare_class is not None)
print(types.resolve_bases is not None)
print(types.get_original_bases is not None)
print(types.MappingProxyType({"a": 1}) == {"a": 1})
print(types.SimpleNamespace() == types.SimpleNamespace())

ns = types.SimpleNamespace(x=1)
print(vars(ns), repr(ns))
ns.y = 2
print(ns.y)
proxy = types.MappingProxyType({"a": 1})
try:
    proxy["a"] = 2
except TypeError as exc:
    print(type(exc).__name__)

gen = (x for x in [1, 2])
print(isinstance(gen, types.GeneratorType))
print(types.FunctionType.__mro__[0] is types.FunctionType)
print(types.SimpleNamespace.__repr__ is not None)
print(type(types.MappingProxyType({})).__name__)

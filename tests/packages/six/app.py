import six


class WithMeta(metaclass=type):
    pass


@six.python_2_unicode_compatible
class Named:
    def __init__(self, name):
        self.name = name

    def __str__(self):
        return self.name


print("py3", six.PY3, "py2", six.PY2)
print("text", six.text_type(b"abc"), six.b("abc"), six.u("ok"))
print("items", sorted(six.iteritems({"b": 2, "a": 1})))
print("keys", sorted(six.iterkeys({1: "a", 2: "b"})))
print("values", sorted(six.itervalues({"x": 3, "y": 1})))
print("moves", list(six.moves.range(3)), list(six.moves.map(str, [1, 2])))
print("str", str(Named("demo")))
print("metaclass", type(WithMeta) is type)
print("with_metaclass", six.with_metaclass(type, object).__mro__[0].__name__)
print("reraise", six.reraise.__name__)

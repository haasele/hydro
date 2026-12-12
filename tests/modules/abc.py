import abc


class Shape(abc.ABC):
    @abc.abstractmethod
    def area(self):
        raise NotImplementedError

    def describe(self):
        return "area=" + str(self.area())


class Square(Shape):
    def __init__(self, side):
        self.side = side

    def area(self):
        return self.side * self.side


print(Square(3).area(), Square(3).describe())
print(issubclass(Square, Shape), isinstance(Square(1), Shape))

try:
    Shape()
except TypeError as exc:
    print(type(exc).__name__)
try:
    Square.__abstractmethods__
    print(sorted(Shape.__abstractmethods__))
except AttributeError as exc:
    print(type(exc).__name__)


class Incomplete(Shape):
    pass


try:
    Incomplete()
except TypeError as exc:
    print(type(exc).__name__)


class Virtual:
    pass


Shape.register(Virtual)
print(issubclass(Virtual, Shape), isinstance(Virtual(), Shape))


class WithProperty(abc.ABC):
    @property
    @abc.abstractmethod
    def value(self):
        ...


class Concrete(WithProperty):
    @property
    def value(self):
        return 7


print(Concrete().value)
try:
    WithProperty()
except TypeError as exc:
    print(type(exc).__name__)


class Meta(abc.ABCMeta):
    pass


class ViaMeta(metaclass=Meta):
    pass


print(type(ViaMeta).__name__, issubclass(ViaMeta, abc.ABC))

print(abc.get_cache_token() >= 0)
print(abc.ABC.__name__)
print(abc.abstractmethod.__name__)


class Multi(abc.ABC):
    @abc.abstractmethod
    def a(self):
        ...

    @abc.abstractmethod
    def b(self):
        ...


class Partial(Multi):
    def a(self):
        return "a"


try:
    Partial()
except TypeError as exc:
    print(type(exc).__name__)


class Complete(Partial):
    def b(self):
        return "b"


print(Complete().a(), Complete().b())

from typing_extensions import (
    Literal,
    NotRequired,
    Protocol,
    TypeAliasType,
    TypedDict,
    deprecated,
    get_type_hints,
    override,
    runtime_checkable,
)


class Movie(TypedDict):
    title: str
    year: NotRequired[int]


movie: Movie = {"title": "Hydro", "year": 2024}
print("movie", movie)
print("required", sorted(Movie.__required_keys__))
print("optional", sorted(Movie.__optional_keys__))


@runtime_checkable
class Greets(Protocol):
    def greet(self) -> str: ...


class Implementation:
    def greet(self) -> str:
        return "hello"


print("protocol", isinstance(Implementation(), Greets))

Alias = TypeAliasType("Alias", int)
print("alias", Alias.__name__, Alias.__value__)


class Base:
    def run(self) -> str:
        return "base"


class Child(Base):
    @override
    def run(self) -> str:
        return "child"


print("override", Child().run())


@deprecated("use Implementation instead")
def old() -> str:
    return "old"


print("deprecated", old())
print("literal", get_type_hints(lambda: None) == {})

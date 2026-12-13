import io
import typing
from typing import (
    Any, ClassVar, Dict, Final, Generic, List, Literal, NamedTuple, Optional,
    Protocol, Tuple, TypedDict, TypeVar, Union, cast, get_args, get_origin,
    get_type_hints, overload, runtime_checkable,
)

T = TypeVar("T")
print(T.__name__)
print(List[int])
print(List[int] == List[int])
print(Optional[int])
print(Union[int, str])
print(get_origin(List[int]), get_args(List[int]))
print(get_origin(Dict[str, int]), get_args(Dict[str, int]))
print(get_origin(Tuple[int, str]), get_args(Tuple[int, str]))
print(List[int].__args__)
print(Any is Any)
print(Literal["a", "b"])
print(Final[int])
print(cast(int, "x") == "x")
print(typing.TYPE_CHECKING)
print(typing.NoReturn, typing.Never)
print(typing.overload is not None)


class Point(NamedTuple):
    x: int
    y: int = 0


p = Point(1)
print(p, p.x, p.y, p._fields)
print(Point._make([3, 4]))
print(p._replace(y=9))


class TD(TypedDict):
    a: int
    b: str


print(TD.__annotations__)


class Proto(Protocol):
    def go(self) -> int:
        ...


@runtime_checkable
class Closeable(Protocol):
    def close(self) -> None:
        ...


print(isinstance(io.StringIO(), Closeable))
print(issubclass(Proto, Protocol))


def annotated(a: int, b: str = "x") -> bool:
    return True


print(get_type_hints(annotated))


class Box(Generic[T]):
    def __init__(self, item: T):
        self.item = item


print(Box(1).item, Box[int])
print(ClassVar[int])
print(typing.get_origin(int | None) if hasattr(typing, "get_origin") else "no get_origin")
print(typing.get_args(int | str))
print(typing.Optional[int] == Union[int, None])
print(typing.List[int] != typing.List[str])
print(typing.cast(int, 1))
print(typing.Hashable is not None)
print(typing.Iterable[int])
print(typing.Mapping[str, int])
print(typing.Sequence[int])
print(typing.Type[int])
print(typing.Callable[[int], str])
print(typing.AnyStr)
print(typing.TypeVar.__name__)
print(typing.final.__name__)
print(typing.runtime_checkable.__name__)
print(Tuple[int, int].__name__)
print(List[int].__name__)
print(typing.Tuple[int, int].__qualname__)

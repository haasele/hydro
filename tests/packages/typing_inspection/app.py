from typing import Annotated, Literal, Union

from typing_inspection import typing_objects
from typing_inspection.introspection import get_literal_values, is_union_origin

print("literal", list(get_literal_values(Literal[1, "a", True])))
print("union", is_union_origin(Union[int, str]))
print("annotated", typing_objects.is_annotated(Annotated[int, "meta"]))
print("typealiastype", typing_objects.is_typealiastype(int))
print("literals", typing_objects.is_literal(Literal[1]))
print("names", typing_objects.is_typevar.__name__ if hasattr(typing_objects, "is_typevar") else "n/a")

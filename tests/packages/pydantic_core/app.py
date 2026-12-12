import pydantic_core
from pydantic_core import SchemaValidator, ValidationError, core_schema

schema = core_schema.typed_dict_schema(
    {
        "x": core_schema.typed_dict_field(core_schema.int_schema()),
        "y": core_schema.typed_dict_field(core_schema.str_schema(), required=False),
    }
)
validator = SchemaValidator(schema)
print("valid", validator.validate_python({"x": "3", "y": "ok"}))
print("json", validator.validate_json('{"x": 4}'))

try:
    validator.validate_python({"x": "not-an-int"})
except ValidationError as exc:
    print("errors", exc.error_count())
    first = exc.errors()[0]
    print("first", first["type"], list(first["loc"]))

print("from_json", pydantic_core.from_json('{"a": [1, 2]}'))
print("to_json", pydantic_core.to_json({"b": 2}).decode())
print("version", pydantic_core.__version__)

import jsonschema
from jsonschema import Draft202012Validator

schema = {
    "type": "object",
    "properties": {
        "name": {"type": "string", "minLength": 1},
        "age": {"type": "integer", "minimum": 0},
        "email": {"type": "string", "format": "email"},
    },
    "required": ["name", "age"],
    "additionalProperties": False,
}

good = {"name": "Ada", "age": 36}
print("validator", jsonschema.validators.validator_for(schema).__name__)
print("valid", Draft202012Validator(schema).is_valid(good))
Draft202012Validator.check_schema(schema)
print("schema_ok", True)

bad = {"age": -3, "extra": True}
errors = sorted(Draft202012Validator(schema).iter_errors(bad), key=lambda e: list(e.path))
print("count", len(errors))
for error in errors:
    print("error", list(error.path), error.validator, error.message.replace("{'age': -3, 'extra': True}", "<instance>"))

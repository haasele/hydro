from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator


class User(BaseModel):
    model_config = ConfigDict(str_strip_whitespace=True)

    name: str = Field(min_length=2)
    age: int = Field(ge=0, lt=150)
    role: Literal["admin", "user"] = "user"
    tags: list[str] = []
    score: Annotated[float, Field(gt=0)] = 1.0

    @field_validator("name")
    @classmethod
    def title_case(cls, value: str) -> str:
        return value.title()


user = User(name=" ada lovelace ", age=36, tags=["math"], score=2.5)
print("model", user)
print("dump", user.model_dump())
print("json", user.model_dump_json())
print("partial", user.model_dump(exclude={"tags"}))
print("copy", user.model_copy(update={"age": 37}).age)

try:
    User(name="x", age=-1, role="admin", score=0)
except ValidationError as exc:
    print("errors", exc.error_count())
    for error in exc.errors():
        print("error", list(error["loc"]), error["type"])

schema = User.model_json_schema()
print("schema", sorted(schema["properties"]), schema["required"])
print("rebuild", User.model_validate({"name": " grace ", "age": 85}).name)

from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

schema = {"$id": "urn:example:root", "type": "object"}
resource = Resource.from_contents(schema, default_specification=DRAFT202012)
registry = Registry().with_resource("urn:example:root", resource)
resolved = registry.resolver().lookup("urn:example:root")
print("contents", resolved.contents["type"])

inline = Registry().with_contents({"type": "integer"})
print("inline", inline.resolver().lookup("").contents["type"])

try:
    Registry().resolver().lookup("urn:missing")
except Exception as exc:
    print("missing", type(exc).__name__)

print("draft", DRAFT202012.name if hasattr(DRAFT202012, "name") else str(DRAFT202012))

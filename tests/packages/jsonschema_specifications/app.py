from jsonschema_specifications import REGISTRY

uri = "https://json-schema.org/draft/2020-12/schema"
retrieved = REGISTRY.get_or_retrieve(uri)
print("uri", retrieved.value.contents["$id"])
print("type", retrieved.value.contents["$schema"])

for name in [
    "https://json-schema.org/draft/2020-12/schema",
    "https://json-schema.org/draft/2019-09/schema",
]:
    found = REGISTRY.get_or_retrieve(name)
    print("draft", name.rsplit("/", 2)[-2], found.value.contents.get("$id"))

import yaml

document = """
project: hydro
version: 1
enabled: true
matrix:
  python: [3.13, 3.14]
  platforms:
    - linux
    - macos
nested:
  empty: {}
  none: null
"""
data = yaml.safe_load(document)
print("project", data["project"], data["version"], data["enabled"])
print("matrix", data["matrix"]["python"], data["matrix"]["platforms"])
print("nested", data["nested"])

text = yaml.safe_dump(data, sort_keys=True, default_flow_style=False)
print("dumped")
print(text)

print("roundtrip", yaml.safe_load(text) == data)
docs = list(yaml.safe_load_all("---\na: 1\n---\nb: 2\n"))
print("documents", docs)
print("types", yaml.safe_load("- 1\n- two\n- true"))
try:
    yaml.safe_load("a: [1, 2")
except yaml.YAMLError as exc:
    print("error", type(exc).__name__)

import tomlkit
from tomlkit import array, table

src = """
[project]
name = "hydro"
version = "1.0.0"
dependencies = ["six", "attrs"]

[tool.demo]
ratio = 0.5
flags = [true, false]
"""
doc = tomlkit.parse(src)
print("name", doc["project"]["name"])
print("deps", list(doc["project"]["dependencies"]))
doc["project"]["version"] = "1.1.0"
doc["project"]["dependencies"].append("requests")
tool = table()
tool["ratio"] = 0.25
tags = array()
tags.extend(["a", "b"])
tool["tags"] = tags
doc["tool"]["extra"] = tool
doc["tool"]["demo"]["flags"].append(True)
out = tomlkit.dumps(doc)
print(out)
print("roundtrip", tomlkit.parse(out)["project"]["version"])
print("item", tomlkit.item({"nested": [1, 2]})["nested"][0])

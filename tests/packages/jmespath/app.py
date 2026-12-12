import jmespath

data = {
    "a": {"b": [{"c": 1}, {"c": 2}]},
    "items": [
        {"name": "x", "n": 2, "tags": ["a"]},
        {"name": "y", "n": 5, "tags": ["b", "c"]},
        {"name": "z", "n": 1, "tags": []},
    ],
}

print("nested", jmespath.search("a.b[1].c", data))
print("filter", jmespath.search("items[?n > `3`].name", data))
print("sort", jmespath.search("sort_by(items, &n)[].name", data))
print("length", jmespath.search("length(items)", data))
print("map", jmespath.search("items[].tags[]", data))
print("function", jmespath.search("max_by(items, &n).name", data))

expression = jmespath.compile("items[?contains(name, 'x')].n")
print("compiled", expression.search(data))
print("tokenize", [token["type"] for token in jmespath.lexer.Lexer().tokenize("a.b")][:4])

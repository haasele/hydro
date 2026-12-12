import json

import jiter

data = jiter.from_json(b'{"a": 1, "b": [true, null, "x"], "c": 1.5}')
print("data", data)
print("to_json", json.dumps(data, sort_keys=True))
print("partial", jiter.from_json(b'{"a": 1', partial_mode="trailing-strings"))
jiter.cache_clear()
print("cache", jiter.cache_usage() > 0)

try:
    jiter.from_json(b"{invalid")
except ValueError as exc:
    print("error", type(exc).__name__)

print("typed", jiter.from_json(b"[1, 2, 3]"))

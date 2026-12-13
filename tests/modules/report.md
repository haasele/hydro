# Standard-library module behaviour under CPython and Hydro

Oracle CPython 3.14.9; Hydro `tea`; options `{"aot": false, "only": null, "timeout": 90.0}`.

Each program exercises one module's public API and must print identical, deterministic stdout under the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary, all exiting 0.

## Summary

| Status | Modules |
| --- | ---: |
| output_diff | 1 |
| pass | 66 |
| runtime_error | 1 |
| **Total** | 68 |

## Modules

| Module | Status | First difference / cause |
| --- | --- | --- |
| `abc` | pass | - |
| `argparse` | pass | - |
| `array` | pass | - |
| `asyncio` | pass | - |
| `bisect` | pass | - |
| `codecs` | pass | - |
| `collections` | pass | - |
| `configparser` | pass | - |
| `contextlib` | pass | - |
| `copy` | pass | - |
| `csv` | pass | - |
| `dataclasses` | pass | - |
| `datetime` | pass | - |
| `decimal` | pass | - |
| `difflib` | pass | - |
| `ellipsis` | pass | - |
| `email` | pass | - |
| `email_message` | pass | - |
| `enum` | pass | - |
| `fnmatch` | pass | - |
| `fractions` | pass | - |
| `functools` | pass | - |
| `glob` | pass | - |
| `gzip` | pass | - |
| `hashlib` | runtime_error | jit: AttributeError: 'NoneType' object has no attribute 'hexdigest' |
| `heapq` | pass | - |
| `html` | pass | - |
| `http` | pass | - |
| `inspect` | pass | - |
| `io` | pass | - |
| `itertools` | pass | - |
| `json` | pass | - |
| `keyword` | pass | - |
| `logging` | pass | - |
| `math` | pass | - |
| `operator` | pass | - |
| `os.path` | pass | - |
| `os` | output_diff | --- cpython +++ jit @@ -23,5 +23,5 @@ 0 0 -False +True PathLike pathlike pathlike |
| `pathlib` | pass | - |
| `pickle` | pass | - |
| `pprint` | pass | - |
| `queue` | pass | - |
| `random` | pass | - |
| `re` | pass | - |
| `shlex` | pass | - |
| `shutil` | pass | - |
| `socket` | pass | - |
| `sqlite3` | pass | - |
| `ssl` | pass | - |
| `statistics` | pass | - |
| `string` | pass | - |
| `struct` | pass | - |
| `subprocess` | pass | - |
| `tarfile` | pass | - |
| `tempfile` | pass | - |
| `textwrap` | pass | - |
| `threading` | pass | - |
| `time` | pass | - |
| `traceback` | pass | - |
| `types` | pass | - |
| `typing` | pass | - |
| `unicodedata` | pass | - |
| `urllib.parse` | pass | - |
| `uuid` | pass | - |
| `warnings` | pass | - |
| `xml.etree` | pass | - |
| `zipfile` | pass | - |
| `zlib` | pass | - |

# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| compile_error | 9 |
| runtime_error | 8 |
| **Total** | 17 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 2 | `packaging` | pure | 26.4 | runtime_error | jit: Exception: unopened group |
| 4 | `certifi` | pure | 2026.11.20 | runtime_error | jit: AttributeError: module 'importlib.resources' has no attribute '_traversable_enter' |
| 5 | `idna` | pure | 3.22 | runtime_error | jit: LookupError: unknown encoding: punycode |
| 16 | `pydantic` | pure | 2.14.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 21 | `anyio` | pure | 4.16.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 39 | `starlette` | pure | 1.10.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 42 | `jinja2` | pure | 3.1.6 | compile_error | jit: error[HYD0102]: unsupported operand type(s) for +: 'bytes' and 'str' |
| 46 | `platformdirs` | pure | 4.14.10 | runtime_error | jit: AttributeError: 'Path' object has no attribute 'anchor' |
| 49 | `pathspec` | pure | 1.1.1 | runtime_error | jit: NameError: name 'deprecated' is not defined |
| 50 | `filelock` | pure | 4.5.1 | runtime_error | jit: TypeError: object.__new__() takes exactly one argument (the type to instantiate) |
| 52 | `markdown-it-py` | pure | 4.3.0 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 54 | `tomlkit` | pure | 0.15.3 | runtime_error | jit: AttributeError: type object 'float' has no attribute '__eq__' |
| 63 | `fastapi` | pure | 0.168.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 69 | `pydantic-settings` | pure | 2.16.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 87 | `tenacity` | pure | 9.2.1 | compile_error | jit: error[HYD0002]: module 'tornado' not found: not supported on the import search path |
| 92 | `pyparsing` | pure | 3.3.3 | compile_error | jit: error[HYD0002]: 'from pyparsing.exceptions import *' is not supported while 'pyparsing.exceptions' is st… |
| 96 | `openai` | pure | 3.68.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |

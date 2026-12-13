# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| pass | 1 |
| runtime_error | 8 |
| **Total** | 9 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 1 | `boto3` | pure | 1.43.117 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 8 | `requests` | pure | 2.34.2 | runtime_error | jit: TypeError: cannot convert dictionary update sequence element #0 to a sequence |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | runtime_error | jit: TypeError: int() argument must be a string, a bytes-like object or a real number, not 'Decimal' |
| 29 | `attrs` | pure | 26.1.0 | pass | - |
| 42 | `jinja2` | pure | 3.1.6 | runtime_error | jit: TypeError: str.join() takes exactly one argument (2 given) |
| 45 | `jsonschema` | pure | 4.26.0 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 48 | `jsonschema-specifications` | pure | 2025.9.1 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 87 | `tenacity` | pure | 9.2.1 | runtime_error | jit: NameError: name 'reduction' is not defined |
| 92 | `pyparsing` | pure | 3.3.3 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |

# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| output_diff | 1 |
| pass | 1 |
| runtime_error | 5 |
| **Total** | 7 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 11 | `pluggy` | pure | 1.7.0 | pass | - |
| 29 | `attrs` | pure | 26.1.0 | output_diff | stdout differs: jit |
| 42 | `jinja2` | pure | 3.1.6 | runtime_error | jit: UnboundLocalError: cannot access local variable 'bucket' where it is not associated with a value |
| 45 | `jsonschema` | pure | 4.26.0 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 48 | `jsonschema-specifications` | pure | 2025.9.1 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 87 | `tenacity` | pure | 9.2.1 | runtime_error | jit: NameError: name 'reduction' is not defined |
| 92 | `pyparsing` | pure | 3.3.3 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |

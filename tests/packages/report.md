# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| pass | 7 |
| runtime_error | 1 |
| **Total** | 8 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 31 | `httpx` | pure | 0.29.0 | pass | - |
| 32 | `httpcore` | pure | 1.0.9 | pass | - |
| 35 | `pyjwt` | pure | 2.15.1 | pass | - |
| 38 | `tzdata` | pure | 2026.6 | pass | - |
| 39 | `starlette` | pure | 1.10.0 | runtime_error | jit: TypeError: ParseResult() takes no arguments |
| 54 | `tomlkit` | pure | 0.15.3 | pass | - |
| 55 | `rich` | pure | 15.0.0 | pass | - |
| 74 | `pyasn1` | pure | 0.6.5 | pass | - |

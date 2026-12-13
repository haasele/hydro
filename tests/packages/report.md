# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| output_diff | 1 |
| pass | 4 |
| runtime_error | 3 |
| **Total** | 8 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 15 | `pygments` | pure | 2.21.0 | runtime_error | jit: Exception: backreferences are not supported |
| 19 | `click` | pure | 8.5.1 | pass | - |
| 21 | `anyio` | pure | 4.16.0 | runtime_error | jit: NameError: name 'TaskGroup' is not defined |
| 22 | `typing-inspection` | pure | 0.4.5 | pass | - |
| 46 | `platformdirs` | pure | 4.14.10 | pass | - |
| 49 | `pathspec` | pure | 1.1.1 | output_diff | stdout differs: jit |
| 50 | `filelock` | pure | 4.5.1 | runtime_error | jit: NameError: name 'name' is not defined |
| 52 | `markdown-it-py` | pure | 4.3.0 | pass | - |

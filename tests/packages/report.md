# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| compile_error | 3 |
| runtime_error | 4 |
| **Total** | 7 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 1 | `boto3` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module 'ssl' has no attribute 'OP_NO_TICKET' |
| 4 | `certifi` | pure | 2026.11.20 | runtime_error | jit: AttributeError: module 'importlib.resources' has no attribute '_traversable_enter' |
| 6 | `urllib3` | pure | 2.8.0 | runtime_error | jit: TypeError: NamedTuple() takes no arguments |
| 8 | `requests` | pure | 2.34.2 | runtime_error | jit: AttributeError: module 'codecs' has no attribute 'BufferedIncrementalEncoder' |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | compile_error | jit: error[HYD0201]: module 'fractions' has no attribute 'gcd' |
| 27 | `botocore` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module 'ssl' has no attribute 'OP_NO_TICKET' |
| 32 | `httpcore` | pure | 1.0.9 | runtime_error | jit: ValueError: call stack is not deep enough |

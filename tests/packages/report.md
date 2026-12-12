# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| pass | 5 |
| runtime_error | 3 |
| **Total** | 8 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 1 | `boto3` | pure | 1.43.117 | runtime_error | jit: TypeError: class base of 'DocStringParser' must be a class object or None, got 'function' |
| 2 | `packaging` | pure | 26.4 | pass | - |
| 4 | `certifi` | pure | 2026.11.20 | pass | - |
| 5 | `idna` | pure | 3.22 | pass | - |
| 8 | `requests` | pure | 2.34.2 | runtime_error | jit: TypeError: 'CodecInfo' object is not subscriptable |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | runtime_error | jit: ValueError: Can't create weekday with n==0 |
| 28 | `six` | pure | 1.17.0 | pass | - |
| 34 | `python-dotenv` | pure | 1.2.4 | pass | - |

# Standard-library module behaviour under CPython and Hydro

Oracle CPython 3.14.9; Hydro `tea`; options `{"aot": true, "only": "gzip", "timeout": 120.0}`.

Each program exercises one module's public API and must print identical, deterministic stdout under the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary, all exiting 0.

## Summary

| Status | Modules |
| --- | ---: |
| runtime_error | 1 |
| **Total** | 1 |

## Modules

| Module | Status | First difference / cause |
| --- | --- | --- |
| `gzip` | runtime_error | jit: AttributeError: '_GzipReader' object has no attribute 'readline' |

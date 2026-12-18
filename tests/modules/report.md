# Standard-library module behaviour under CPython and Hydro

Oracle CPython 3.14.9; Hydro `tea`; options `{"aot": true, "only": "asyncio_switch,asyncio_fast,asyncio_lock_contention", "timeout": 120.0}`.

Each program exercises one module's public API and must print identical, deterministic stdout under the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary, all exiting 0.

## Summary

| Status | Modules |
| --- | ---: |
| pass | 3 |
| **Total** | 3 |

## Modules

| Module | Status | First difference / cause |
| --- | --- | --- |
| `asyncio_fast` | pass | - |
| `asyncio_lock_contention` | pass | - |
| `asyncio_switch` | pass | - |

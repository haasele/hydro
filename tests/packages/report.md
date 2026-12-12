# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| compile_error | 20 |
| output_diff | 1 |
| runtime_error | 8 |
| **Total** | 29 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 50 | `filelock` | pure | 4.5.1 | runtime_error | jit: TypeError: object.__new__() takes exactly one argument (the type to instantiate) |
| 51 | `jmespath` | pure | 1.1.0 | runtime_error | jit: TypeError: object.__init__() takes exactly one argument (the instance to initialize) |
| 52 | `markdown-it-py` | pure | 4.3.0 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 54 | `tomlkit` | pure | 0.15.3 | runtime_error | jit: AttributeError: type object 'float' has no attribute '__eq__' |
| 55 | `rich` | pure | 15.0.0 | compile_error | jit: error[HYD0002]: '@rich_repr' is not supported: Hydro cannot synthesize the generated __repr__ |
| 56 | `fsspec` | pure | 2026.9.0 | compile_error | jit: error[HYD0002]: module 'fsspec.asyn' is not supported yet |
| 57 | `mdurl` | pure | 0.1.2 | output_diff | stdout differs: jit |
| 58 | `annotated-doc` | pure | 0.0.7 | runtime_error | jit: KeyError: 'name' |
| 60 | `aiobotocore` | pure | 3.10.0 | compile_error | jit: error[HYD0002]: module 'six.moves' not found: not supported on the import search path |
| 63 | `fastapi` | pure | 0.168.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 64 | `websockets` | native | 17.4 | runtime_error | jit: NameError: name 'SecurityError' is not defined |
| 69 | `pydantic-settings` | pure | 2.16.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 70 | `aiosignal` | pure | 1.4.0 | runtime_error | jit: TypeError: _GenericAlias() takes no arguments |
| 72 | `googleapis-common-protos` | pure | 1.76.0 | compile_error | jit: error[HYD0201]: module 'google.protobuf.pyext' does not export a function named '_message' |
| 73 | `tqdm` | pure | 4.70.1 | compile_error | jit: error[HYD0201]: module 'multiprocessing' has no attribute 'RLock' |
| 74 | `pyasn1` | pure | 0.6.5 | compile_error | jit: error[HYD0102]: type mismatch: bool result used where bytes is expected |
| 75 | `pytz` | pure | 2026.6 | compile_error | jit: error[HYD0201]: module 'collections' has no attribute 'Mapping' |
| 76 | `httpx2` | pure | 2.18.1 | compile_error | jit: error[HYD0002]: '@rich_repr' is not supported: Hydro cannot synthesize the generated __repr__ |
| 77 | `truststore` | pure | 0.10.5 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 78 | `httpcore2` | pure | 2.18.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 81 | `google-auth` | pure | 2.63.5 | compile_error | jit: error[HYD0002]: module 'requests.packages.urllib3.util.ssl_' not found: not supported on the import sear… |
| 87 | `tenacity` | pure | 9.2.1 | compile_error | jit: error[HYD0002]: module 'tornado' not found: not supported on the import search path |
| 92 | `pyparsing` | pure | 3.3.3 | compile_error | jit: error[HYD0002]: 'from pyparsing.exceptions import *' is not supported while 'pyparsing.exceptions' is st… |
| 93 | `psutil` | native | 7.2.2 | compile_error | jit: error[HYD0002]: module 'psutil._psutil_windows' not found: not supported on the import search path |
| 95 | `zipp` | pure | 4.1.2 | runtime_error | jit: ValueError: Can't close the ZIP file while there is an open writing handle on it. Close the writing hand… |
| 96 | `openai` | pure | 3.68.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 97 | `watchfiles` | native | 1.3.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 98 | `grpcio-status` | pure | 1.86.0 | compile_error | jit: error[HYD0201]: module 'google.protobuf.pyext' does not export a function named '_message' |
| 99 | `importlib-metadata` | pure | 10.2.0 | compile_error | jit: error[HYD0103]: pathlib.Path() takes 0 to 1 argument(s) (2 given) |

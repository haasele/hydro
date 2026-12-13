# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| compile_error | 20 |
| not_testable_offline | 4 |
| pass | 32 |
| runtime_error | 34 |
| **Total** | 90 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 1 | `boto3` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 2 | `packaging` | pure | 26.4 | pass | - |
| 3 | `typing-extensions` | pure | 4.16.0 | pass | - |
| 4 | `certifi` | pure | 2026.11.20 | pass | - |
| 5 | `idna` | pure | 3.22 | pass | - |
| 6 | `urllib3` | pure | 2.8.0 | runtime_error | jit: NameError: name 'zstd' is not defined |
| 7 | `charset-normalizer` | native | 3.5.3 | runtime_error | jit: ImportError: module definition 'cd' uses Py_mod_create, which is not supported |
| 8 | `requests` | pure | 2.34.2 | runtime_error | jit: NameError: name 'zstd' is not defined |
| 9 | `cryptography` | native | 51.0.1 | runtime_error | jit: TypeError: NULL bytes buffer with a non-zero length |
| 10 | `pyyaml` | native | 6.0.4 | pass | - |
| 11 | `pluggy` | pure | 1.7.0 | pass | - |
| 12 | `cffi` | native | 2.1.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 15 | `pygments` | pure | 2.21.0 | runtime_error | jit: NameError: name 'PythonLexer' is not defined |
| 16 | `pydantic` | pure | 2.14.4 | runtime_error | jit: NameError: name 'FieldValidatorModes' is not defined |
| 17 | `pydantic-core` | native | 2.50.5 | runtime_error | jit: TypeError: catching classes that do not inherit from BaseException is not allowed |
| 18 | `numpy` | native | 2.5.5 | runtime_error | jit: ImportError: Something is wrong with the numpy installation. While importing we detected an older versio… |
| 19 | `click` | pure | 8.5.1 | pass | - |
| 20 | `setuptools` | pure | 84.2.1 | not_testable_offline | build-backend internals; exercised by Tea packaging, not a runtime application |
| 21 | `anyio` | pure | 4.16.0 | runtime_error | jit: NameError: name 'AsyncBackend' is not defined |
| 22 | `typing-inspection` | pure | 0.4.5 | pass | - |
| 24 | `pytest` | pure | 9.2.0 | runtime_error | jit: NotImplementedError: pytest.main() is not implemented in Hydro (called with 1 argument(s)): the runtime… |
| 25 | `h11` | pure | 0.16.0 | pass | - |
| 27 | `botocore` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 28 | `six` | pure | 1.17.0 | pass | - |
| 29 | `attrs` | pure | 26.1.0 | pass | - |
| 30 | `markupsafe` | native | 3.0.4 | runtime_error | jit: RuntimeError: extension function failed |
| 31 | `httpx` | pure | 0.29.0 | pass | - |
| 32 | `httpcore` | pure | 1.0.9 | runtime_error | jit: NameError: name 'AsyncBackend' is not defined |
| 33 | `protobuf` | native | 7.37.0 | compile_error | jit: error[HYD0103]: codecs.raw_unicode_escape_decode() takes 1 to 2 argument(s) (3 given) |
| 34 | `python-dotenv` | pure | 1.2.4 | pass | - |
| 35 | `pyjwt` | pure | 2.15.1 | pass | - |
| 37 | `opentelemetry-api` | pure | 1.46.1 | compile_error | jit: error[HYD0201]: module 'importlib.metadata' has no attribute 'EntryPoints' |
| 38 | `tzdata` | pure | 2026.6 | pass | - |
| 39 | `starlette` | pure | 1.10.0 | runtime_error | jit: NameError: name 'AsyncBackend' is not defined |
| 40 | `pandas` | native | 3.1.2 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 41 | `pillow` | native | 13.0.0 | runtime_error | jit: TypeError: object.__new__() takes exactly one argument (the type to instantiate) |
| 42 | `jinja2` | pure | 3.1.6 | runtime_error | jit: RuntimeError: extension function failed |
| 43 | `uvicorn` | pure | 0.56.0 | compile_error | jit: error[HYD0002]: module 'uvicorn.logging' is not supported yet |
| 45 | `jsonschema` | pure | 4.26.0 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 46 | `platformdirs` | pure | 4.14.10 | pass | - |
| 48 | `jsonschema-specifications` | pure | 2025.9.1 | runtime_error | jit: AttributeError: extension module 'rpds' has no attribute 'rpds' |
| 49 | `pathspec` | pure | 1.1.1 | pass | - |
| 50 | `filelock` | pure | 4.5.1 | runtime_error | jit: NameError: name 'FrameType' is not defined |
| 51 | `jmespath` | pure | 1.1.0 | pass | - |
| 52 | `markdown-it-py` | pure | 4.3.0 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 53 | `pip` | pure | 26.3.1 | not_testable_offline | installer CLI: exercising it offline needs an index and build toolchain; no importable application surface |
| 54 | `tomlkit` | pure | 0.15.3 | pass | - |
| 55 | `rich` | pure | 15.0.0 | runtime_error | jit: TypeError: 'Field' object is not subscriptable |
| 56 | `fsspec` | pure | 2026.9.0 | runtime_error | jit: AttributeError: module 'asyncio' has no attribute 'TimeoutError' |
| 57 | `mdurl` | pure | 0.1.2 | pass | - |
| 58 | `annotated-doc` | pure | 0.0.7 | pass | - |
| 59 | `multidict` | native | 7.2.1 | pass | - |
| 60 | `aiobotocore` | pure | 3.10.0 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 61 | `yarl` | native | 1.25.1 | pass | - |
| 62 | `aiohttp` | native | 3.14.5 | compile_error | jit: error[HYD0103]: asyncio.current_task() takes 0 argument(s) (1 given) |
| 63 | `fastapi` | pure | 0.168.0 | compile_error | jit: error[HYD0201]: module 'importlib.metadata' has no attribute 'EntryPoints' |
| 64 | `websockets` | native | 17.4 | runtime_error | jit: AttributeError: module 'asyncio' has no attribute 'Protocol' |
| 66 | `python-multipart` | pure | 0.0.34 | pass | - |
| 67 | `frozenlist` | native | 1.8.0 | pass | - |
| 68 | `sniffio` | pure | 1.3.1 | pass | - |
| 69 | `pydantic-settings` | pure | 2.16.4 | compile_error | jit: error[HYD0201]: module 'argparse' has no attribute '_SubParsersAction' |
| 70 | `aiosignal` | pure | 1.4.0 | pass | - |
| 72 | `googleapis-common-protos` | pure | 1.76.0 | compile_error | jit: error[HYD0103]: codecs.raw_unicode_escape_decode() takes 1 to 2 argument(s) (3 given) |
| 73 | `tqdm` | pure | 4.70.1 | pass | - |
| 74 | `pyasn1` | pure | 0.6.5 | pass | - |
| 75 | `pytz` | pure | 2026.6 | pass | - |
| 76 | `httpx2` | pure | 2.18.1 | pass | - |
| 77 | `truststore` | pure | 0.10.5 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 78 | `httpcore2` | pure | 2.18.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 80 | `ruff` | pure | 0.17.7 | not_testable_offline | Rust CLI wheel with no Python import surface |
| 81 | `google-auth` | pure | 2.63.5 | compile_error | jit: error[HYD0002]: module 'requests.packages.urllib3.util.ssl_' not found: not supported on the import sear… |
| 82 | `lxml` | native | 6.2.1 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/lxml/etree.cp… |
| 83 | `trove-classifiers` | pure | 2026.9.21.13 | pass | - |
| 84 | `jiter` | native | 0.19.0 | runtime_error | jit: AttributeError: extension module 'jiter' has no attribute 'jiter' |
| 85 | `sqlalchemy` | native | 2.1.10 | compile_error | jit: error[HYD0103]: ColumnProperty() missing 1 required positional argument: 'column' |
| 86 | `scipy` | native | 1.18.1 | compile_error | jit: error[HYD0002]: 'from scipy.linalg._fblas_64 import *' is not supported for a module that is not loaded |
| 87 | `tenacity` | pure | 9.2.1 | runtime_error | jit: TypeError: flaky_success() missing 3 required keyword-only arguments: ' capture0', ' capture1', and ' ca… |
| 88 | `hatchling` | pure | 1.33.0 | not_testable_offline | build-backend internals; no runtime application surface |
| 89 | `pyarrow` | native | 26.0.1 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/pyarrow/libar… |
| 90 | `greenlet` | native | 3.5.6 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/greenlet/_gre… |
| 91 | `regex` | native | 2026.12.10 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/regex/_regex.… |
| 92 | `pyparsing` | pure | 3.3.3 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 93 | `psutil` | native | 7.2.2 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/psutil/_psuti… |
| 95 | `zipp` | pure | 4.1.2 | runtime_error | jit: ValueError: I/O operation on closed file. |
| 96 | `openai` | pure | 3.68.0 | compile_error | jit: error[HYD0201]: module 'os' has no attribute 'path' |
| 97 | `watchfiles` | native | 1.3.0 | runtime_error | jit: NameError: name 'AsyncBackend' is not defined |
| 98 | `grpcio-status` | pure | 1.86.0 | compile_error | jit: error[HYD0103]: codecs.raw_unicode_escape_decode() takes 1 to 2 argument(s) (3 given) |
| 99 | `importlib-metadata` | pure | 10.2.0 | runtime_error | jit: AttributeError: module 'email' has no attribute 'message' |
| 100 | `grpcio` | native | 1.86.0 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/grpc/_cython/… |

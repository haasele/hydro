# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
| compile_error | 47 |
| cpython_fail | 10 |
| not_testable_offline | 4 |
| output_diff | 2 |
| pass | 5 |
| runtime_error | 32 |
| **Total** | 100 |

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
| 1 | `boto3` | pure | 1.43.117 | compile_error | jit: error[HYD0002]: module 'six.moves' not found: not supported on the import search path |
| 2 | `packaging` | pure | 26.4 | runtime_error | jit: Exception: unrecognized flag |
| 3 | `typing-extensions` | pure | 4.16.0 | pass | - |
| 4 | `certifi` | pure | 2026.11.20 | compile_error | jit: error[HYD0201]: module 'importlib.resources' has no attribute 'as_file' |
| 5 | `idna` | pure | 3.22 | runtime_error | jit: Exception: unrecognized escape sequence |
| 6 | `urllib3` | pure | 2.8.0 | compile_error | jit: error[HYD0002]: module 'urllib3.connectionpool' is not supported yet |
| 7 | `charset-normalizer` | native | 3.5.3 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/charset_norma… |
| 8 | `requests` | pure | 2.34.2 | compile_error | jit: error[HYD0002]: module 'urllib3.connectionpool' is not supported yet |
| 9 | `cryptography` | native | 51.0.1 | compile_error | jit: error[HYD0201]: module 'cryptography.hazmat.bindings._rust' does not export a function named 'exceptions' |
| 10 | `pyyaml` | native | 6.0.4 | runtime_error | jit: TypeError: object.__init__() takes exactly one argument (the instance to initialize) |
| 11 | `pluggy` | pure | 1.7.0 | runtime_error | jit: AttributeError: 'function' object has no attribute '__get__' |
| 12 | `cffi` | native | 2.1.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | compile_error | jit: error[HYD0002]: module 'six.moves' not found: not supported on the import search path |
| 14 | `pycparser` | pure | 3.12 | cpython_fail | AttributeError: 'TypeDecl' object has no attribute 'names' |
| 15 | `pygments` | pure | 2.21.0 | runtime_error | jit: Exception: backreferences are not supported |
| 16 | `pydantic` | pure | 2.14.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 17 | `pydantic-core` | native | 2.50.5 | runtime_error | jit: NameError: name 'SchemaValidator' is not defined |
| 18 | `numpy` | native | 2.5.5 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 19 | `click` | pure | 8.5.1 | runtime_error | jit: TypeError: class base of 'TextWrapper' must be a class object or None, got 'function' |
| 20 | `setuptools` | pure | 84.2.1 | not_testable_offline | build-backend internals; exercised by Tea packaging, not a runtime application |
| 21 | `anyio` | pure | 4.16.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 22 | `typing-inspection` | pure | 0.4.5 | output_diff | stdout differs: jit |
| 23 | `annotated-types` | pure | 0.8.0 | cpython_fail | AttributeError: 'Predicate' object has no attribute 'fn' |
| 24 | `pytest` | pure | 9.2.0 | runtime_error | jit: NotImplementedError: pytest.main() is not implemented in Hydro (called with 1 argument(s)): the runtime… |
| 25 | `h11` | pure | 0.16.0 | runtime_error | jit: TypeError: __class__ assignment only supported for mutable types or ModuleType subclasses |
| 26 | `iniconfig` | pure | 2.3.1 | cpython_fail | TypeError: 'SectionWrapper' object does not support item assignment |
| 27 | `botocore` | pure | 1.43.117 | compile_error | jit: error[HYD0002]: module 'six.moves' not found: not supported on the import search path |
| 28 | `six` | pure | 1.17.0 | pass | - |
| 29 | `attrs` | pure | 26.1.0 | runtime_error | jit: AttributeError: 'function' object has no attribute '__get__' |
| 30 | `markupsafe` | native | 3.0.4 | runtime_error | jit: RuntimeError: extension function failed |
| 31 | `httpx` | pure | 0.29.0 | compile_error | jit: error[HYD0002]: '@rich_repr' is not supported: Hydro cannot synthesize the generated __repr__ |
| 32 | `httpcore` | pure | 1.0.9 | compile_error | jit: error[HYD0201]: module 'importlib.resources' has no attribute 'as_file' |
| 33 | `protobuf` | native | 7.37.0 | compile_error | jit: error[HYD0201]: module 'google.protobuf.pyext' does not export a function named '_message' |
| 34 | `python-dotenv` | pure | 1.2.4 | runtime_error | jit: TypeError: a bytes-like object is required, not 'str' |
| 35 | `pyjwt` | pure | 2.15.1 | compile_error | jit: error[HYD0201]: module 'cryptography.hazmat.bindings._rust' does not export a function named 'exceptions' |
| 36 | `s3transfer` | pure | 0.19.3 | cpython_fail | TypeError: TransferConfig.__init__() got an unexpected keyword argument 'max_concurrency' |
| 37 | `opentelemetry-api` | pure | 1.46.1 | compile_error | jit: error[HYD0201]: module 'importlib.metadata' has no attribute 'EntryPoints' |
| 38 | `tzdata` | pure | 2026.6 | runtime_error | jit: KeyError: 'No time zone found with key Europe/Paris' |
| 39 | `starlette` | pure | 1.10.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 40 | `pandas` | native | 3.1.2 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 41 | `pillow` | native | 13.0.0 | compile_error | jit: error[HYD0201]: module 'PIL' does not export a function named 'Image' |
| 42 | `jinja2` | pure | 3.1.6 | compile_error | jit: error[HYD0102]: unsupported operand type(s) for +: 'bytes' and 'str' |
| 43 | `uvicorn` | pure | 0.56.0 | compile_error | jit: error[HYD0201]: module 'asyncio' has no attribute 'iscoroutinefunction' |
| 44 | `rpds-py` | native | 2026.9.1 | cpython_fail | AttributeError: 'rpds.List' object has no attribute 'push_back' |
| 45 | `jsonschema` | pure | 4.26.0 | runtime_error | jit: AttributeError: 'function' object has no attribute '__get__' |
| 46 | `platformdirs` | pure | 4.14.10 | compile_error | jit: error[HYD0201]: module 'platformdirs._runtime' does not export a function named 'geteuid' |
| 47 | `referencing` | pure | 0.37.0 | cpython_fail | ValueError: too many values to unpack (expected 2) |
| 48 | `jsonschema-specifications` | pure | 2025.9.1 | runtime_error | jit: AttributeError: 'function' object has no attribute '__get__' |
| 49 | `pathspec` | pure | 1.1.1 | runtime_error | jit: NameError: name 'deprecated' is not defined |
| 50 | `filelock` | pure | 4.5.1 | compile_error | jit: error[HYD0201]: module 'threading' has no attribute 'TIMEOUT_MAX' |
| 51 | `jmespath` | pure | 1.1.0 | runtime_error | jit: TypeError: object.__init__() takes exactly one argument (the instance to initialize) |
| 52 | `markdown-it-py` | pure | 4.3.0 | runtime_error | jit: AttributeError: module 'html.entities' has no attribute 'html5' |
| 53 | `pip` | pure | 26.3.1 | not_testable_offline | installer CLI: exercising it offline needs an index and build toolchain; no importable application surface |
| 54 | `tomlkit` | pure | 0.15.3 | runtime_error | jit: AttributeError: type object 'float' has no attribute '__eq__' |
| 55 | `rich` | pure | 15.0.0 | compile_error | jit: error[HYD0002]: '@rich_repr' is not supported: Hydro cannot synthesize the generated __repr__ |
| 56 | `fsspec` | pure | 2026.9.0 | compile_error | jit: error[HYD0002]: module 'fsspec.asyn' is not supported yet |
| 57 | `mdurl` | pure | 0.1.2 | output_diff | stdout differs: jit |
| 58 | `annotated-doc` | pure | 0.0.7 | runtime_error | jit: KeyError: 'name' |
| 59 | `multidict` | native | 7.2.1 | runtime_error | jit: TypeError: type 'MultiMapping' is not subscriptable |
| 60 | `aiobotocore` | pure | 3.10.0 | compile_error | jit: error[HYD0002]: module 'six.moves' not found: not supported on the import search path |
| 61 | `yarl` | native | 1.25.1 | compile_error | jit: error[HYD0201]: module 'functools' has no attribute '_CacheInfo' |
| 62 | `aiohttp` | native | 3.14.5 | compile_error | jit: error[HYD0201]: module 'functools' has no attribute '_CacheInfo' |
| 63 | `fastapi` | pure | 0.168.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 64 | `websockets` | native | 17.4 | runtime_error | jit: NameError: name 'SecurityError' is not defined |
| 65 | `propcache` | native | 0.5.4 | cpython_fail | AttributeError: cached property is read-only |
| 66 | `python-multipart` | pure | 0.0.34 | pass | - |
| 67 | `frozenlist` | native | 1.8.0 | runtime_error | jit: AttributeError: 'FrozenList' object has no attribute 'append' |
| 68 | `sniffio` | pure | 1.3.1 | pass | - |
| 69 | `pydantic-settings` | pure | 2.16.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 70 | `aiosignal` | pure | 1.4.0 | runtime_error | jit: TypeError: _GenericAlias() takes no arguments |
| 71 | `aiohappyeyeballs` | pure | 2.7.1 | cpython_fail | TypeError: argument of type 'AddressFamily' is not a container or iterable |
| 72 | `googleapis-common-protos` | pure | 1.76.0 | compile_error | jit: error[HYD0201]: module 'google.protobuf.pyext' does not export a function named '_message' |
| 73 | `tqdm` | pure | 4.70.1 | compile_error | jit: error[HYD0201]: module 'multiprocessing' has no attribute 'RLock' |
| 74 | `pyasn1` | pure | 0.6.5 | compile_error | jit: error[HYD0102]: type mismatch: bool result used where bytes is expected |
| 75 | `pytz` | pure | 2026.6 | compile_error | jit: error[HYD0201]: module 'collections' has no attribute 'Mapping' |
| 76 | `httpx2` | pure | 2.18.1 | compile_error | jit: error[HYD0002]: '@rich_repr' is not supported: Hydro cannot synthesize the generated __repr__ |
| 77 | `truststore` | pure | 0.10.5 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 78 | `httpcore2` | pure | 2.18.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 79 | `wrapt` | native | 2.5.2 | cpython_fail | AttributeError: 'super' object has no attribute 'append' |
| 80 | `ruff` | pure | 0.17.7 | not_testable_offline | Rust CLI wheel with no Python import surface |
| 81 | `google-auth` | pure | 2.63.5 | compile_error | jit: error[HYD0002]: module 'requests.packages.urllib3.util.ssl_' not found: not supported on the import sear… |
| 82 | `lxml` | native | 6.2.1 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/lxml/etree.cp… |
| 83 | `trove-classifiers` | pure | 2026.9.21.13 | pass | - |
| 84 | `jiter` | native | 0.19.0 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/jiter/jiter.c… |
| 85 | `sqlalchemy` | native | 2.1.10 | compile_error | jit: error[HYD0103]: operator.methodcaller() takes 1 argument(s) (3 given) |
| 86 | `scipy` | native | 1.18.1 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 87 | `tenacity` | pure | 9.2.1 | compile_error | jit: error[HYD0002]: module 'tornado' not found: not supported on the import search path |
| 88 | `hatchling` | pure | 1.33.0 | not_testable_offline | build-backend internals; no runtime application surface |
| 89 | `pyarrow` | native | 26.0.1 | runtime_error | jit: ImportError: The pyarrow installation is not built with support for 'flight' (/home/lh/Documents/GitHub/… |
| 90 | `greenlet` | native | 3.5.6 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/greenlet/_gre… |
| 91 | `regex` | native | 2026.12.10 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/regex/_regex.… |
| 92 | `pyparsing` | pure | 3.3.3 | compile_error | jit: error[HYD0201]: type 'dict' has no method 'fromkeys' |
| 93 | `psutil` | native | 7.2.2 | compile_error | jit: error[HYD0002]: module 'psutil._psutil_windows' not found: not supported on the import search path |
| 94 | `pyasn1-modules` | pure | 0.4.2 | cpython_fail | AttributeError: module 'pyasn1_modules.rfc5280' has no attribute 'id_sha256' |
| 95 | `zipp` | pure | 4.1.2 | runtime_error | jit: ValueError: Can't close the ZIP file while there is an open writing handle on it. Close the writing hand… |
| 96 | `openai` | pure | 3.68.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 97 | `watchfiles` | native | 1.3.0 | compile_error | jit: error[HYD0002]: module '_interpreters' not found: not supported on the import search path |
| 98 | `grpcio-status` | pure | 1.86.0 | compile_error | jit: error[HYD0201]: module 'google.protobuf.pyext' does not export a function named '_message' |
| 99 | `importlib-metadata` | pure | 10.2.0 | compile_error | jit: error[HYD0103]: pathlib.Path() takes 0 to 1 argument(s) (2 given) |
| 100 | `grpcio` | native | 1.86.0 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/grpc/_cython/… |

# Top-100 PyPI applications under CPython and Hydro

Ranking: <https://hugovk.dev/top-pypi-packages/> (`https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json`), date **2026-12-01**. Oracle CPython 3.14.9; tag `tea tea`; site `/home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site`.

An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) the AOT binary all exit 0 with byte-identical stdout.

## Summary

| Status | Packages |
| --- | ---: |
<<<<<<< HEAD
| compile_error | 9 |
| runtime_error | 14 |
| **Total** | 23 |
=======
| compile_error | 3 |
| runtime_error | 4 |
| **Total** | 7 |
>>>>>>> origin/main

## Packages

| # | Package | Kind | Version | Status | Detail |
| ---: | --- | --- | --- | --- | --- |
<<<<<<< HEAD
| 7 | `charset-normalizer` | native | 3.5.3 | runtime_error | jit: ImportError: module definition 'cd' uses Py_mod_create, which is not supported |
| 9 | `cryptography` | native | 51.0.1 | compile_error | jit: error[HYD0201]: module 'cryptography.hazmat.bindings._rust' does not export a function named 'exceptions' |
| 10 | `pyyaml` | native | 6.0.4 | runtime_error | jit: TypeError: object.__init__() takes exactly one argument (the instance to initialize) |
| 12 | `cffi` | native | 2.1.1 | compile_error | jit: error[HYD0201]: module '_ctypes' has no attribute 'CopyComPointer' |
| 16 | `pydantic` | pure | 2.14.4 | compile_error | jit: error[HYD0002]: function definitions are only supported directly at module level |
| 17 | `pydantic-core` | native | 2.50.5 | runtime_error | jit: NameError: name 'CoreConfig' is not defined |
| 18 | `numpy` | native | 2.5.5 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 30 | `markupsafe` | native | 3.0.4 | runtime_error | jit: RuntimeError: extension function failed |
| 33 | `protobuf` | native | 7.37.0 | compile_error | jit: error[HYD0103]: codecs.raw_unicode_escape_decode() takes 1 to 2 argument(s) (3 given) |
| 40 | `pandas` | native | 3.1.2 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 41 | `pillow` | native | 13.0.0 | runtime_error | jit: TypeError: object.__new__() takes exactly one argument (the type to instantiate) |
| 59 | `multidict` | native | 7.2.1 | runtime_error | jit: TypeError: type 'MultiMapping' is not subscriptable |
| 61 | `yarl` | native | 1.25.1 | runtime_error | jit: TypeError: type 'MultiMapping' is not subscriptable |
| 62 | `aiohttp` | native | 3.14.5 | compile_error | jit: error[HYD0102]: type mismatch: bool result used where bytes is expected |
| 67 | `frozenlist` | native | 1.8.0 | runtime_error | jit: AttributeError: 'FrozenList' object has no attribute 'append' |
| 82 | `lxml` | native | 6.2.1 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/lxml/etree.cp… |
| 84 | `jiter` | native | 0.19.0 | runtime_error | jit: AttributeError: extension module 'jiter' has no attribute 'jiter' |
| 85 | `sqlalchemy` | native | 2.1.10 | compile_error | jit: error[HYD0103]: ColumnProperty() missing 1 required positional argument: 'column' |
| 86 | `scipy` | native | 1.18.1 | compile_error | jit: error[HYD0002]: 'from numpy.f2py.auxfuncs import *' is not supported while 'numpy.f2py.auxfuncs' is stil… |
| 89 | `pyarrow` | native | 26.0.1 | runtime_error | jit: ImportError: The pyarrow installation is not built with support for 'flight' (/home/lh/Documents/GitHub/… |
| 90 | `greenlet` | native | 3.5.6 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/greenlet/_gre… |
| 91 | `regex` | native | 2026.12.10 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/regex/_regex.… |
| 100 | `grpcio` | native | 1.86.0 | runtime_error | jit: ImportError: /home/lh/Documents/GitHub/private/haasele/lanes/2/hydro/.hydro/ecosystem/site/grpc/_cython/… |
=======
| 1 | `boto3` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module 'ssl' has no attribute 'OP_NO_TICKET' |
| 4 | `certifi` | pure | 2026.11.20 | runtime_error | jit: AttributeError: module 'importlib.resources' has no attribute '_traversable_enter' |
| 6 | `urllib3` | pure | 2.8.0 | runtime_error | jit: TypeError: NamedTuple() takes no arguments |
| 8 | `requests` | pure | 2.34.2 | runtime_error | jit: AttributeError: module 'codecs' has no attribute 'BufferedIncrementalEncoder' |
| 13 | `python-dateutil` | pure | 2.9.0.post0 | compile_error | jit: error[HYD0201]: module 'fractions' has no attribute 'gcd' |
| 27 | `botocore` | pure | 1.43.117 | compile_error | jit: error[HYD0201]: module 'ssl' has no attribute 'OP_NO_TICKET' |
| 32 | `httpcore` | pure | 1.0.9 | runtime_error | jit: ValueError: call stack is not deep enough |
>>>>>>> origin/main

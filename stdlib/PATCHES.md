# Vendored stdlib patch policy

`stdlib/py/` is a vendored copy of the pure-Python CPython 3.14.9 standard
library. A file is preferred **byte-identical** to its upstream counterpart
(`.hydro/cpython/Python-3.14.9/Lib/<path>`); this is the normal case.

Any deviation from 3.14.9 must be:

1. mirrored as `stdlib/patches/<same relative path>.patch`, a unified diff
   with `--- a/<rel>` / `+++ b/<rel>` labels (for a new file the source label
   is `/dev/null`) that transforms the upstream file into the vendored one;
2. listed in the table below with its reason and upstream file; and
3. reproducible by applying the patch with `patch -p1` inside a clean 3.14.9
   `Lib/` copy.

Provenance-only or byte-identical files carry no patch. `unittest/mock.py` is
byte-identical to `Lib/unittest/mock.py`; only its import path differs, which
is a resolver concern, not a source deviation. `stdlib/py/LICENSE` is byte-
identical to the CPython 3.14.9 `LICENSE`.

## Carried patches

| Path | Reason | Upstream file |
| --- | --- | --- |
| `doctest.py` | Hydro's `re` cannot evaluate look-around assertions (`(?!...)`, `(?=...)`); it compiles a pattern after dropping them, which would let the example parser's `want` group swallow every following `>>>` line. The assertions in the example parser, `_indent`, `_min_indent` and the blank-line output check therefore become equivalent look-around-free expressions (per-line alternatives, a consuming `\S`, and a matched-and-restored newline). Without `re.MULTILINE`, Hydro's `$` matches only at the very end of the string, while CPython's also matches just before a final newline, so the blank-or-comment test uses `fullmatch` with an optional trailing newline. Semantics are unchanged: parsed examples and wants are identical to upstream over all 11817 docstrings in the 3.14.9 `Lib/` tree plus `test_descrtut`'s eight `__test__` texts (checked against Hydro's `regex` engine too), and CPython's own `test_doctest` (73 tests) passes with the patched module. | `Lib/doctest.py` |
| `enum.py` | `EnumDict` is a composition-backed mapping instead of a `dict` subclass (Hydro cannot subclass native containers); `_is_descriptor` recognises Python functions and `staticmethod`/`classmethod`; member creation avoids unsupported `object.__new__` paths; `_find_data_type_` recognises native data types (scalars and classes without an implicit `object` ancestor, such as `datetime.date`) that do not expose `__new__` in `__dict__`. | `Lib/enum.py` |
| `hmac.py` | CPython-behaviour fix: one `_select_blocksize()` helper with the correct warning `stacklevel` for both `HMAC` and `digest()`, carrying the upstream 3.14.10 refactor. | `Lib/hmac.py` |
| `http/cookiejar.py` | CPython-behaviour fix: reject cookies with a negative `version` attribute instead of silently skipping domain checks. | `Lib/http/cookiejar.py` |
| `_pyio.py` | `FileIO.readall()` releases the temporary `memoryview` (and its slice) explicitly before it may resize the destination `bytearray`. Hydro's collector is not reference-counted, so CPython's inline `memoryview(result)[bytes_read:]` stayed alive past the expression and its writable export made `resize()` raise `BufferError`. Semantics are unchanged; the same reads run, with both views released before the resize. | `Lib/_pyio.py` |
| `pathlib/__init__.py` | Legacy-call compatibility: Hydro's former native `Path.mkdir` took `(parents, exist_ok)` and `Path.glob` returned a list. Existing Hydro programs still rely on both. A boolean first positional to `mkdir` (never a meaningful mode) is remapped to the legacy shape, and `glob` materialises its upstream-lazy matches so `len()`/subscripting keep working; CPython-shaped integer `mkdir` calls and `glob` iteration are unchanged. Match order remains arbitrary. | `Lib/pathlib/__init__.py` |
| `doctest.py` | The example parser is a line-based equivalent of `_EXAMPLE_RE` without look-around assertions, and the other look-around-dependent regexes (`_indent`, `_INDENT_RE`, the blank-line marker in `OutputChecker.output_difference`) are rewritten without look-around: Hydro's regex engine does not implement look-around, so the stripped assertions merged consecutive examples and prefixed every reported output line with `<BLANKLINE>`. | `Lib/doctest.py` |
| `traceback.py` | `_get_code_position()` tolerates Hydro's code objects: `co_positions()` is a plain sequence and may be empty, and `itertools.islice()` returns a sequence rather than an iterator, so a traceback carrying a non-negative `tb_lasti` reports unknown positions instead of raising. | `Lib/traceback.py` |
| `test/support/__init__.py` | Imports in modules compiled at runtime (doctest examples, `exec()`) cannot call `float.__getformat__`, which Hydro only exposes through statically lowered attribute access, so `requires_IEEE_754` falls back to `sys.float_info`. Builtin and extension objects carry no docstrings while `check_impl_detail()` is false for non-CPython implementations, so `HAVE_DOCSTRINGS` also probes `print.__doc__`. `logging` is imported inside `skip_if_buildbot()`, its only use, so importing `test.support` does not compile the logging package in every short-lived official test child. `load_package_tests` derives the discovery root from the package path when the official harness resolves `test.test_<x>` packages from its temporary helper root (outside `STDLIB_DIR`), instead of returning an empty suite. `REPO_ROOT`/`TEST_HOME_DIR` fall back to a `sys.path` root that exposes the pinned source `Tools/` and `test/translationdata/`, because the vendored tree carries neither. | `Lib/test/support/__init__.py` |
| `symtable.py` | Wrapper for Hydro's pure-Python `_symtable` scanner instead of the parser-backed builtin: a plain `(table.id, filename)`-keyed memo cache (object identity is not stable for every runtime), an explicit flag-name table, `Class.get_methods()` recognition of methods declared through a PEP 695 type-parameter scope, and a CLI that spells table types from the raw type constants and writes through `sys.stdout` so captured output works. | `Lib/symtable.py` |
| `tracemalloc.py` | Object model without `__slots__`/`collections.abc.Sequence` inheritance (native-container and identity-`hash` limitations) over the Hydro `_tracemalloc` state shim; snapshots serialise via a plain mapping. | `Lib/tracemalloc.py` |
| `turtle.py` | Hydro reimplementation of the public API; CPython's file generates source at import time and requires `tkinter`, which Hydro does not provide. | `Lib/turtle.py` |
| `_symtable.py` | Hydro-only pure-Python source scanner producing the complete symbol-table hierarchy that `symtable` consumes, including PEP 649 `__annotate__` blocks, PEP 695 type-parameter/type-alias/type-variable scopes, inlined list/set/dict comprehensions and their cells, PEP 263 decoding for bytes sources, and `SyntaxError`s carrying the compile filename and source position. | none (CPython C extension) |
| `_tracemalloc.py` | Hydro-only pure-Python `_tracemalloc` state shim; the heap exposes no allocation hooks. | none (CPython C extension) |

## Notes

* `turtle.py` is a Hydro reimplementation: no runtime compiler and no
  `tkinter`; a real Tk screen is used when available, otherwise an in-memory
  canvas.
* `symtable` and `tracemalloc` replace CPython modules that are backed there
  by the parser and allocator respectively; their public object models stay
  CPython-3.14-shaped.
* `enum` works around native-container subclassing.
* `hmac` and `http/cookiejar` carry CPython-behaviour fixes.
* `doctest` replaces the look-around-dependent example regex with an equivalent line-based splitter and rewrites the remaining look-around regexes without look-around; the public `DocTestParser` API and output are unchanged.
* `traceback` keeps CPython's position lookup and only degrades to unknown positions when a code object publishes none; it does not invent line or column data.
* `_symtable.py` and `_tracemalloc.py` are Hydro-only shims with no upstream
  `Lib/` file.

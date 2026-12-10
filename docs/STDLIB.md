# Standard library

Hydro runs without a CPython installation. Its standard library is assembled
from three layers, and the pinned CPython 3.14.9 source tree is used only as
the source of the official test suite (and as a differential oracle), never as
a runtime stdlib search path.

The module classification comes from `benchmarks/compat/latest.json`
(297 modules: 52 `builtin/frozen`, 174 `pure`, 63 `extension`, 8 `unknown`).
The layer describes how CPython implements a module; it is not the same thing
as Hydro's provider. A `pure` module can additionally have a native Rust
implementation while its source is still vendored for source-level
compatibility.

## The three layers

### 1. Native Rust modules

Modules whose behaviour is implemented in Rust are specified in
`crates/hydro-ir/src/stdlib/specs/*.rs`. Each file declares one or more
`ModuleSpec` values (name, functions, constants, keywords, return types).
`crates/hydro-ir/build.rs` collects them into the `MODULES` table and the
per-spec re-exports in `hydro_ir::stdlib`.

That single table is shared by the frontend (type and arity checking) and the
runtime (native module/function objects). Examples include `sys`, `math`,
`io`, `time`, `socket`, `ssl`, `asyncio`, `json`, `csv`, and `_struct`.

Some specs implement modules that CPython builds as C extensions (`_socket`,
`_ssl`, `_csv`, `_asyncio`, ...). For those the `ModuleSpec` *is* Hydro's
provider; there is no C extension file underneath.

### 2. Vendored pure-Python modules

Every pure-Python stdlib module and package is vendored under the repository's
`stdlib/py/` tree. Packages are copied recursively, preserving their
`__init__.py`, submodules, data files needed at import time, and relative
package layout. `stdlib/py/LICENSE` is the CPython 3.14.9 licence.

A vendored file is **byte-identical** to
`.hydro/cpython/Python-3.14.9/Lib/<same relative path>` unless it carries an
explicit patch (see [Patch policy](#patch-policy)). This includes modules that
also have native specs: the vendored copy is kept so the source tree is a
complete, inspectable copy of the pinned pure-Python stdlib.

`stdlib/py/test/support/` and `stdlib/py/test/libregrtest/` are vendored too;
the official test harness relies on them (see
[Test support and the official harness](#test-support-and-the-official-harness)).

Two modules whose CPython implementation is source but whose distro build may
freeze them into the interpreter are vendored explicitly: `_sitebuiltins.py`
and `genericpath.py`. Otherwise the import matrix would depend on whether the
host CPython was built with frozen modules. They are byte-identical, so they
carry no patch. The gate test that checks the pure classification asserts
both are present as well.

### 3. C-extension-only modules

The 63 modules that CPython implements only as C extensions are not shipped as
`.so` files. `stdlib/EXTENSIONS.md` is the single data file for them: for each
module it records whether `hydro_ir::stdlib::MODULES` has a native provider
(`rust`) or not (`missing`), together with the top-level official tests that
statically depend on it.

A missing extension is a clean, explicit failure: importing it raises
`ModuleNotFoundError: No module named '<name>'`. There is no fallback to a
host CPython, a system `lib-dynload`, or a `.hydro/cpython` tree. Wave B
converts the remaining `missing` entries to native Rust providers; until then
the error is the contract.

## Resolution rules

The pure-Python root is `stdlib/py`. It is resolved as follows:

1. `HYDRO_STDLIB_DIR`, when set, names an alternate root. The frontend
   consults it on every call; it wins only when the value names an existing
   directory (an invalid value is ignored). This is the supported runtime
   override for embedders and tests.
2. Otherwise the first existing candidate wins, executable-relative first:
   - `<exe dir>/stdlib/py`
   - `<exe dir>/../stdlib/py`
   - `<exe dir>/../share/hydro/stdlib/py`
   - the development checkout derived from the crate's compile-time location,
     `CARGO_MANIFEST_DIR/../../stdlib/py`, canonicalized.

   The executable-relative candidates come first so an installed tree is not
   shadowed by the checkout of the machine that built it. The fallback is
   cached for the process.

The vendored tree participates in module search **after** the importing
file's directory, the current package root, `HYDRO_SITE_PACKAGES`, the
`VIRTUAL_ENV`/`CONDA_PREFIX` site-packages trees, and `PYTHONPATH`. Explicit
environment roots therefore shadow the vendored stdlib; duplicate roots are
searched once after canonicalization.

Policy consequences:

- `HYDRO_STDLIB` (a CPython `Lib` directory) is removed and ignored. It
  contributes no search root and no extension root, including a CPython-shaped
  `lib-dynload`.
- No resolver/runtime search path contains a system CPython stdlib,
  `lib-dynload`, or `.hydro/cpython` path.
- Third-party extension loading still honours `HYDRO_EXTENSION_PATH`,
  `PYTHONPATH`, `HYDRO_SITE_PACKAGES`, `VIRTUAL_ENV`, and `CONDA_PREFIX`.
  Those directories are searched exactly as given; no `lib-dynload` or
  `pythonX.Y` layout is derived from them.
- Extension modules without a native Rust provider and without a matching
  artifact in a retained third-party root raise a clean
  `ModuleNotFoundError`.

## Vendoring a new pure-Python module

1. Take the file from the pinned tree, never from a host interpreter:
   `.hydro/cpython/Python-3.14.9/Lib/<relative path>`, and copy it to
   `stdlib/py/<relative path>` byte-for-byte (`cmp` should report no
   difference).
2. For a package, copy the whole directory recursively, including
   `__init__.py`, subpackages, and runtime data files. Keep the directory
   layout identical to `Lib`.
3. Do not copy `Lib/test/test_*.py`, `__pycache__`, `.pyc` files, or a CPython
   `lib-dynload`. Official tests stay in the pinned source tree. Only
   `test/support/` and `test/libregrtest/` are vendored as runtime helpers.
4. Keep `stdlib/py/LICENSE` byte-identical to the CPython 3.14.9 `LICENSE`.
5. If a deviation is genuinely required, add a patch under
   `stdlib/patches/` and list it in `stdlib/PATCHES.md` (see below). A file
   that differs without a documented patch is a bug.

Verification is provided by the gate tests in
`crates/hydro-frontend/src/lib.rs`:

- `every_pure_stdlib_module_is_vendored` — every module whose classification
  layer is `pure` has `<root>/<name>.py` or `<root>/<name>/__init__.py`, and
  every native spec that the compat report classifies as `pure` still has its
  source in the vendored tree.
- `resolved_stdlib_modules_live_in_the_vendored_tree` — with the standard
  environment roots unset, the module search path ends at the vendored root,
  every non-native pure module resolves to a file inside it, and no resolved
  chain contains `.hydro/`, `lib-dynload`, `/usr/lib/python`, or
  `site-packages`.

## Patch policy

`stdlib/py/` is preferred byte-identical to upstream. Any deviation must be:

1. mirrored as `stdlib/patches/<same relative path>.patch` — a unified diff
   with `--- a/<rel>` / `+++ b/<rel>` labels; for a Hydro-only file the source
   label is `/dev/null`;
2. listed in `stdlib/PATCHES.md` with its reason and upstream file; and
3. reproducible by applying the patch with `patch -p1` inside a clean 3.14.9
   `Lib/` copy.

Provenance-only or byte-identical files carry no patch. `stdlib/PATCHES.md`
is the source of truth for the current carried patches (for example `enum`,
`hmac`, `http/cookiejar`, `symtable`, `tracemalloc`, `turtle`, and the
Hydro-only `_symtable`/`_tracemalloc` shims).

## Test support and the official harness

`test.support` and `test.libregrtest` are vendored as complete packages under
`stdlib/py/test/support/` and `stdlib/py/test/libregrtest/`. They resolve from
the vendored tree like any other pure-Python module, so running an official
test never needs a CPython stdlib on the search path.

The official-suite harnesses (`scripts/cpython_compat.py` and
`scripts/cpython_triage.py`) use the pinned CPython source tree only as the
differential oracle and as the source of the official test files/helpers:

- The CPython oracle runs with `PYTHONPATH=<source>/Lib`.
- Hydro runs with `PYTHONPATH=<temporary helper root>`. That root copies
  `<source>/Lib/test/__init__.py` and symlinks every other top-level entry of
  `<source>/Lib/test`, except `support`, `libregrtest`, and `__pycache__`
  (and stray `.pyc` files).
- Because a dotted module resolves per search root, `test.test_<name>` (and
  test packages/helpers) come from the pinned source tree, while
  `test.support` and `test.libregrtest` fall through to `stdlib/py`.
- The source tree is never modified; the helper root is removed at interpreter
  exit. `tests/orch/relevant.json` and `tests/orch/baseline.json` are the
  resulting relevance and status manifests.

This split is why the vendored tree contains `test/support` and
`test/libregrtest` but not the official `test_*.py` files.

## Inventory status

`stdlib/EXTENSIONS.md` records the extension-module breakdown and the static
dependent-test census. At the time the data file was generated it reports 63
extension modules: 53 with a native Rust provider and 10 `missing`
(`_curses_panel`, `_elementtree`, `_interpchannels`, `_interpqueues`,
`_interpreters`, `_lsprof`, `_posixshmem`, `_posixsubprocess`,
`_remote_debugging`, `_tkinter`). Those ten are the Wave B work list; their
dependent official tests and the `hydro_pass` tests that statically reach them
are listed in that file.

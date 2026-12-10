+++
id = "T013"
title = "Wave A: vendor pure-Python stdlib into the repo, remove CPython lookups from the resolver"
harness = "omp"
allowed_paths = ["stdlib/", "crates/hydro-frontend/", "crates/hydro-runtime/src/modules/", "crates/hydro-ir/", "scripts/cpython_triage.py", "scripts/cpython_compat.py", "scripts/spec_audit.py", "tests/orch/", "docs/STDLIB.md"]
gate = ["fmt", "clippy", "nextest", "build"]
vendored_paths = ["stdlib/py/"]
max_files = 600
max_fix_rounds = 3
max_minutes = 240
max_cost_usd = 60
+++

# T013 — Wave A: CPython-free stdlib resolution (pure `.py` modules vendored)

## Policy (decided by the owner, not negotiable)

Hydro must be CPython-free **at runtime**. Pure-Python stdlib modules may stay
as vendored `.py` files (Hydro compiles them itself). The 63 C-extension
modules (today read from CPython's `lib-dynload`) must eventually become native
Rust modules (Wave B, not this task). CPython 3.14.9 remains only as test
oracle and source of the vendored `.py` files. Oracle:
`~/.local/share/uv/python/cpython-3.14.9-linux-x86_64-gnu/bin/python3.14`;
CPython source cache: `.hydro/cpython/Python-3.14.9`.

## Context

Today `HYDRO_STDLIB` (env var) points at a CPython `Lib` tree and the
resolver also searches `lib-dynload`/system paths (see
`crates/hydro-frontend/src/lib.rs`, `crates/hydro-frontend/src/lower/mod.rs`,
`crates/hydro-runtime/src/modules/{extension,importlib,sysconfig,tempfile,
importlib_util,importlib_metadata}/mod.rs`, `capi/`). The repo has a small
vendored `stdlib/` (30 entries). Use `benchmarks/compat/latest.json`,
`docs/COMPATIBILITY.md` and `hydro_ir::stdlib::MODULES` to classify the 297
stdlib modules into: builtin/frozen (native Rust), pure (`.py`), extension
(C in CPython).

## Goal

1. **Vendor** every pure-Python stdlib module (and package, e.g. `email/`,
   `json/`, `logging/`, `unittest/`, `test/support/` and whatever
   `test.support`/`unittest`/`regrtest` need) that Hydro currently loads from
   `HYDRO_STDLIB` into the repo under `stdlib/py/` (copied byte-identical from
   the 3.14.9 sources; keep CPython's licence file as `stdlib/py/LICENSE`).
   Any necessary modification goes into `stdlib/patches/<module>.patch` plus a
   note in `stdlib/PATCHES.md` (why, upstream-diff) — prefer zero patches.
   Exclude `Lib/test/` itself except the support packages listed above;
   official tests continue to run from the cached CPython source via
   `scripts/cpython_triage.py`.
2. **Embed or locate** the vendored tree without any environment variable:
   Hydro finds `stdlib/py` relative to the toolchain/crate (compile-time
   `CARGO_MANIFEST_DIR`-derived default for dev, plus a runtime override env
   `HYDRO_STDLIB_DIR` for packagers that must point elsewhere). Tea must keep
   working with no extra setup — do not edit `../tea`; the resolution must work
   when Tea depends on Hydro by path.
3. **Remove** `HYDRO_STDLIB` and every `lib-dynload`/system-CPython path from the
   resolver and runtime. Modules that are only available as C extensions in
   CPython and have no Rust implementation yet must raise a clean
   `ModuleNotFoundError` (message naming the module) instead of loading
   CPython's `.so`. Keep a single data file `stdlib/EXTENSIONS.md` (or
   `tests/orch/extensions.json`) listing those modules, their provider status
   (`rust`/`missing`) and the official tests that depend on them — this is the
   Wave B work list.
4. **Gate against regressions:** add a test that fails when any resolved
   stdlib module path lies outside the repo `stdlib/` tree or is a native
   Rust module (i.e. nothing resolves into a CPython installation), plus a
   test that every pure module listed in `MODULES` classified "pure" has its
   `.py` vendored.
5. Update `scripts/cpython_triage.py`, `scripts/cpython_compat.py`,
   `scripts/spec_audit.py` so they no longer set `HYDRO_STDLIB` (the oracle run
   keeps using the CPython installation, the Hydro run must not).
6. Write `docs/STDLIB.md`: layers (native / vendored / extension work list),
   how to vendor a new module, patch policy.

## Rules

- ABI/IR contracts unchanged; extern "C" panic-free. Do not touch `../tea`.
- Do not edit `AGENTS.md`, `docs/ARCHITECTURE.md`, `include/hydro_native.h`,
  `Cargo.lock`, or `tests/compat/` (forbidden by the dispatcher).
- Use subagents (edit-only, disjoint files) for: vendoring/classification,
  resolver changes, scripts+docs, tests. You (orchestrator) run the gate.
- Measure before/after with
  `python3 scripts/cpython_compat.py` (import matrix, if it completes in
  reasonable time) and
  `python3 scripts/cpython_triage.py --relevant --only <10 tests that passed
  in tests/orch/baseline.json>`; no previously passing relevant test may fail
  because of vendoring or resolver changes (report any that do, with cause).

## Acceptance

1. fmt, clippy `-D warnings`, nextest green; test count not lower.
2. `cargo build --release -p hydro-runtime` and Tea build green.
3. `grep -rn HYDRO_STDLIB\b crates scripts` finds only the new
   `HYDRO_STDLIB_DIR` override (and docs explaining the removal).
4. With `PATH` stripped of any `python*` and CPython unreachable, `tea infuse`
   of a script importing `json`, `collections`, `dataclasses`, `unittest`,
   `re`, `argparse` works exactly as before (evidence in the final report).
5. Final message: before/after import-matrix numbers, number of vendored
   modules, list of extension modules still missing (count by whether a test
   in `relevant.json` needs them), patches carried, risks.

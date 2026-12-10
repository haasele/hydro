+++
id = "T017"
title = "Wave B1: native _posixsubprocess + subprocess/popen fidelity"
harness = "omp"
allowed_paths = ["crates/hydro-runtime/", "crates/hydro-ir/", "crates/hydro-frontend/", "stdlib/EXTENSIONS.md", "tests/orch/"]
gate = ["fmt", "clippy", "nextest", "build", "official"]
tests = ["test_subprocess", "test_popen", "test_osx_env", "test_pty"]
max_fix_rounds = 3
max_minutes = 240
max_cost_usd = 60
+++

# T017 — `_posixsubprocess` and subprocess fidelity

## Context (Hydro must be CPython-free at runtime; see `docs/STDLIB.md`)

`stdlib/EXTENSIONS.md` lists `_posixsubprocess` as a **missing** C-extension
module, reached statically by almost every official test via
`subprocess` -> `_posixsubprocess`. Hydro has a native `subprocess` module
(`crates/hydro-runtime/src/modules/subprocess/`) with a native `Popen`, but
CPython's own pure `subprocess.py` (vendored under `stdlib/py/`) and many
official tests (`test_subprocess`, `test_popen`, `test_pty`, `test_osx_env`,
`test_c_locale_coercion`, `test_tabnanny`, `test_plistlib`, ...) rely on the
`_posixsubprocess.fork_exec(...)` contract and on `subprocess.Popen`/`run`/
`check_output`/`communicate` semantics.

## Goal

1. Implement the native Rust module `_posixsubprocess` (directory-per-module,
   `module.toml`, `DEF`, spec in `hydro-ir`): `fork_exec` with CPython 3.14's
   exact argument list and semantics (fd mapping/closing, `close_fds`,
   `cwd`, `env`, `preexec_fn` hook, `restore_signals`, `start_new_session`,
   `process_group`, `pgid_to_set`, `uid/gid/extra_groups`, `child_umask`,
   errpipe reporting `OSError:<errno>:<msg>`), `_fork_exec` where applicable.
   Use `libc` (already a dependency); no new crates; `Cargo.lock` unchanged.
   Fork safety: the runtime is multi-threaded with a tracing GC; only
   async-signal-safe calls between `fork` and `exec`; document the GC/thread
   rules you followed.
2. Make `import subprocess` from the vendored CPython `subprocess.py` work with
   the native `_posixsubprocess` (and keep the native `Popen` path coherent:
   decide with evidence which one `subprocess.Popen` uses and make the other
   not diverge; report the decision).
3. Raise the relevant official tests: run
   `python3 scripts/cpython_triage.py --only test_subprocess,test_popen,test_osx_env,test_pty,test_c_locale_coercion,test_tabnanny,test_plistlib`
   before and after; the failing assertions must shrink (record counts of
   passed/failed test methods per file before/after). Fix underlying runtime
   bugs you find (os, signal, select, fcntl, io pipes) in their own module
   directories.
4. Update `stdlib/EXTENSIONS.md` provider status for the module.

## Rules

ABI/IR contracts unchanged; extern "C" panic-free; no `#[allow]`, no skipped or
deleted tests; add Rust unit/integration tests for `fork_exec` (pipes, cwd,
env, exec error reporting). Subagents are edit-only; you run the gate. Only the
allowed paths change. If rustc aborts with SIGABRT during a build, retry once —
it is an intermittent toolchain issue; do not debug it with gdb.

## Acceptance

fmt/clippy/nextest/build green, nextest count not lower; official-test deltas
reported; final message lists remaining failures of the target tests by cause.

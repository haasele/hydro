+++
id = "C5"
title = "Fix loop: numeric, container and data-type tests"
harness = "omp"
allowed_paths = ["crates/", "stdlib/", "scripts/cpython_triage.py", "tests/orch/", "docs/STDLIB.md", "stdlib/EXTENSIONS.md"]
gate = ["fmt", "clippy", "nextest", "build", "tea", "official", "regress"]
tests = ["test_array", "test_base64", "test_bigmem", "test_binascii", "test_bisect", "test_bool", "test_buffer", "test_calendar", "test_cmath", "test_collections", "test_complex", "test_datetime", "test_decimal", "test_defaultdict", "test_deque", "test_dict", "test_difflib", "test_float", "test_fractions", "test_functools", "test_graphlib", "test_hash", "test_hashlib", "test_heapq", "test_int", "test_list", "test_long", "test_math", "test_math_property", "test_memoryview", "test_operator", "test_ordered_dict", "test_pickle", "test_picklebuffer", "test_pickletools", "test_pow", "test_pprint", "test_random", "test_re", "test_reprlib", "test_set", "test_struct", "test_structseq", "test_tuple", "test_userdict", "test_userlist"]
vendored_paths = ["stdlib/py/"]
max_files = 600
max_fix_rounds = 3
max_minutes = 300
max_cost_usd = 80
+++

# C5 — official test fix loop

Hydro must be CPython-free at runtime (`docs/STDLIB.md`; vendored pure `.py` under
`stdlib/py/` is fine, C-extension modules must be native Rust). Read `AGENTS.md`
(contracts; do not edit it) and `docs/STDLIB.md` first.

## Scope

46 official CPython 3.14.9 tests, theme: numeric, container and data-type tests (int/float/complex/decimal/fractions/math/random/statistics, struct/array/binascii, itertools/functools/collections/operator, list/dict/set/tuple, pickle, re, datetime). Each currently
fails at its **first** error only (the harness reports only the first error, so
fixing it exposes the next). `tests/orch/baseline-waveA.json` has the current
first error per test; `.hydro/official/results.jsonl` in the main checkout may be
newer.

Tests: test_array test_base64 test_bigmem test_binascii test_bisect test_bool test_buffer test_calendar test_cmath test_collections test_complex test_datetime test_decimal test_defaultdict test_deque test_dict test_difflib test_float test_fractions test_functools test_graphlib test_hash test_hashlib test_heapq test_int test_list test_long test_math test_math_property test_memoryview test_operator test_ordered_dict test_pickle test_picklebuffer test_pickletools test_pow test_pprint test_random test_re test_reprlib test_set test_struct test_structseq test_tuple test_userdict test_userlist

## Method (repeat until the budget is spent)

1. Pick a test; reproduce with `python3 scripts/cpython_triage.py --only <test>`
   (uses the Hydro/Tea binary of this tree; rebuild Tea with
   `cargo build --release --manifest-path ../tea/Cargo.toml` after runtime
   changes). The CPython oracle result is cached.
2. Find the root cause of the first error; fix it **in the right place**
   (runtime module directory under `crates/hydro-runtime/src/modules/<name>/`,
   core runtime, frontend/lowering, IR specs in `crates/hydro-ir/src/stdlib/specs/`,
   or a vendored `.py` only with a patch recorded in `stdlib/PATCHES.md`).
   Prefer general fixes that unblock several tests over test-specific hacks;
   never special-case a test name, never stub out behaviour to silence a check.
3. Re-run the test; continue to the next error until it passes completely
   (all test methods, same count as the oracle) or you hit a blocker that needs a
   larger change — then note it and move on.
4. Run `cargo nextest run --workspace` regularly; no regressions.
5. Work through the test list in an order that favours shared root causes (many
   tests share missing module attributes/builtins). Use subagents (edit-only,
   disjoint files; one subagent per root cause or per module directory); you
   (orchestrator) run builds/tests/triage.

## Rules

- ABI/IR contracts unchanged; extern "C" panic-free; no new crates;
  `Cargo.lock` unchanged; no `#[allow]`; do not skip/weaken/delete tests or
  mark them expected-fail; do not edit `tests/compat/`, `AGENTS.md`,
  `docs/ARCHITECTURE.md`, `include/hydro_native.h`.
- Rust unit tests for non-trivial fixes are welcome (counts must not drop).
- Intermittent `rustc` SIGABRT: retry once, do not debug with gdb.

## Acceptance

Gate green (fmt, clippy, nextest, build, tea, official on the listed tests,
regress vs baseline: no previously passing relevant test may fail). Final
message: tests now passing / still failing with first-error cause per remaining
test, root causes fixed, blockers needing bigger work (with proposed split).

+++
id = "C4"
title = "Fix loop: language and compiler tests"
harness = "omp"
allowed_paths = ["crates/", "stdlib/", "scripts/cpython_triage.py", "tests/orch/", "docs/STDLIB.md", "stdlib/EXTENSIONS.md"]
gate = ["fmt", "clippy", "nextest", "build", "tea", "official", "regress"]
tests = ["test_annotationlib", "test_argparse", "test_asyncgen", "test_augassign", "test_baseexception", "test_bdb", "test_builtin", "test_clinic", "test_code", "test_code_module", "test_codeop", "test_compile", "test_compiler_assemble", "test_compiler_codegen", "test_coroutines", "test_dictcomps", "test_dis", "test_except_star", "test_exception_group", "test_exception_hierarchy", "test_flufl", "test_fstring", "test_generated_cases", "test_generators", "test_genexps", "test_grammar", "test_keywordonlyarg", "test_listcomps", "test_named_expressions", "test_opcodes", "test_optimizer", "test_peepholer", "test_pep646_syntax", "test_positional_only_arg", "test_raise", "test_scope", "test_setcomps", "test_sort", "test_symtable", "test_syntax", "test_sys_setprofile", "test_sys_settrace", "test_tstring", "test_unparse", "test_with"]
vendored_paths = ["stdlib/py/"]
max_files = 600
max_fix_rounds = 3
max_minutes = 300
max_cost_usd = 80
+++

# C4 — official test fix loop

Hydro must be CPython-free at runtime (`docs/STDLIB.md`; vendored pure `.py` under
`stdlib/py/` is fine, C-extension modules must be native Rust). Read `AGENTS.md`
(contracts; do not edit it) and `docs/STDLIB.md` first.

## Scope

45 official CPython 3.14.9 tests, theme: language and compiler tests (grammar, syntax, scope, compile/code objects, dis, symtable, exceptions, generators, coroutines, comprehensions, builtin). Each currently
fails at its **first** error only (the harness reports only the first error, so
fixing it exposes the next). `tests/orch/baseline-waveA.json` has the current
first error per test; `.hydro/official/results.jsonl` in the main checkout may be
newer.

Tests: test_annotationlib test_argparse test_asyncgen test_augassign test_baseexception test_bdb test_builtin test_clinic test_code test_code_module test_codeop test_compile test_compiler_assemble test_compiler_codegen test_coroutines test_dictcomps test_dis test_except_star test_exception_group test_exception_hierarchy test_flufl test_fstring test_generated_cases test_generators test_genexps test_grammar test_keywordonlyarg test_listcomps test_named_expressions test_opcodes test_optimizer test_peepholer test_pep646_syntax test_positional_only_arg test_raise test_scope test_setcomps test_sort test_symtable test_syntax test_sys_setprofile test_sys_settrace test_tstring test_unparse test_with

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

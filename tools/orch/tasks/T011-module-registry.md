+++
id = "T011"
title = "Runtime module registry (directory per module) with 3 pilot modules"
harness = "omp"
allowed_paths = ["crates/hydro-runtime/"]
gate = ["fmt", "clippy", "nextest", "build"]
max_minutes = 150
max_cost_usd = 30
+++

# T011 — Directory-per-module registry in hydro-runtime

## Context

Today every native stdlib module is wired in by hand in
`crates/hydro-runtime/src/modules/mod.rs` (40,855 lines): a `pub(crate) mod x;`
line plus string-`match` arms such as
`"collections" | "_collections" => collections::call_kw(function, args, &keywords)`
in several dispatch functions (`call_native`, `call_native_kw_at`,
`module_get`, constant lookup, repr/override tables, …). Module entry points
are fairly uniform: ~80 modules export
`pub(crate) fn call(function: &str, args: &[i64]) -> i64`, ~50 export
`constant(name: &str) -> i64` (a few return `Option<i64>`), ~24 export
`call_kw(function, args, keywords)`.

Goal: a new or changed module touches **only its own directory**; no shared
dispatch file is edited. Read `AGENTS.md` and `docs/ARCHITECTURE.md` (module
and ABI sections) first. ABI/IR contracts must not change; extern "C"
functions must stay panic-free.

## Target layout (per module)

```
crates/hydro-runtime/src/modules/<name>/
    mod.rs        implementation + `pub(crate) static DEF: ModuleDef`
    tests.rs      the module's unit tests (moved out of mod.rs where easy)
    module.toml   manifest, see below
```

`module.toml` (parsed by the build script, keep it tiny and strict):

```toml
names = ["collections", "_collections"]   # every module name this dir serves
origin = "rust"                            # always "rust" for these dirs
official_tests = ["test_collections"]      # CPython Lib/test names (may be empty)
```

`ModuleDef` (defined once in `modules/registry.rs`, hand-written, small):

```rust
pub(crate) struct ModuleDef {
    pub call: Option<fn(&str, &[i64]) -> i64>,
    pub call_kw: Option<fn(&str, &[i64], &[(String, i64)]) -> i64>,
    pub constant: Option<fn(&str) -> Option<i64>>,
}
```

Adapter functions inside a module's `mod.rs` bridge existing signatures that
differ (e.g. `constant` returning `i64` vs `Option<i64>`); do not change the
meaning of any existing function. If a module needs another hook that the
legacy dispatch offers (repr override, `getattr`, …) add an `Option` field to
`ModuleDef` and wire it the same way, documenting it in the final report.

## Build-time registry (no shared edits)

Extend `crates/hydro-runtime/build.rs` (it already compiles the C glue; keep
that working) to scan `src/modules/*/module.toml` and generate
`$OUT_DIR/module_registry.rs`: the `#[path]` mod declarations for each
directory plus a static table mapping every name in `names` to that module's
`DEF`. Use a hand-written minimal parser for the three keys (no new crate; the
build must not add dependencies; `Cargo.lock` stays unchanged). Fail the build
with a clear message on: missing `DEF`-bearing `mod.rs`, duplicate names across
directories, unknown keys, `origin` other than `rust`.

## Dispatch hook (the only shared edit, done once)

In `modules/mod.rs`, in every dispatch function that currently contains
per-module `match` arms for the migrated modules, consult the registry **first**
(`registry::lookup(module_name)` returning `&'static ModuleDef`, backed by a
`LazyLock<HashMap<&'static str, &'static ModuleDef>>`) and call its function if
present; otherwise fall through to the legacy arms unchanged. The legacy arms
for a migrated module are deleted in the same change **only for the pilots**.
Hot paths must not get slower: the lookup happens after the existing
per-thread native cache in `native_spec`, or is cached per call site; justify
what you did in the final report. Run the micro benchmark
(`python3 benchmarks/hydro/run_micro.py` is allowed if it finishes in under
15 minutes) only if you changed a hot path and report the numbers.

## Pilots (migrate exactly these 3, they must be tiny and self-contained)

`bisect`, `colorsys`, `quopri` (if one of them is unsuitable because of
cross-module coupling, pick another module with a standalone `call`/`constant`
entry point and say why). Move `modules/<name>.rs` to `modules/<name>/mod.rs`
(`git mv`), move its tests into `tests.rs` when they live in a `mod tests`
block, add `module.toml`, delete its legacy arms and its `pub(crate) mod`
line from `modules/mod.rs`.

## Consistency tests (add to `modules/registry.rs` tests)

1. every registry name resolves to a `ModuleDef` with at least one function;
2. every name in a `module.toml` is also present in `hydro_ir::stdlib::MODULES`
   or is explicitly listed in an allow-list in the test (explain each entry);
3. no module name is served both by the registry and a legacy arm for the pilots
   (grep-style test over `modules/mod.rs` text is acceptable).

## Phases and subagent rules

Phase 1 (serial): you (the orchestrator) define `registry.rs`, the build-script
changes and the dispatch hook. Phase 2 (parallel, subagents, edit only): one
subagent per pilot module moves files and writes the `module.toml`; each gets
its own directory and nothing else. Subagents never run cargo. Phase 3 (serial):
orchestrator runs the gate commands once and fixes failures through further
subagent tasks.

## Acceptance

1. fmt, clippy `-D warnings`, `cargo nextest run --workspace` green; test count
   not lower than before.
2. `cargo build --release -p hydro-runtime` and the Tea build (the `build` gate
   stage) green; Tea (`../tea`) is untouched and still builds.
3. Adding a throw-away directory `modules/zz_example/` with a `module.toml` and
   a `mod.rs` exposing `DEF` makes `zz_example` callable without editing any
   existing file (demonstrate in a scratch copy, then remove it).
4. `bisect`, `colorsys`, `quopri` behave as before: their existing tests pass,
   and `python3 scripts/cpython_triage.py --only test_bisect,test_colorsys,test_quopri`
   (this uses the Tea binary built by the gate) gives the same status as
   `tests/orch/baseline.json` or better.
5. Only files under `crates/hydro-runtime/` changed.
6. Final message: dispatch sites changed, the registry design as built, any
   legacy arms you could not remove, and risks for migrating all remaining
   modules (names of modules whose dispatch is entangled with others).

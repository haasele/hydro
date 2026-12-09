+++
id = "T012"
title = "Migrate all remaining native modules into the directory-per-module registry"
harness = "omp"
allowed_paths = ["crates/hydro-runtime/"]
gate = ["fmt", "clippy", "nextest", "build"]
max_fix_rounds = 3
max_minutes = 240
max_cost_usd = 60
+++

# T012 — Migrate every remaining native module to `modules/<name>/`

## Context

T011 (merged) added the registry: `crates/hydro-runtime/src/modules/registry.rs`,
`build.rs` generating `module_registry.rs` from `modules/*/module.toml`, and the
registry-first hook in the dispatchers of `modules/mod.rs`. Three pilots
(`bisect`, `colorsys`, `quopri`) were migrated; read them and `registry.rs`
first, they are the template. Everything else under `crates/hydro-runtime/src/modules/`
(`<name>.rs` files, ~93 of them, plus the legacy `match` arms in `modules/mod.rs`)
is still wired by hand. Read `AGENTS.md`/`docs/ARCHITECTURE.md` first. ABI/IR
contracts must not change; extern "C" functions stay panic-free; no behaviour
change; no new dependencies; `Cargo.lock` unchanged.

## Goal

Every native module lives in its own directory with `mod.rs`, `tests.rs`
(when it has unit tests) and `module.toml`, is served via the registry, and its
legacy arms and `pub(crate) mod` line are gone from `modules/mod.rs`.

## Work plan (follow exactly: this avoids edit conflicts)

Phase 1 (orchestrator, serial): inventory. For each `modules/*.rs` (excluding
`mod.rs`, `registry.rs`, table-only files such as `unicodedata_3_2_tables.rs`
which move with their owner) list: module names served, entry points present
(`call`/`call_kw`/`constant`/other hooks used by legacy arms), and coupling
(other modules or `mod.rs` helpers it uses). Write the inventory to
`crates/hydro-runtime/src/modules/MIGRATION.md` (temporary, delete at the end).
Extend `ModuleDef` with any further `Option` hook that legacy arms use
(repr override, getattr, spec/signature tables, ...), once, before phase 2.

Phase 2 (parallel subagents, EDIT ONLY, one subagent per module/directory, up to
~8 concurrently, in batches): each subagent owns exactly its own
`modules/<name>/` directory and the old `modules/<name>.rs` it moves with
`git mv`. It adds `module.toml` (names = every alias the legacy arms serve,
origin = "rust", official_tests from `tests/orch/relevant.json` / CPython
`Lib/test` names if obvious), the `pub(crate) static DEF`, adapter functions for
differing signatures, and moves `mod tests` into `tests.rs`. **Subagents must
not edit `modules/mod.rs`, `registry.rs`, `build.rs` or any other module.**
Tightly coupled modules (e.g. `unicodedata` + its tables, `socket`/`_socket`,
`unittest` helpers) go to one subagent.

Phase 3 (orchestrator, serial, once per batch): remove the batch's legacy arms
and `pub(crate) mod` lines from `modules/mod.rs`, run the gate commands
(fmt, clippy -D warnings, nextest, build), and fix failures via further
subagent tasks. Commit nothing yourself (the dispatcher commits).

Phase 4: final sweep — no legacy per-module arms may remain for migrated
modules; delete dead helpers; delete `MIGRATION.md`. Modules whose dispatch
cannot be moved cleanly (kept in `mod.rs` because of entanglement) are listed
in the final report with the exact reason; keep that list as short as possible.

## Consistency tests (extend those in `registry.rs`)

1. every directory under `modules/` has a `module.toml` and a `DEF`;
2. every `module.toml` name is in `hydro_ir::stdlib::MODULES` or an explained
   allow-list; no name is served by two directories;
3. grep-style test: no migrated module name appears in a legacy `match` arm of
   `modules/mod.rs`.

## Acceptance

1. fmt, clippy `-D warnings`, `cargo nextest run --workspace` green; test count
   not lower than before (record counts before/after in the final report).
2. `cargo build --release -p hydro-runtime` and the Tea build green; Tea
   (`../tea`) untouched.
3. Size of `modules/mod.rs` reduced substantially (report before/after lines).
4. No behaviour change: the migrated modules' own tests pass and
   `python3 scripts/cpython_triage.py --only <a sample of 10 migrated modules'
   official tests>` is not worse than `tests/orch/baseline.json`.
5. Only files under `crates/hydro-runtime/` changed.
6. Final message: counts, remaining entangled modules with reasons, risks.

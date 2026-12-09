+++
id = "T010"
title = "Split hydro-ir stdlib specs into one file per module"
harness = "omp"
allowed_paths = ["crates/hydro-ir/"]
gate = ["fmt", "clippy", "nextest", "build"]
max_minutes = 120
max_cost_usd = 25
+++

# T010 — One spec file per module (behavior-neutral refactor)

## Context

`crates/hydro-ir/src/stdlib/specs.rs` is a 12,588-line file holding every
`pub static NAME: ModuleSpec = …` plus the `MODULES` array in
`crates/hydro-ir/src/stdlib/mod.rs`. Adding or changing a stdlib module means
editing this one file, which makes parallel work conflict. The goal is that a
module's spec lives in its own file and **adding a module never edits a shared
file**.

This is a pure refactor: the set of modules, functions, constants, signatures,
parameter lists, flags and the lookup behavior (`stdlib::module`,
`stdlib::function`, `stdlib::constant`, and everything else exported from
`hydro_ir::stdlib`) must stay **exactly** the same. Read `AGENTS.md` and
`docs/ARCHITECTURE.md` §3 first; IR contracts (`ir.rs`, `model.rs`) must not be
touched.

## Phase 1 (serial, first): freeze behavior with a snapshot test

Before moving anything, add `crates/hydro-ir/tests/stdlib_snapshot.rs` and the
committed snapshot `crates/hydro-ir/tests/snapshots/stdlib_specs.txt`. The test
walks `hydro_ir::stdlib::MODULES` (make the needed items `pub` only if they are
not yet; do not change their meaning), and renders one deterministic line per
module, function and constant (module name, function name, min_args, max_args,
`{:?}` of the return type, params, dynamic_keywords; constant name and
`{:?}` of its type), **in the current MODULES order**. Also assert that module
names are unique. The snapshot is generated from the code as it is *before*
any refactor (`UPDATE_SNAPSHOT=1 cargo test -p hydro-ir --test stdlib_snapshot`
may be used once; the test must fail if the snapshot differs and no env var is
set). If `Type` has no `Debug`, use whatever stable rendering already exists;
do not add derives that change contracts without noting it in the final report.

## Phase 2 (parallel subagents): split by module

Create `crates/hydro-ir/src/stdlib/specs/` with one file per module spec
static, named after the module (lowercase, leading underscore preserved, dots
and other characters replaced by `_`). A file contains exactly the spec
`pub static`s of that module (a few modules have several statics) and the unit
tests that exercise only that module's specs (tests that cross modules go into
`specs/tests.rs`). Shared helper constructors (`f`, `kw`, `kw_dynamic`, `c`, …)
stay in `stdlib/mod.rs` or move to `stdlib/helpers.rs`; every spec file imports
them with one `use`.

Split work among subagents by disjoint line ranges of `specs.rs` (alphabetical
batches of modules); **subagents only create their files and do not touch
`mod.rs`, `build.rs` or run any cargo command.** The orchestrator then does the
integration (Phase 3) once.

## Phase 3 (serial, orchestrator): generated registry

Add `crates/hydro-ir/build.rs` that scans `src/stdlib/specs/*.rs`, finds every
`pub static IDENT: ModuleSpec` with a simple, documented regex (error out at
build time with a clear message if a file contains none or a name is not a
valid identifier), and writes `$OUT_DIR/modules_generated.rs` containing
`pub static MODULES: &[&ModuleSpec] = &[ … ];` plus the `mod` declarations
(`#[path]` into `specs/`), ordered **exactly like the old `MODULES` array**
(keep a small explicit `ORDER` list inside `build.rs` for modules whose position
mattered; any module not in that list is appended sorted by file name).
Emit `cargo:rerun-if-changed=src/stdlib/specs`. Remove the old central list
and delete `specs.rs`. No new dependencies (`Cargo.lock` must stay unchanged).

## Acceptance (all must hold; the orchestrator verifies, subagents never do)

1. `cargo test -p hydro-ir --test stdlib_snapshot` passes **against the
   snapshot committed in Phase 1 without regenerating it**.
2. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo nextest run --workspace` all green, and the number of tests in
   `hydro-ir` is not lower than before (it may be higher).
3. `crates/hydro-ir/src/stdlib/specs.rs` no longer exists, and creating a new
   file `specs/zz_example.rs` with one spec static (try it in a scratch copy,
   then remove it) makes the module appear in `MODULES` without any other
   edit.
4. No file outside `crates/hydro-ir/` changed. `ir.rs` and `model.rs` are
   unchanged. `Cargo.lock` is unchanged.
5. Final message: counts of modules, files created, lines removed from the old
   file, and anything surprising.

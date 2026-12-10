+++
id = "T015"
title = "Shrink modules/mod.rs: move inline modules into directories, delete dead legacy arms"
harness = "omp"
allowed_paths = ["crates/hydro-runtime/"]
gate = ["fmt", "clippy", "nextest", "build"]
max_fix_rounds = 3
max_minutes = 240
max_cost_usd = 60
+++

# T015 — `modules/mod.rs` cleanup after the registry migration

## Context

T011/T012 moved ~91 native modules into `modules/<name>/` served by the
registry (`registry.rs`, `module.toml`, `build.rs`). `modules/mod.rs` is still
~40,000 lines because many modules live **inline** in it as groups of
`<module>_*` functions (e.g. `math_call`, `os_call`, `time_strptime`,
`parse_json`, `popen_method`, `io_open`, `socket_error_class`,
`importlib_bootstrap_external_call`, `decode_name` (3,600 lines!), ...), and
legacy `match` arms remain in the shared dispatchers
(`module_get_default_named`, `constant_value`, ...).

## Goal

A new or changed module must touch only its own directory, and `mod.rs`
shrinks to glue: shared dispatchers that consult the registry, shared helper
types, and nothing module-specific. Target: `mod.rs` below ~8,000 lines
(report the real number; explain what remains and why).

## Work plan

1. Orchestrator: inventory every remaining group of module-specific
   functions/constants/match arms in `mod.rs` (by module name), note
   cross-module helpers they share, and write the plan to
   `crates/hydro-runtime/src/modules/MIGRATION.md` (delete at the end).
2. Shared helpers used by several modules move to well-named files
   (`modules/helpers/<topic>.rs`), not into a module they don't belong to.
3. Subagents (edit-only, disjoint, one per module group; none edits `mod.rs`
   or `registry.rs`): move each module's code into `modules/<name>/mod.rs`
   (+`tests.rs`, +`module.toml`, `DEF` with adapters), keeping behaviour
   byte-identical. Large pure-data pieces (`decode_name` tables etc.) go to a
   separate file inside the owning directory.
4. Orchestrator: after each batch delete the legacy arms and `use`/`mod` lines
   from `mod.rs`, run fmt, clippy `-D warnings`, `cargo nextest run
   --workspace`, `cargo build --release -p hydro-runtime`; repeat. If rustc
   aborts or the release build fails after a batch, revert that batch.
5. Final sweep: dead code removal; no migrated module name in any `match` arm of
   `mod.rs`; consistency tests in `registry.rs` extended accordingly.

## Rules

- No behaviour change; ABI/IR contracts unchanged; extern "C" stays
  panic-free; no new dependencies; `Cargo.lock` unchanged.
- Test count must not drop (3311 passed before this task).
- Only files under `crates/hydro-runtime/` change.

## Acceptance

fmt/clippy/nextest/build green; `mod.rs` line count before/after; list of
anything intentionally left in `mod.rs` with reasons; final report with risks.

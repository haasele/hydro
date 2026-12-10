+++
id = "T016"
title = "Finish T015: restore 43 lost tests, fix doc-comment clippy errors"
harness = "omp"
allowed_paths = ["crates/hydro-runtime/"]
gate = ["fmt", "clippy", "nextest", "build"]
max_fix_rounds = 3
max_minutes = 150
max_cost_usd = 30
+++

# T016 — Finish the `modules/mod.rs` cleanup (continuation of T015)

You are continuing T015 (read `tools/orch/tasks/T015-modsrs-cleanup.md` for the
goal). The previous agent run was killed by a host memory reaper before the
gate; its work is committed on the current branch (HEAD "wip(T015)"):
`modules/mod.rs` went from ~40,000 to ~9,676 lines and many inline modules were
moved into `modules/<name>/`. The gate on that state shows two defects:

1. **43 tests are missing.** `cargo nextest run --workspace` ran **3268** tests;
   `main` (before T015) runs **3311** (3311 passed, 1 skipped). The test-marker
   guard reports 198 `#[test]` removed from `modules/mod.rs`, only 155 added
   elsewhere. Find which tests were lost (compare test function names between
   `git show main:crates/hydro-runtime/src/modules/mod.rs` and the new tree, e.g.
   with grep over `#[test]`/`fn` names across `modules/`; tests that were moved
   into a new `tests.rs` but whose `#[cfg(test)] mod tests;` is not declared are
   a typical cause, so are tests deleted together with a legacy arm). Restore
   every lost test so that the **names and the count match** (3311 passed).
2. **clippy `-D warnings` fails** in `modules/mod.rs` (e.g. lines ~1202, 1947,
   2148: "empty line after doc comment"; dangling `///` comments left behind
   when code was moved out). Fix them by removing or re-attaching the comments
   (no `#[allow]`).

Then finish what T015 specified if anything is still open: no migrated module
name in a legacy `match` arm of `mod.rs`; `MIGRATION.md` deleted at the end; the
registry consistency tests green. Verify with `cargo build --release -p
hydro-runtime` too. If rustc aborts (SIGABRT) during the release build, retry
once before investigating (it was seen intermittently; do not spend time with
gdb on it).

Rules: no behaviour change; ABI/IR unchanged; only `crates/hydro-runtime/`
changes; no `#[allow]`, no skipped/ignored tests, no deleted tests.

Final message: the list of recovered tests, final counts, `mod.rs` line count,
what intentionally remains in `mod.rs`.

+++
id = "T000"
title = "Orchestration dispatcher (tools/orch)"
harness = "cmd"
allowed_paths = ["tools/orch/"]
+++

# T000 — Build the orchestration dispatcher

You are implementing `tools/orch/`, a small, dependency-free Python tool that
runs coding-agent tasks against this repository and accepts or rejects their
work through a fixed gate. Read `AGENTS.md` first (project rules), but note:
**you only edit files under `tools/orch/`**. Do not run `cargo`, do not touch
`crates/`, `scripts/`, `docs/`, `stdlib/` or `tests/`. You may run your own
Python tests.

## Hard requirements

- Python **3.14.9 via uv**: the entry point is run as
  `uv run --python 3.14.9 tools/orch/orch.py <command>`. **Standard library
  only** (no pip packages, no pyproject dependencies). Use `tomllib`,
  `argparse`, `subprocess`, `json`, `pathlib`, `dataclasses`, `time`,
  `hashlib`. No `asyncio`, no `typing.Protocol` magic: keep the code simple
  and explicit, because this tool must later run unchanged on Hydro itself
  (Hydro must pass a differential test: same output as CPython). Prefer
  `subprocess.run(..., capture_output=True, text=True, timeout=...)` and
  `Popen` with pipes; avoid `select`, signals and `os.fork`.
- Layout: `tools/orch/orch.py` (CLI, thin), `tools/orch/orchlib/` (modules:
  `task.py`, `harness.py`, `gate.py`, `guards.py`, `ledger.py`, `git.py`),
  `tools/orch/tests/` (`unittest` tests, runnable with
  `uv run --python 3.14.9 -m unittest discover tools/orch/tests`),
  `tools/orch/README.md` (usage, ≤ 80 lines).
- All state goes to `.hydro/orch/` (already git-ignored): per task
  `.hydro/orch/<task-id>/` with full harness stdout/stderr, gate logs and
  `result.json`; global `.hydro/orch/ledger.jsonl` (one JSON line per run).

## Task file format

Markdown with TOML front matter between `+++` lines (see the top of this
file). Keys: `id` (str), `title` (str), `harness` (`"omp"` or `"cmd"`),
`allowed_paths` (list of repo-relative path prefixes the agent may change),
optional `forbidden_paths` (extra, in addition to the built-in list below),
optional `gate` (list of stage names, default `["fmt","clippy","nextest"]`),
optional `crates` (list of crate names the cargo stages are limited to; empty
= workspace), optional `tests` (list of CPython test names for the `official`
stage), optional `max_fix_rounds` (default 2), `max_minutes` (default 180),
`max_cost_usd` (default 30; only passed to harnesses that support it).
The Markdown body is the task text handed to the agent.

## Commands

- `orch.py run <task-file> [--merge] [--dry-run]`
- `orch.py gate [--task <task-file>] [--base <rev>]` (run the gate stages on
  the current tree; used by humans and by `run`)
- `orch.py guards --base <rev> --task <task-file>` (only the diff guards)
- `orch.py ledger [--last N]` (pretty-print recent ledger lines)

## `run` algorithm

1. Preconditions: inside a git repo; no tracked modifications
   (`git status --porcelain --untracked-files=no` empty); record
   `base = git rev-parse HEAD`; create and switch to branch `orch/<id>`
   (if it exists, fail with a clear message). Never operate on `main`
   directly. `--dry-run` prints the full harness command line and prompt and
   exits before any harness is started.
2. Build the prompt (see "Prompt construction").
3. Run the harness (see "Harnesses") in the repo root; stream its full
   stdout/stderr to files; enforce `max_minutes` with a hard timeout and kill
   the whole process group.
4. Run the **guards** on `git diff --name-only <base>` plus untracked files
   (see "Guards"). Any violation → the run is `rejected`; no fix rounds are
   offered for guard violations.
5. Run the **gate** (see "Gate"). If a stage fails and fix rounds remain,
   re-invoke the same harness with a fix prompt containing the failing stage
   name and the last 120 lines of its log, then go back to step 4. After
   `max_fix_rounds` failed rounds → `red`.
6. Green: `git add -A` (only paths under `allowed_paths` are possible here,
   guards already verified) and commit on the branch with message
   `orch(<id>): <title>` followed by a blank line and the line
   `Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>`.
   With `--merge`: switch to the original branch and `git merge --ff-only
   orch/<id>`; without it, leave the branch and switch back to the original
   branch.
7. Red/rejected: do **not** delete anything. Commit nothing. Switch back to
   the original branch and leave `orch/<id>` with its working changes
   committed as `wip(<id>): rejected` so a human can inspect it
   (`git add -A && git commit` is allowed here; use `--no-verify`).
8. Always write `result.json` (status ∈ `green|red|rejected|error`, base,
   head, rounds, stage results, guard violations, duration, harness exit code,
   token/cost numbers if parseable from the harness JSON, else null) and one
   ledger line.

## Prompt construction

Common footer appended to every prompt (verbatim text, adapt wording but keep
every rule):

```
Rules: edit only files under: <allowed_paths>. Never edit: <forbidden list>.
Do not weaken, delete, skip or ignore tests; do not add #[ignore], skips,
expected failures or raise test manifests. Do not change IR/ABI contracts.
Do not run formatters, clippy or the full test suite unless the task text
explicitly says so; the dispatcher runs the gate. Do not commit.
Done means: every acceptance criterion of the task is met and the gate
commands pass: <gate commands rendered from the stage list>.
```

- Harness `omp`: the prompt **must start with the lowercase word
  `orchestrate`** as a standalone word (it activates oh-my-pi's orchestration
  contract). Then the task body, then the footer. In addition tell it:
  "Subagents edit only; you run the gate once at the end of each phase."
- Harness `cmd`: task body + footer, no keyword.

## Harnesses

- `omp`: `omp -p --mode json --no-session --auto-approve --thinking max
  --max-time <max_minutes>m --max-cost <max_cost_usd> "<prompt>"` (pass the
  prompt as the last positional argument; for prompts longer than ~100 KB write
  it to a file and pass `@<file>`).
- `cmd`: `cmd -p "<prompt>" --output-format json --yolo --skip-onboarding
  --no-session --max-turns 200 --effort max`. If `--effort max` is rejected by
  `cmd --help` text on this machine, fall back to `high` (probe once with
  `cmd --help`, cache the result in `.hydro/orch/probe.json`).
- Both: capture stdout to `<harness>.out.jsonl` and stderr to
  `<harness>.err.log`; parse the final JSON result line best effort for cost
  and token numbers; never fail the run because parsing failed.
- Harness binaries are looked up on `PATH`; a missing binary is an `error`.

## Guards (all computed from `git diff --name-only <base>` + untracked)

Built-in forbidden paths (always, in addition to the task's list):
`tools/orch/`, `scripts/verify.sh`, `tests/compat/`, `.github/`,
`Cargo.lock` (unless the task lists it in `allowed_paths`),
`AGENTS.md`, `docs/ARCHITECTURE.md`, `crates/hydro-ir/src/ir.rs`,
`crates/hydro-ir/src/model.rs` (IR/ABI contracts; only a human may change
them), `include/hydro_native.h`.

Violations:
1. any changed path outside `allowed_paths` (prefix match on path segments);
2. any changed path under the forbidden list;
3. added lines (from `git diff <base> -U0`) matching
   `#\[ignore`, `@unittest\.skip`, `@unittest\.expectedFailure`,
   `pytest\.mark\.skip`, `#\[should_panic` newly introduced, or
   `minimum_passing`;
4. deleted test functions: removed lines matching `#\[test\]` or
   `^\s*def test_` that have no matching added line in the same file
   (count removals vs additions per file);
5. the diff touches more than `max_files` files (default 400) — configurable
   per task.

Guard results are a list of `{rule, path, detail}` objects.

## Gate stages (run in the repo root, each logged to `.hydro/orch/<id>/gate-<stage>.log`)

Environment: `PATH` gets `$HOME/.cargo/bin` prepended. Each stage has a
timeout (default 40 min) and records exit code and duration.

- `fmt`: `cargo fmt --all -- --check`
- `clippy`: `cargo clippy <scope> --all-targets -- -D warnings`
- `nextest`: `cargo nextest run <scope>` where `<scope>` is
  `-p <crate>` per entry of `crates`, else `--workspace`
- `build`: `cargo build --release -p hydro-runtime` and, if `../tea` exists,
  `cargo build --release --manifest-path ../tea/Cargo.toml`
- `official`: for tests listed in the task, run
  `uv run --python 3.14.9 scripts/cpython_triage.py --only <comma list>
  --workers 1 --timeout 120` (this writes `.hydro/official/results.jsonl`;
  read its records afterwards). A test must be `hydro_pass`, **or** its
  recorded status must be no worse than in `tests/orch/baseline.json` if that
  file exists (format: `{ "<test>.py": {"status": "...", "ran": N,
  "failed": N} }`; if it does not exist, require `hydro_pass`).
- `compat`: run `scripts/verify.sh --quick` only if it exists and the task
  lists the stage; otherwise skip with a note.

A stage that is listed but cannot start (missing tool) is `error`, not skipped.

## Tests you must write (unittest, no network, no cargo, no real harness)

- task parsing (valid, missing keys, bad harness);
- prompt construction: omp prompt starts with the word `orchestrate`; cmd
  prompt does not contain it; footer rules present;
- guards: each of the five rules, using a temporary git repository created in
  the test (init, commit, change files, then evaluate);
- `run --dry-run` prints a command line (no harness started);
- a fake-harness end-to-end test: put a fake `omp` script (shell script that
  appends a line to an allowed file) in a temporary `PATH`, run `run` with a
  gate list of `[]`, expect branch `orch/<id>` committed and `result.json`
  status `green`; and a second case where the fake harness edits a forbidden
  path and the status is `rejected`.

## Acceptance criteria

1. `uv run --python 3.14.9 -m unittest discover tools/orch/tests` passes.
2. `uv run --python 3.14.9 tools/orch/orch.py run tools/orch/tasks/T000-dispatcher.md --dry-run`
   prints the omp/cmd command and exits 0 without starting a harness and
   without creating a branch.
3. No file outside `tools/orch/` changed; no third-party imports.
4. Code is straightforward (no metaprogramming, no clever generics), every
   public function has a one-line docstring, no function over ~60 lines.

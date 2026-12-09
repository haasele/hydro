# orch — orchestration dispatcher

`tools/orch` runs a coding-agent task against this repository and accepts or
rejects the work through a fixed gate. It is dependency-free: Python 3.14.9
via `uv`, standard library only. All state lives in `.hydro/orch/` (ignored).

## Commands

```bash
uv run --python 3.14.9 tools/orch/orch.py run <task-file> [--merge] [--dry-run]
uv run --python 3.14.9 tools/orch/orch.py gate [--task <task-file>] [--base <rev>]
uv run --python 3.14.9 tools/orch/orch.py guards --base <rev> --task <task-file>
uv run --python 3.14.9 tools/orch/orch.py ledger [--last N]
```

- `run` creates `orch/<id>` from a clean HEAD, invokes the harness, applies
  the diff guards, runs the gate, and either commits
  `orch(<id>): <title>` or leaves a `wip(<id>): …` commit on the branch.
  `--merge` fast-forwards the original branch after a green run.
  `--dry-run` prints the harness command and prompt without creating a
  branch or starting anything.
- `gate` runs the selected stages (`fmt`, `clippy`, `nextest`, `build`,
  `official`, `regress`, `compat`) on the current tree.
- `guards` prints `rule`, `path`, `detail` for every diff violation.
- `ledger` shows recent JSONL entries from `.hydro/orch/ledger.jsonl`.

Exit codes: `0` green/clean, `1` red/rejected/violations, `2` error.

## Task files

Markdown with TOML front matter between `+++` lines:

```toml
+++
id = "T000"
title = "Short title"
harness = "cmd"              # or "omp"
allowed_paths = ["crates/"]
forbidden_paths = []         # optional, extra to the built-in list
gate = ["fmt", "clippy"]     # default ["fmt", "clippy", "nextest"]
crates = []                  # empty = --workspace
tests = []                   # for the official stage
max_fix_rounds = 2
max_minutes = 180
max_cost_usd = 30
max_files = 400
max_turns = 200              # cmd harness turn budget
+++

Task text handed to the agent.
```

The body plus a fixed rules footer becomes the prompt. The `omp` prompt also
starts with the word `orchestrate` and mentions the subagent contract.

## Artifacts

Per task: `.hydro/orch/<id>/result.json`, `prompt*.txt`, the harness
stdout/stderr (`<harness>.out.jsonl`, `<harness>.err.log`), and
`gate-<stage>.log`. A single JSON line per run is appended to
`.hydro/orch/ledger.jsonl`. `result.json` records status
(`green|red|rejected|error`), base/head, rounds, stage results, guard
violations, duration, harness exit code, and cost/token numbers when the
harness JSON provides them.

## Baseline

`baseline.py build` reads `.hydro/official/results.jsonl` plus the per-test
logs and writes `tests/orch/baseline.json`; `baseline.py compare --old
<compat-json> --new tests/orch/baseline.json` lists `hydro_pass` regressions.

## Relevance manifest

`baseline.py relevant` reads the baseline and writes
`tests/orch/relevant.json`:

```json
{
  "python_target": "3.14.9",
  "relevant": ["test_keyword.py", "..."],
  "excluded": {"test_android.py": {"reason": "expected_fail", "first_error": "..."}}
}
```

Tests whose oracle result is `expected_fail` (the CPython oracle fails them in
this environment) or `cpython_fail` (the oracle failed while Hydro passed) say
nothing about Hydro parity, so they are excluded. Everything else --
`hydro_pass`, `hydro_fail`, `timeout`, `zero_tests` -- stays relevant and must
keep being triaged. Regenerate the file after rebuilding the baseline.

`scripts/cpython_triage.py --relevant` runs only the listed tests and skips
every other selected test without starting either interpreter. The gate's
`official` stage always passes `--relevant`, and refuses to run (hard failure)
when a task-listed test is excluded.

## Oracle cache

The CPython oracle run of a test depends only on the oracle build and the test
file, so `scripts/cpython_triage.py` caches it per `(oracle version, test name,
sha256 of the test file)` in `.hydro/official/oracle-cache.json`. A hit skips
the oracle process and reuses its exit code, duration and first error;
`--no-oracle-cache` forces fresh oracle runs and disables storing them.
Timeouts, watchdog kills and harness errors are never cached, a corrupt file
degrades to a cold cache, and the cache is independent of the JSONL
checkpoint. The pure helpers live in `scripts/triage_cache.py`.

## Gate stages

- `official` runs triage with `--relevant` on the task's `tests`. Each test's
  status is compared with `tests/orch/baseline.json`: it must not rank worse
  (`hydro_pass` > `hydro_fail` > `timeout`/`zero_tests`), and when both sides
  parse unittest footers, `ran` must not drop and `failed` must not grow.
  `expected_fail`/`cpython_fail` baselines are never trusted.
- `regress` runs a fixed sample of 12 currently-passing relevant tests (the
  first 12 sorted `hydro_pass` names in the baseline) and requires all of them
  to stay `hydro_pass`.

## Tests

```bash
uv run --python 3.14.9 -m unittest discover tools/orch/tests
```

The suite builds throwaway git repositories, uses fake `omp` scripts on
`PATH`, and never runs cargo or a real harness.

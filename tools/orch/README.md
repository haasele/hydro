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
  `official`, `compat`) on the current tree.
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

## Tests

```bash
uv run --python 3.14.9 -m unittest discover tools/orch/tests
```

The suite builds throwaway git repositories, uses fake `omp` scripts on
`PATH`, and never runs cargo or a real harness.

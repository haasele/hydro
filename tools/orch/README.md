# orch — orchestration dispatcher

`tools/orch` runs a coding-agent task against this repository and accepts or
rejects the work through a fixed gate. It is dependency-free: Python 3.14.9
via `uv`, standard library only. All state lives in `.hydro/orch/` (ignored).

## Commands

```bash
uv run --python 3.14.9 tools/orch/orch.py run <task-file> [--merge] [--dry-run] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py gate [--task <task-file>] [--base <rev>] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py guards --base <rev> --task <task-file> [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py ledger [--last N] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py lane create N [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py lane list [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py lane remove N [--force] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py lane sync N [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py lane status [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py merge-lane N [--repo PATH]
```

- `--repo PATH` makes every git, gate and harness action happen in that
  repository or linked worktree instead of the current directory; the
  harness starts with `cwd = PATH` and all state lives in
  `<PATH>/.hydro/orch`. Use it to run tasks in separate worktrees or in a
  lane's hydro worktree in parallel.
- `run` creates `orch/<id>` from a clean HEAD, invokes the harness, applies
  the diff guards, runs the gate, and either commits
  `orch(<id>): <title>` or leaves a `wip(<id>): …` commit on the branch.
  `--merge` fast-forwards the original branch after a green run.
  `--dry-run` prints the harness command and prompt without creating a
  branch or starting anything.
- `gate` runs the selected stages (`fmt`, `clippy`, `nextest`, `build`,
  `tea`, `official`, `regress`, `compat`) on the current tree.
- `guards` prints `rule`, `path`, `detail` for every diff violation.
- `ledger` shows recent JSONL entries from `.hydro/orch/ledger.jsonl`.
- `lane` manages parallel lane worktrees (see [Lanes](#lanes)).
- `merge-lane` merges a lane branch into the canonical `main`.

Exit codes: `0` green/clean, `1` red/rejected/violations, `2` error.

### Run lock

`run` creates `.hydro/orch/LOCK` (content: `pid: …` / `task: …`) before it
touches the tree and removes it on exit, including on exceptions. A second
`run` in the same worktree is refused with a clear message while the lock's
pid is alive; a stale lock (dead pid, or unreadable contents) is replaced.

## Coordination (build slots and message board)

Agents share one machine, so heavy cargo work is queued machine-wide instead
of relying on agents to cooperate. The dispatcher prepends `tools/orch/shims`
(resolved absolute) to PATH for every harness run and gate stage and sets
`HYDRO_ORCH_TASK` (task id) and `HYDRO_ORCH_LANE` (`lane/<N>` when the
repository is `<parent>/lanes/<N>/hydro`, else `main`). Coordination state
lives in `${XDG_RUNTIME_DIR:-/tmp}/hydro-orch/` (`0700`).

- `shims/cargo` resolves the real cargo as the next `cargo` on PATH after the
  shim directory, falling back to `~/.cargo/bin/cargo`. Light subcommands
  (`fmt`, `metadata`, `tree`, `add`, `--version`, ...) pass straight through.
  Heavy ones (`build`/`b`, `check`/`c`, `clippy`, `test`/`t`, `nextest`,
  `run`/`r`, `doc`, `bench`, `install`, also `cargo +toolchain build`) first
  take one of N slots, then run cargo as a child and release the slot.
- Slots are `slots/<N>.lock` files, N = `HYDRO_BUILD_SLOTS` (default 2),
  guarded with `fcntl.flock`. The kernel drops the lock when a holder exits,
  so a crashed or killed build never blocks the machine. While waiting the
  shim prints one line to stderr immediately and every 30 s, naming the
  holder (`cargo: waiting for a build slot (held by lane/2 task C3d: cargo
  clippy --workspace, 4m12s)`); the wait never times out and is interruptible
  (SIGINT/SIGTERM remove the waiter and exit `130`/`143`).
- Holder details (`pid`, `cwd`, task, lane, command, start time) sit in
  `slots/<N>.holder.json` next to the lock and are removed on release;
  waiters are visible as `waiters/<pid>.json` while they block; waiter files
  of dead pids are ignored.
- The board is append-only `board.jsonl` with one JSON object per line
  (`ts`, `lane`, `task`, `kind` in `note|build|test|warn`, `text`). The shim
  posts `build started` / `build finished (exit N, duration)`. The file
  rotates to `board.jsonl.1` once it exceeds 1 MB.
- `orch.py with-slot -- <cmd>` runs any command while holding one slot; the
  `official`/`regress` triage stages use it automatically (in a coordinated
  environment) so CPython runs never overlap with other agents' builds beyond
  the slot limit.

```bash
uv run --python 3.14.9 tools/orch/orch.py board          # last 30 entries + slot holders
uv run --python 3.14.9 tools/orch/orch.py say "text" [--kind K]
uv run --python 3.14.9 tools/orch/orch.py slots          # holders and waiters
uv run --python 3.14.9 tools/orch/orch.py with-slot -- <cmd...>
```

`say` takes the lane and task from `HYDRO_ORCH_LANE`/`HYDRO_ORCH_TASK`. The
harness prompt ends with a short `Coordination:` block that tells agents a
wait is normal, to never kill/retry queued cargo commands or start parallel
cargo runs, and to use `board`/`slots`/`say`.

## Lanes

A lane is a self-contained pair of git worktrees so several dispatcher runs
can work in parallel:

```text
<canonical-parent>/lanes/<N>/hydro   git worktree of this repo, branch lane/<N>
<canonical-parent>/lanes/<N>/tea     git worktree of ../tea,  branch lane/<N>
```

Tea path-depends on `../hydro`, so every lane keeps that sibling relation and
validates the lane's own Hydro tree. Cargo builds into each worktree's own
`target/`; lanes share nothing at build time except the repositories.

- `lane create N` refuses an existing lane, the `lanes/<N>` directory or a
  `lane/N` branch. It adds the hydro worktree from the canonical
  `refs/heads/main` and the tea worktree from tea's current HEAD, then seeds
  the lane's `.hydro/`: `.hydro/cpython` becomes a symlink to the canonical
  CPython source cache, and `.hydro/official/oracle-cache.json` /
  `.hydro/orch/probe.json` are copied when the canonical checkout has them.
  It prints the lane hydro path on stdout and rolls back both worktrees when
  either `git worktree add` fails.
- `lane list` prints one row per lane: hydro branch, tea branch, dirty state
  (tracked or untracked changes in the hydro worktree) and the dispatcher
  `LOCK` holder (using the same `lock.py` logic as `run`).
- `lane remove N` refuses while either worktree is dirty or while the hydro
  dispatcher lock is held by a live pid; `--force` removes anyway. It removes
  both worktrees and deletes `lane/N` in each repository only when that
  branch is already merged into that repository's `main`; unmerged branches
  are kept and reported.
- `lane sync N` refuses a dirty lane or a worktree that is not on `lane/N`,
  then runs `git merge main` inside the lane hydro worktree. A conflicting
  merge stops with a git error and leaves the conflict in the lane for the
  caller to resolve; the lane stays on `lane/N`.
- `lane status` prints a combined table (lane, task id, status, duration)
  from every lane's `.hydro/orch/*/result.json`.
- `merge-lane N` merges `lane/N` into `main` in the canonical repository. It
  requires a clean canonical tree on `main` and no live dispatcher lock in
  the lane, runs `git merge --no-ff`, and prints the merge commit. Syncing
  the lane afterwards is the caller's job (`lane sync N`). A conflict leaves
  the canonical worktree in the merge for the caller to resolve.

Run a task inside a lane with `--repo <canonical-parent>/lanes/<N>/hydro`.
The run's branch, lock, ledger and results all stay in that lane's
`.hydro/orch`.

Every lane has its own `ledger.jsonl` and `result.json` files. The monitor
reads the `.hydro/orch` of the repository it is pointed at, so by default it
shows the canonical checkout only. Use `orch.py lane status` for a combined
view of every lane, or run the monitor with `--repo` pointing at a single
lane hydro worktree.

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

Cost accounting reads the harness stream after the run:

- `omp --mode json` emits one assistant message in `message_end` and again
  in `turn_end` (and every message once more inside `agent_end`). The
  assistant messages, keyed by `message.responseId` (falling back to the
  timestamp), are counted once; their `message.usage` cost and token fields
  are summed.
- `cmd` reports token counts on its final `{"type": "result", …}` line.
  It does not report a monetary cost, so `cost_usd` stays `null`.

Unknown numbers are always `null`, never `0`.

## Monitor

`monitor/monitor.py` is a read-only live view of dispatcher runs (HTTP
dashboard by default, `--tui`, or `--once` for a text snapshot). It reads
`.hydro/orch/*/result.json`, the harness streams, `ledger.jsonl`,
`tests/orch/baseline.json` and `tests/orch/relevant.json`.

The coordination panel (text and HTML, also in `/api/state` under `coord`)
shows the build slot holders and waiters and the last 10 board entries. It
only reads `${XDG_RUNTIME_DIR:-/tmp}/hydro-orch`; a missing runtime directory
or malformed files simply render `n/a`.

The monitor reads the `.hydro/orch` of the repository it is pointed at; it
does not aggregate lanes. Run it with `--repo <lane hydro>` for one lane, or
use `orch.py lane status` for every lane's results in one table (see
[Lanes](#lanes)).

```bash
uv run --python 3.14.9 tools/orch/monitor/monitor.py --once --stream .hydro/orch/T010/omp.out.jsonl
```

Live activity aggregates whole streams, not a byte window: harness files grow
to tens of megabytes and end in single events larger than any fixed tail, so
each refresh reads only the bytes appended since the last poll. Streaming
deltas collapse into one line per thinking block, one per assistant text
block and one per tool call with its status; `task` calls show their
subagent count, `edit`/`write` calls count the files they touch, and `bash`
output is never inlined (the command line, first 120 characters, is).
The page header shows `relevant tests: <passes>/<total>` from
`tests/orch/relevant.json`; excluded tests are dimmed in the full test table
and left out of the counts.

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

- `build` builds the runtime: `cargo build --release -p hydro-runtime`.
- `tea` builds the sibling Tea checkout
  (`cargo build --release --manifest-path ../tea/Cargo.toml`). Tea's manifest
  depends on `../hydro`, so the stage runs whenever a `tea` checkout exists
  next to the repository under test: the canonical `<tea>/../hydro` pair and
  every `lanes/<N>/{hydro,tea}` pair qualify. An ad-hoc worktree without a
  sibling `tea` directory is skipped with a `no Tea checkout at …` note and
  the `build` stage still runs.
- `official` runs triage with `--relevant` on the task's `tests`. It pins
  `HYDRO_BIN` to the sibling Tea release binary
  (`<repo>/../tea/target/release/tea`) whenever that sibling exists, so a
  lane's official stage exercises the lane's own Tea/Hydro build rather than
  the canonical one. Each test's
  status is compared with `tests/orch/baseline.json`: it must not rank worse
  (`hydro_pass` > `hydro_fail` > `timeout`/`zero_tests`), and when both sides
  parse unittest footers, `ran` must not drop and `failed` must not grow.
  `expected_fail`/`cpython_fail` baselines are never trusted.
- `regress` runs a fixed sample of 12 currently-passing relevant tests (the
  first 12 sorted `hydro_pass` names in the baseline) and requires all of them
  to stay `hydro_pass`; it uses the same `HYDRO_BIN` rule as `official`.

## Guards

- `deleted_tests` compares test-marker totals over the whole diff: a
  violation is reported only when the diff removes more `#[test]` / `def
  test_` markers than it adds anywhere. Moving or splitting tests across
  files is therefore allowed; the detail lists the files with net removals.

## Tests

```bash
uv run --python 3.14.9 -m unittest discover tools/orch/tests
uv run --python 3.14.9 -m unittest discover tools/orch/monitor/tests
```

The suites build throwaway git repositories, use fake `omp` and fake `cargo`
scripts on `PATH`, and never run cargo or a real harness. The lane tests create
canonical `hydro`/`tea` repositories in a temporary directory and exercise
worktree creation, removal, sync, merge and lane-scoped runs on them. The
coordination tests use a temporary `XDG_RUNTIME_DIR` and fake cargo to cover
slot acquire/release, waiting messages and interruption, SIGKILL crash
recovery, board append/rotation, the `board`/`say`/`slots`/`with-slot`
commands and the PATH/task/lane wiring in harness and gate environments. The
monitor tests include a trimmed excerpt of a real omp stream
(`monitor/tests/fixtures/omp_excerpt.jsonl`) and cover the read-only
coordination panel, including HTML escaping of board text.

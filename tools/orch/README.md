# orch — orchestration dispatcher

`tools/orch` runs a coding-agent task against this repository and accepts or
rejects the work through a fixed gate. It is dependency-free: Python 3.14.9
via `uv`, standard library only. All state lives in `.hydro/orch/` (ignored).

## Commands

```bash
uv run --python 3.14.9 tools/orch/orch.py run <task-file> [--merge] [--dry-run] [--repo PATH] [--mem-max LIMIT]
uv run --python 3.14.9 tools/orch/orch.py gate [--task <task-file>] [--base <rev>] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py guards --base <rev> --task <task-file> [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py ledger [--last N] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py steer <task-id|lane/N> "message" [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py followup <task-id|lane/N> "message" [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py abort <task-id|lane/N> [--repo PATH]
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
  branch or starting anything. `--mem-max LIMIT` sets the per-agent memory
  limit (see [Memory containment](#memory-containment)).
- `gate` runs the selected stages (`fmt`, `clippy`, `nextest`, `build`,
  `tea`, `official`, `regress`, `compat`) on the current tree.
- `guards` prints `rule`, `path`, `detail` for every diff violation.
- `steer` / `followup` / `abort` act on a *running* omp task through its
  control channel (see [Steering a running agent](#steering-a-running-agent)).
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
uv run --python 3.14.9 tools/orch/orch.py say "text" [--kind K] [--to TASK] [--repo PATH]
uv run --python 3.14.9 tools/orch/orch.py slots          # holders and waiters
uv run --python 3.14.9 tools/orch/orch.py with-slot -- <cmd...>
```

`say` takes the lane and task from `HYDRO_ORCH_LANE`/`HYDRO_ORCH_TASK`.
`say --to TASK` is the message-board bridge: it steers that running task and
also appends the same text to the board (the board entry is written even when
the steer fails, so the note is never lost). The harness prompt ends with a
short `Coordination:` block that tells agents a wait is normal, to never
kill/retry queued cargo commands or start parallel cargo runs, and to use
`board`/`slots`/`say`.

## Steering a running agent

omp harness runs start in RPC mode
(`omp --mode rpc --no-session --auto-approve --thinking max --max-time …
--max-cost …`). The dispatcher sends the same `orchestrate` prompt it used in
print mode, but as one `{"type": "prompt", "message": …}` command on stdin,
and keeps stdin open. It ends the run on the matching `prompt_result` frame
(`status` `completed|aborted|error`); when that frame reports
`sessionSettled: false`, it waits for the following `session_settled` frame so
queued follow-ups and background subagent work still count. It then closes
stdin and waits for omp to shut down (30 s grace, process-group kill
afterwards).

`--max-time` and `--max-cost` keep working in RPC mode: omp arms the agent deadline
from `--max-time` and the session cost gate from `--max-cost` (a cap hit is
reported as `prompt_result.error.code = "cost_cap"`). The dispatcher's own
wall-clock timeout and process-group kill remain as backstop. The full RPC
stream (including `ready`, `response` and `prompt_result` frames) is still
written to `<harness>.out.jsonl`, so accounting and the monitor keep working;
unknown frame types are ignored.

While an omp run is live, a dispatcher thread serves
`<task_dir>/control` — a Unix socket, mode `0600`. The protocol is one line
in, one line out:

```text
steer <text>      -> ok | err: ...
followup <text>   -> ok | err: ...
abort             -> ok | err: ...
```

Each accepted request becomes the matching RPC command (`steer`, `follow_up`,
`abort`) on the agent's stdin and is appended to
`<task_dir>/steering.jsonl` (`ts`, `round`, `kind`, `text`, `reply`). Text is
whitespace-collapsed to stay on one protocol line.

```bash
uv run --python 3.14.9 tools/orch/orch.py steer T010 "replace the stub with the real parser"
uv run --python 3.14.9 tools/orch/orch.py followup T010 "then run the gate once"
uv run --python 3.14.9 tools/orch/orch.py abort T010
uv run --python 3.14.9 tools/orch/orch.py steer lane/2 "keep the diff under 200 lines"
```

The first argument is a task id in `<repo>/.hydro/orch`, or a lane name
(`lane/2` / `lanes/2`) which resolves to the lane hydro worktree's single
live task. When a lane has several live tasks the command refuses and asks
for `--repo <lane>/hydro` plus the task id. Fix-round runs (`omp.fixN`) use
the same channel and round number. `cmd` runs are unchanged and have no
control channel; steering one reports `not supported` (a finished omp task
reports "run is not active").

If the socket path is too long for `AF_UNIX` (very deep worktree paths), the
run log gets a `warning: steering unavailable: …` line and the harness runs
without a control channel.

## Memory containment

Every harness start — omp and cmd — runs inside a transient systemd user
scope when user sessions are available:

```text
systemd-run --user --scope --quiet -p MemoryMax=<limit> -p MemorySwapMax=0 \
  --unit hydro-orch-<lane>-<task>-<round> -- <harness command>
```

The limit defaults to `18G` and is set with `--mem-max LIMIT` on `run` or
`HYDRO_AGENT_MEM_MAX` (CLI wins). Lane `lane/2` and task ids are sanitized to
systemd unit characters; rounds make the unit unique per harness start.

Availability is probed once per dispatcher process
(`systemd-run --user --scope -p MemoryMax=1G --quiet true`) and cached. When
the probe fails the harness runs unwrapped and the run log starts with
`warning: systemd user scopes unavailable; running without a memory limit
(HYDRO_AGENT_MEM_MAX=18G not enforced)`. `HYDRO_ORCH_SCOPE=off` forces that
fallback and `HYDRO_ORCH_SCOPE=on` skips the probe (tests use both).

A scope's processes stay in the harness's session and process group, so the
existing timeout kill (`killpg`) still works; the kill path additionally runs
`systemctl --user stop <unit>.scope` to sweep subagents that left the process
group. Before starting, a leftover *finished* unit of the same name is
`reset-failed`; an active unit is never stopped (it may belong to another
dispatcher, and `systemd-run` reports the collision).

After a wrapped run the dispatcher reads the scope's `Result` property once
(`systemctl --user show <unit>.scope -p Result --value`). `oom-kill` records
`"oom_killed": true` in that run's `result.json` `harness_runs` entry; any
other result records `false`, and unwrapped runs record `null` (unknown, not
zero).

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
stdout/stderr (`<harness>.out.jsonl`, `<harness>.err.log`),
`gate-<stage>.log`, and — for omp runs — the `control` socket while the run
is live and `steering.jsonl` with every accepted steer/followup/abort. A
single JSON line per run is appended to `.hydro/orch/ledger.jsonl`.
`result.json` records status (`green|red|rejected|error`), base/head, rounds,
stage results, guard violations, duration, harness exit code, cost/token
numbers when the harness JSON provides them, and one entry per harness run
under `harness_runs` with `oom_killed` (`true`/`false`, or `null` when the
run had no systemd scope).

Cost accounting reads the harness stream after the run:

- `omp --mode rpc` emits one assistant message in `message_end` and again
  in `turn_end` (and every message once more inside `agent_end`); the RPC
  `ready`/`response`/`prompt_result` frames are ignored by the parser. The
  assistant messages, keyed by `message.responseId` (falling back to the
  timestamp), are counted once; their `message.usage` cost and token fields
  are summed.
- `cmd` reports token counts on its final `{"type": "result", …}` line.
  It does not report a monetary cost, so `cost_usd` stays `null`.

Unknown numbers are always `null`, never `0`.

## Monitor

`monitor/monitor.py` is a live view of dispatcher runs (HTTP dashboard by
default, `--tui`, or `--once` for a text snapshot). It reads
`.hydro/orch/*/result.json`, `steering.jsonl`, the harness streams,
`ledger.jsonl`, `tests/orch/baseline.json` and `tests/orch/relevant.json`.

The dispatcher task panel lists every task's steering messages (also under
`tasks.results[].steering` / `tasks.running[].steering` in `/api/state`), and
every running omp task with a live control socket gets a small input box and
`steer` button. The button POSTs JSON `{"task": "<id>", "message": "..."}`
to `/api/steer`, which forwards `steer <text>` through the task's control
channel and returns `{"ok": true}` or an error.

`/api/steer` is the monitor's only write endpoint; everything else stays
read-only, and the monitor never creates sockets, logs or runtime state on
its own. It is localhost-only: the request's `Host` must be
`127.0.0.1`/`localhost`/`::1` (DNS rebinding defence), and an `Origin`
header, when present, must be local too. `Content-Type` must be
`application/json`, the body is capped at 64 KiB, and only task ids are
accepted. A request that fails the Host/Origin check gets `403`; a task
without a live control channel answers `409`.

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
scripts on `PATH`, and never run cargo or a real harness. Harness scopes are
disabled in tests through `HYDRO_ORCH_SCOPE=off`; the memory tests use fake
`systemd-run`/`systemctl` scripts and assert the scope arguments, the
unwrapped warning and the recorded `oom_killed` value. The RPC tests use a
fake omp that speaks the same JSON-lines protocol (`ready`, `response`,
session events, `prompt_result`) and cover prompt-over-stdin, prompt_result /
`session_settled` end detection, process exits, timeout kills, and
steer/followup/abort over the control socket; a captured real RPC stream is
in `tests/fixtures/omp_rpc_excerpt.jsonl`. The steering tests cover the
control socket, the `steer`/`followup`/`abort`/`say --to` CLI, lane-name
targets and the "not supported" cmd path. The lane tests create canonical
`hydro`/`tea` repositories in a temporary directory and exercise worktree
creation, removal, sync, merge and lane-scoped runs on them. The coordination
tests use a temporary `XDG_RUNTIME_DIR` and fake cargo to cover slot
acquire/release, waiting messages and interruption, SIGKILL crash recovery,
board append/rotation, the `board`/`say`/`slots`/`with-slot` commands and the
PATH/task/lane wiring in harness and gate environments. The monitor tests
include trimmed excerpts of real omp streams
(`monitor/tests/fixtures/omp_excerpt.jsonl` and the RPC excerpt) and cover the
coordination panel, steering lists, the `/api/steer` Host/Origin checks and
HTML escaping of board and steering text.

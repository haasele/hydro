+++
id = "T001"
title = "Live status monitor for orchestration runs"
harness = "cmd"
allowed_paths = ["tools/orch/monitor/"]
+++

# T001 — Live monitor (read-only dashboard)

Build `tools/orch/monitor/monitor.py`: a **read-only, standard-library-only**
Python 3.14 tool (run via `uv run --python 3.14.9 tools/orch/monitor/monitor.py`)
that lets a human watch what the coding agents and gates are doing, without
asking anyone. Edit only files under `tools/orch/monitor/`. Do not run cargo,
do not touch other directories (another agent is working in `tools/orch/orchlib/`
at the same time: never edit it).

## Modes

- default: HTTP server on `127.0.0.1:8765` (`--port`), serving one
  self-contained HTML page (inline CSS/JS, dark theme, no external
  resources) at `/` and JSON at `/api/state`. The page polls `/api/state`
  every 3 s and re-renders without reloading; it must keep scroll position
  and show "last updated" and a clear "disconnected" state if polling fails.
- `--tui`: refresh a plain-text view in the terminal every 3 s (ANSI clear,
  no curses), same data. `--once` prints one snapshot as text and exits
  (used by tests).
- Bind to localhost only. Never write anywhere except stdout. Never execute
  anything from the files it reads. Escape all text rendered into HTML
  (agent output is untrusted).

## Data it must show (all best effort; a missing source shows "n/a", never crashes)

Paths are relative to the repo root (find it with `git rev-parse --show-toplevel`
from the script location).

1. **Agent processes:** scan `/proc` (Linux) or `ps -eo pid,etime,args` for
   processes whose argv[0] basename is `omp`, `cmd`, `commandcode` or
   `opencode`; show pid, elapsed time, harness, and the first 100 chars of
   the prompt (truncate; redact nothing else). Also show running `cargo`,
   `rustc` and `cpython_triage.py` processes as counts with the longest
   elapsed time.
2. **Dispatcher tasks:** every `.hydro/orch/<id>/result.json` plus
   `.hydro/orch/ledger.jsonl` (last 20 lines): id, title, status
   (`green|red|rejected|error|running`), rounds, duration, gate stage
   results as colored chips, cost if present. A task directory without
   `result.json` but with a harness output file is `running`.
3. **Live agent activity:** for each running task (and for every extra file
   given with `--stream <path>`, repeatable), tail the harness output file
   (`.hydro/orch/<id>/*.out.jsonl`; NDJSON events from `cmd --output-format
   json` or `omp --mode json`; tolerate unknown shapes and malformed lines).
   Show: number of turns, number of tool calls, the last 12 events as one
   short line each (event type + tool name + first 120 chars of the
   argument or text), and the time since the last event (highlight in red
   when > 10 minutes: probably stuck). Read only the last 256 KiB of a file.
4. **Git:** current branch, HEAD short hash + subject, last 8 commits, number
   of modified/untracked files (`git status --porcelain`), `git diff --stat`
   summary line, and `orch/*` branches with their last commit subject.
5. **Official test triage:** `.hydro/official/results.jsonl`: number of
   records recorded and counts by `status` (one JSON object per line, key
   `status`; the file may be partially written), plus the 5 most recent
   records (`name`, `status`, `error` first 100 chars). If
   `tests/orch/baseline.json` exists, show how many tests are better/worse
   than the baseline (same format as in `tasks/T000-dispatcher.md`).
6. **System:** load average, MemAvailable (MB) from `/proc/meminfo`, and
   free disk space of the repo filesystem.

## Behaviour

- Every `/api/state` call recomputes everything within 1 s typical; cache
  git calls for 2 s; every subprocess uses a 5 s timeout.
- Highlight problems at the top in a banner: red/rejected tasks, agent
  silent > 10 min, MemAvailable < 4000 MB, a failed gate stage.
- Keep the code simple: `monitor.py` ≤ 700 lines total, helper modules in
  `tools/orch/monitor/` allowed (`sources.py`, `render.py`), no classes
  with inheritance, no third-party imports, no asyncio.
- `http.server.ThreadingHTTPServer` with a small handler is fine.

## Tests (`tools/orch/monitor/tests/`, unittest, no network access except
localhost, no cargo)

- parse tolerance: truncated last JSONL line, empty file, unknown event shapes;
- ledger/result parsing with temp directories;
- `--once` on a synthetic repo directory (temp git repo with a fake
  `.hydro/orch` and `.hydro/official` tree) prints all section headings;
- HTML escaping: an event text of `<script>alert(1)</script>` appears escaped
  in the HTML and in `/api/state` as plain string;
- `/api/state` served on an ephemeral port returns JSON with the keys
  `agents, tasks, streams, git, official, system, alerts`.

## Acceptance

1. `uv run --python 3.14.9 -m unittest discover tools/orch/monitor/tests` passes.
2. `uv run --python 3.14.9 tools/orch/monitor/monitor.py --once` runs in the
   real repository and prints every section.
3. `monitor.py --stream <file>` works with a `cmd` NDJSON file such as the
   one at the path the human passes in; unknown/odd lines never crash it.
4. Nothing outside `tools/orch/monitor/` changed.

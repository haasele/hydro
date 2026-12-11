"""Fake omp RPC and systemd scripts for the dispatcher tests.

The fake omp speaks the same newline-delimited JSON protocol as
``omp --mode rpc``: ``ready`` first, ``response`` frames for commands, session
events for the run, and one ``prompt_result`` when the prompt's work settles.
Nothing here touches the network or a real systemd.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

FAKE_OMP = '''#!{python}
import json, os, sys, time

LOG = os.environ.get("FAKE_OMP_LOG", "")
MODE = os.environ.get("FAKE_OMP_MODE", "immediate")
PID_FILE = os.environ.get("FAKE_OMP_PID_FILE", "")
EDIT_FILE = os.environ.get("FAKE_OMP_EDIT", "")
prompt_id = None

if PID_FILE:
    with open(PID_FILE, "w", encoding="utf-8") as handle:
        handle.write(str(os.getpid()))
if EDIT_FILE:
    with open(EDIT_FILE, "a", encoding="utf-8") as handle:
        handle.write("changed by fake omp\\n")


def log(entry):
    if not LOG:
        return
    with open(LOG, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(entry) + "\\n")


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\\n")
    sys.stdout.flush()


def complete(status="completed"):
    send({"type": "prompt_result", "id": prompt_id, "agentInvoked": True,
          "status": status, "sessionSettled": True})


send({"type": "ready", "protocolVersion": 1, "supportedProtocolVersions": [1, 2],
      "maxFrameBytes": 1048576, "maxReassembledFrameBytes": 67108864})
send({"type": "extension_ui_request", "id": "ui-1", "method": "setWidget",
      "widgetKey": "w"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    command = json.loads(line)
    kind = command.get("type")
    entry = {"kind": kind}
    for key in ("id", "message", "cancelled"):
        if key in command:
            entry[key] = command[key]
    log(entry)
    if kind == "prompt":
        prompt_id = command.get("id")
        if MODE == "reject":
            send({"type": "response", "id": prompt_id, "command": "prompt",
                  "success": False, "error": "bad prompt"})
            continue
        send({"type": "response", "id": prompt_id, "command": "prompt", "success": True})
        send({"type": "agent_start"})
        send({"type": "message_end", "message": {"role": "assistant",
              "responseId": "r1", "content": [{"type": "text", "text": "done"}],
              "usage": {"input": 10, "output": 5, "totalTokens": 15,
                        "cost": {"total": 0.02}}}})
        send({"type": "agent_end", "messages": [{"role": "assistant",
              "responseId": "r1", "usage": {"input": 10, "output": 5,
              "totalTokens": 15, "cost": {"total": 0.02}}}],
              "isTerminal": True, "yielded": True})
        if MODE == "immediate":
            complete()
        elif MODE == "settle":
            send({"type": "prompt_result", "id": prompt_id, "agentInvoked": True,
                  "status": "completed", "sessionSettled": False})
            time.sleep(0.3)
            send({"type": "session_settled"})
        elif MODE == "exit":
            sys.exit(3)
    elif kind == "steer":
        send({"type": "response", "id": command.get("id"), "command": "steer",
              "success": True})
        if MODE == "steer":
            complete()
    elif kind == "follow_up":
        send({"type": "response", "id": command.get("id"), "command": "follow_up",
              "success": True})
        if MODE == "followup":
            complete()
    elif kind == "abort":
        send({"type": "response", "id": command.get("id"), "command": "abort",
              "success": True})
        complete("aborted")
'''

FAKE_SYSTEMD_RUN = """#!/bin/sh
printf 'systemd-run %s\\n' "$*" >> "$FAKE_SCOPE_LOG"
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
[ $# -gt 0 ] && shift
exec "$@"
"""

FAKE_SYSTEMCTL = """#!/bin/sh
printf 'systemctl %s\\n' "$*" >> "$FAKE_SCOPE_LOG"
if [ "$1" = "--user" ] && [ "$2" = "show" ]; then
  echo "${FAKE_SCOPE_RESULT:-success}"
fi
exit 0
"""


def make_fake_rpc_omp(directory: Path) -> Path:
    """Create an executable fake omp that speaks RPC on stdin/stdout."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "omp"
    path.write_text(FAKE_OMP.replace("{python}", sys.executable), encoding="utf-8")
    path.chmod(0o755)
    return path


def make_fake_scope(directory: Path) -> Path:
    """Create fake systemd-run/systemctl scripts that record their calls."""
    directory.mkdir(parents=True, exist_ok=True)
    for name, body in (("systemd-run", FAKE_SYSTEMD_RUN), ("systemctl", FAKE_SYSTEMCTL)):
        path = directory / name
        path.write_text(body, encoding="utf-8")
        path.chmod(0o755)
    return directory


def read_log(path: Path) -> list[dict]:
    """Parse a fake harness or scope log into JSON objects."""
    try:
        text = Path(path).read_text(encoding="utf-8")
    except OSError:
        return []
    entries = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            value = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(value, dict):
            entries.append(value)
    return entries

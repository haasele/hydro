"""Shared helpers for the orch unittest suite."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

ORCH_DIR = Path(__file__).resolve().parents[1]


def run_command(argv, cwd, env=None, check=True):
    """Run a command and return its completed process."""
    proc = subprocess.run(
        [str(part) for part in argv],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        env=env,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"command failed ({proc.returncode}): {argv}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return proc


def git(root, *args, check=True):
    """Run git in root and return stripped stdout."""
    return run_command(["git", *args], root, check=check).stdout.strip()


def commit_all(root, message="update"):
    """Stage and commit everything, returning the new head."""
    git(root, "add", "-A")
    git(root, "commit", "-m", message)
    return git(root, "rev-parse", "HEAD")


def init_repo(root):
    """Create a small git repository with one initial commit."""
    git(root, "init", "-b", "main")
    git(root, "config", "user.email", "orch@example.com")
    git(root, "config", "user.name", "Orch Tests")
    (root / ".gitignore").write_text(".hydro/\n", encoding="utf-8")
    (root / "AGENTS.md").write_text("agents\n", encoding="utf-8")
    (root / "README.md").write_text("readme\n", encoding="utf-8")
    (root / "allowed.txt").write_text("base\n", encoding="utf-8")
    (root / "Cargo.lock").write_text("# lock\n", encoding="utf-8")
    source = root / "crates" / "app" / "src"
    source.mkdir(parents=True)
    (source / "lib.rs").write_text(
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n"
        "#[test]\nfn adds() {\n    assert_eq!(add(1, 2), 3);\n}\n",
        encoding="utf-8",
    )
    (root / "crates" / "app" / "allowed.txt").write_text("base\n", encoding="utf-8")
    return commit_all(root, "init")


def write_task(
    root,
    name="task.md",
    task_id="T100",
    harness="omp",
    gate="[]",
    allowed='["allowed.txt"]',
    title="Fake task",
    body="Do the fake work.",
):
    """Write a minimal task file and return its path."""
    text = (
        "+++\n"
        f'id = "{task_id}"\n'
        f'title = "{title}"\n'
        f'harness = "{harness}"\n'
        f"allowed_paths = {allowed}\n"
        f"gate = {gate}\n"
        "+++\n\n"
        f"{body}\n"
    )
    path = root / name
    path.write_text(text, encoding="utf-8")
    return path


def make_fake_harness(directory, name="omp", body='echo "agent-output" >> allowed.txt'):
    """Create an executable fake harness script in directory."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / name
    script = (
        "#!/bin/sh\n"
        "set -e\n"
        f"{body}\n"
        "echo '{\"type\":\"result\",\"total_cost_usd\":0.02,"
        "\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}'\n"
    )
    path.write_text(script, encoding="utf-8")
    path.chmod(0o755)
    return path


def env_with_path(directory):
    """Return an environment with directory prepended to PATH.

    Tests never touch the real systemd: harness scopes are disabled unless a
    test explicitly enables them with fake systemd-run/systemctl scripts.
    """
    env = os.environ.copy()
    env["PATH"] = str(directory) + os.pathsep + env.get("PATH", "")
    env["HYDRO_ORCH_SCOPE"] = "off"
    return env

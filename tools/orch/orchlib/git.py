"""Thin, explicit wrappers around the git command line."""

from __future__ import annotations

import subprocess
from pathlib import Path


class GitError(RuntimeError):
    """Raised when a git command fails."""


def run_git(
    root: Path,
    *args: str,
    check: bool = True,
    input_text: str | None = None,
) -> subprocess.CompletedProcess:
    """Run git with -C root and return the completed process."""
    command = ["git", "-C", str(root), *args]
    try:
        proc = subprocess.run(
            command, capture_output=True, text=True, input=input_text
        )
    except OSError as exc:
        raise GitError(f"cannot run git: {exc}") from exc
    if check and proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise GitError(f"git {' '.join(args)} failed: {detail}")
    return proc


def repo_root(start: Path) -> Path | None:
    """Return the repository root for start, or None when outside git."""
    proc = run_git(start, "rev-parse", "--show-toplevel", check=False)
    if proc.returncode != 0:
        return None
    return Path(proc.stdout.strip())


def current_branch(root: Path) -> str:
    """Return the current branch name or 'HEAD' when detached."""
    return run_git(root, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()


def head_rev(root: Path) -> str:
    """Return the full hash of HEAD."""
    return run_git(root, "rev-parse", "HEAD").stdout.strip()


def status_tracked(root: Path) -> str:
    """Return porcelain status for tracked files only."""
    return run_git(root, "status", "--porcelain", "--untracked-files=no").stdout


def branch_exists(root: Path, name: str) -> bool:
    """Return True when the local branch exists."""
    proc = run_git(root, "rev-parse", "--verify", "--quiet", f"refs/heads/{name}", check=False)
    return proc.returncode == 0


def create_branch(root: Path, name: str) -> None:
    """Create and switch to a new branch."""
    run_git(root, "checkout", "-b", name)


def checkout(root: Path, name: str) -> None:
    """Switch to an existing branch."""
    run_git(root, "checkout", name)


def add_all(root: Path) -> None:
    """Stage every non-ignored change in the worktree."""
    run_git(root, "add", "-A")


def commit(
    root: Path,
    message: str,
    no_verify: bool = False,
    allow_empty: bool = True,
) -> None:
    """Create a commit whose message is read from stdin."""
    args = ["commit", "-F", "-"]
    if no_verify:
        args.insert(1, "--no-verify")
    if allow_empty:
        args.insert(1, "--allow-empty")
    run_git(root, *args, input_text=message)


def merge_ff_only(root: Path, branch: str) -> None:
    """Fast-forward the current branch onto branch."""
    run_git(root, "merge", "--ff-only", branch)


def rev_parse(root: Path, rev: str) -> str:
    """Resolve a revision to its full hash."""
    return run_git(root, "rev-parse", rev).stdout.strip()


def diff_name_only(root: Path, base: str) -> list[str]:
    """Return paths changed between base and the working tree."""
    output = run_git(root, "diff", "--name-only", base, "--").stdout
    return [line for line in output.splitlines() if line.strip()]


def untracked_files(root: Path) -> list[str]:
    """Return non-ignored untracked files."""
    output = run_git(root, "ls-files", "--others", "--exclude-standard").stdout
    return [line for line in output.splitlines() if line.strip()]


def diff_text(root: Path, base: str) -> str:
    """Return a zero-context unified diff between base and the worktree."""
    return run_git(root, "diff", "--no-color", "--no-ext-diff", "-U0", base, "--").stdout

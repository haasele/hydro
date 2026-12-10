"""Parallel lane worktrees: <canonical-parent>/lanes/<N>/{hydro,tea}.

A lane is a self-contained pair of git worktrees so several dispatcher runs
can work in parallel.  The canonical layout keeps ``hydro`` and ``tea`` as
siblings; Tea path-depends on ``../hydro``, so every lane mirrors that
relation and builds into its own target directories.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
from dataclasses import dataclass
from pathlib import Path

from . import git, lock

LANES_DIR = "lanes"
LANE_BRANCH_PREFIX = "lane/"
MAIN_BRANCH = "main"
STATE_DIR = ".hydro"


class LaneError(RuntimeError):
    """Raised for lane preconditions and worktree failures."""


@dataclass
class Lane:
    """Paths and branch name of one lane."""

    number: str
    root: Path
    hydro: Path
    tea: Path

    @property
    def branch(self) -> str:
        """Return the shared branch name of the lane worktrees."""
        return LANE_BRANCH_PREFIX + self.number


def validate_number(number: str) -> str:
    """Return a path-safe lane name, or raise LaneError."""
    text = str(number).strip()
    safe = text and text[0].isalnum() and all(
        char.isalnum() or char in "._-" for char in text
    )
    if not safe:
        raise LaneError(
            f"invalid lane name '{number}': use letters, digits, '.', '_' or '-'"
        )
    return text


def canonical_root(root: Path) -> Path:
    """Return the main worktree of the repository containing root."""
    root = Path(root)
    proc = git.run_git(root, "worktree", "list", "--porcelain", check=False)
    if proc.returncode == 0:
        for line in proc.stdout.splitlines():
            if line.startswith("worktree "):
                return Path(line[len("worktree ") :]).resolve()
    return root.resolve()


def lanes_root(canonical: Path) -> Path:
    """Return the directory that holds every lane of a canonical checkout."""
    return Path(canonical).parent / LANES_DIR


def lane_for(canonical: Path, number: str) -> Lane:
    """Return the Lane paths for a number without touching the filesystem."""
    name = validate_number(number)
    root = lanes_root(canonical) / name
    return Lane(number=name, root=root, hydro=root / "hydro", tea=root / "tea")


def worktree_dirty(root: Path) -> str:
    """Return porcelain status for a worktree, including untracked files."""
    return git.run_git(root, "status", "--porcelain").stdout


def _sort_key(name: str) -> tuple[int, int, str]:
    """Sort numeric lane names numerically before other names."""
    if name.isdigit():
        return (0, int(name), "")
    return (1, 0, name)


def existing(canonical: Path) -> list[Lane]:
    """Return every lane directory that contains a hydro or tea worktree."""
    root = lanes_root(Path(canonical))
    try:
        entries = [entry for entry in root.iterdir() if entry.is_dir()]
    except OSError:
        return []
    lanes: list[Lane] = []
    for entry in entries:
        try:
            name = validate_number(entry.name)
        except LaneError:
            continue
        if (entry / "hydro").is_dir() or (entry / "tea").is_dir():
            lanes.append(
                Lane(number=name, root=entry, hydro=entry / "hydro", tea=entry / "tea")
            )
    lanes.sort(key=lambda lane: _sort_key(lane.number))
    return lanes


def _seed_state(canonical: Path, lane: Lane) -> None:
    """Link the shared CPython cache and copy the reusable probe caches."""
    state = lane.hydro / STATE_DIR
    state.mkdir(parents=True, exist_ok=True)
    link = state / "cpython"
    if not link.is_symlink() and not link.exists():
        os.symlink(
            Path(canonical) / STATE_DIR / "cpython",
            link,
            target_is_directory=True,
        )
    for relative in (Path("official") / "oracle-cache.json", Path("orch") / "probe.json"):
        source = Path(canonical) / STATE_DIR / relative
        if not source.is_file():
            continue
        target = state / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def _rollback(canonical: Path, tea: Path, lane: Lane) -> None:
    """Undo a partially created lane."""
    for repo, path in ((tea, lane.tea), (canonical, lane.hydro)):
        if path.exists():
            git.run_git(repo, "worktree", "remove", "--force", str(path), check=False)
        if path.exists():
            shutil.rmtree(path, ignore_errors=True)
        git.run_git(repo, "worktree", "prune", check=False)
        git.run_git(repo, "branch", "-D", lane.branch, check=False)
    try:
        lane.root.rmdir()
    except OSError:
        pass


def create(canonical: Path, number: str) -> Lane:
    """Create lane N: hydro from main, tea from its current HEAD branch."""
    canonical = canonical_root(canonical)
    lane = lane_for(canonical, number)
    if lane.root.exists():
        raise LaneError(f"lane {lane.number} already exists: {lane.root}")
    tea = canonical.parent / "tea"
    if not tea.is_dir():
        raise LaneError(f"no Tea checkout at {tea}")
    if not git.branch_exists(canonical, MAIN_BRANCH):
        raise LaneError(f"canonical repository has no {MAIN_BRANCH} branch: {canonical}")
    if git.branch_exists(canonical, lane.branch):
        raise LaneError(f"branch {lane.branch} already exists in {canonical}")
    if git.branch_exists(tea, lane.branch):
        raise LaneError(f"branch {lane.branch} already exists in {tea}")
    tea_start = git.current_branch(tea)
    if tea_start == "HEAD":
        tea_start = git.head_rev(tea)
    lane.root.parent.mkdir(parents=True, exist_ok=True)
    try:
        git.run_git(
            canonical,
            "worktree",
            "add",
            "-b",
            lane.branch,
            str(lane.hydro),
            f"refs/heads/{MAIN_BRANCH}",
        )
        git.run_git(
            tea, "worktree", "add", "-b", lane.branch, str(lane.tea), tea_start
        )
        _seed_state(canonical, lane)
    except Exception:
        _rollback(canonical, tea, lane)
        raise
    return lane


def _branch(repo_root: Path) -> str:
    """Return a worktree's current branch, or '-' when unavailable."""
    if not Path(repo_root).is_dir():
        return "-"
    try:
        return git.current_branch(repo_root)
    except git.GitError:
        return "-"


def _lock_text(lane: Lane) -> str:
    """Return 'free' or a description of the live dispatcher lock."""
    if not lane.hydro.is_dir():
        return "-"
    holder = lock.lock_holder(lock.lock_path(lane.hydro))
    return lock.describe(holder) if holder is not None else "free"


def lane_info(lane: Lane) -> dict:
    """Collect branch, dirty and lock state for one lane."""
    dirty = "-"
    if lane.hydro.is_dir():
        try:
            dirty = "yes" if worktree_dirty(lane.hydro).strip() else "no"
        except git.GitError:
            dirty = "-"
    return {
        "lane": lane.number,
        "branch": _branch(lane.hydro),
        "tea_branch": _branch(lane.tea),
        "dirty": dirty,
        "lock": _lock_text(lane),
    }


def _branch_merged(repo_root: Path, branch: str) -> bool:
    """Return True when branch is an ancestor of the repository's main branch."""
    target = MAIN_BRANCH
    if not git.branch_exists(repo_root, target):
        target = git.current_branch(repo_root)
    if target == "HEAD":
        return False
    proc = git.run_git(
        repo_root, "merge-base", "--is-ancestor", branch, target, check=False
    )
    return proc.returncode == 0


def remove(canonical: Path, number: str, force: bool = False) -> dict:
    """Remove both worktrees and delete branches that are already merged."""
    canonical = canonical_root(canonical)
    lane = lane_for(canonical, number)
    if not lane.root.exists():
        raise LaneError(f"lane {lane.number} does not exist: {lane.root}")
    tea = canonical.parent / "tea"
    problems: list[str] = []
    for path in (lane.hydro, lane.tea):
        if path.is_dir() and worktree_dirty(path).strip():
            problems.append(f"{path} has uncommitted changes")
    if lane.hydro.is_dir():
        holder = lock.lock_holder(lock.lock_path(lane.hydro))
        if holder is not None:
            problems.append(
                f"dispatcher LOCK is held in {lane.hydro} ({lock.describe(holder)})"
            )
    if problems and not force:
        raise LaneError("; ".join(problems) + " (use --force to remove anyway)")
    removed: list[str] = []
    for repo, path in ((canonical, lane.hydro), (tea, lane.tea)):
        if not path.exists():
            continue
        args = ["worktree", "remove"]
        if force:
            args.append("--force")
        args.append(str(path))
        git.run_git(repo, *args)
        removed.append(str(path))
    deleted: list[str] = []
    kept: list[str] = []
    for repo, label in ((canonical, "hydro"), (tea, "tea")):
        if not repo.is_dir():
            continue
        git.run_git(repo, "worktree", "prune", check=False)
        if not git.branch_exists(repo, lane.branch):
            continue
        if _branch_merged(repo, lane.branch):
            git.run_git(repo, "branch", "-D", lane.branch, check=False)
            deleted.append(f"{label}:{lane.branch}")
        else:
            kept.append(f"{label}:{lane.branch}")
    for directory in (lane.root, lane.root.parent):
        try:
            directory.rmdir()
        except OSError:
            break
    return {"removed": removed, "deleted": deleted, "kept": kept}


def sync(canonical: Path, number: str) -> str:
    """Merge main into the lane branch inside the lane hydro worktree."""
    canonical = canonical_root(canonical)
    lane = lane_for(canonical, number)
    if not lane.hydro.is_dir():
        raise LaneError(f"lane {lane.number} has no hydro worktree: {lane.hydro}")
    dirty = worktree_dirty(lane.hydro)
    if dirty.strip():
        raise LaneError(
            "lane worktree has uncommitted changes; commit or stash them first:\n"
            + dirty.strip()
        )
    current = git.current_branch(lane.hydro)
    if current != lane.branch:
        raise LaneError(
            f"lane worktree is on '{current}', expected '{lane.branch}'"
        )
    proc = git.run_git(lane.hydro, "merge", "--no-edit", MAIN_BRANCH)
    return (proc.stdout or proc.stderr).strip()


def merge_lane(canonical: Path, number: str) -> str:
    """Merge lane N into main in the canonical repository and return the head."""
    canonical = canonical_root(canonical)
    lane = lane_for(canonical, number)
    current = git.current_branch(canonical)
    if current != MAIN_BRANCH:
        raise LaneError(
            f"canonical repository is on '{current}', expected '{MAIN_BRANCH}'"
        )
    dirty = worktree_dirty(canonical)
    if dirty.strip():
        raise LaneError(
            "canonical repository has uncommitted changes; commit or stash them first:\n"
            + dirty.strip()
        )
    if not lane.hydro.is_dir():
        raise LaneError(f"lane {lane.number} has no hydro worktree: {lane.hydro}")
    holder = lock.lock_holder(lock.lock_path(lane.hydro))
    if holder is not None:
        raise LaneError(
            f"lane {lane.number} has a running dispatcher LOCK ({lock.describe(holder)})"
        )
    if not git.branch_exists(canonical, lane.branch):
        raise LaneError(f"branch {lane.branch} does not exist in {canonical}")
    git.run_git(canonical, "merge", "--no-ff", "--no-edit", lane.branch)
    return git.head_rev(canonical)


def _read_json(path: Path) -> dict | None:
    """Read a JSON object, returning None on any problem."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def lane_results(canonical: Path) -> list[dict]:
    """Collect one row per lane result.json across every lane."""
    rows: list[dict] = []
    for lane in existing(canonical):
        base = lane.hydro / STATE_DIR / "orch"
        try:
            directories = sorted(entry for entry in base.iterdir() if entry.is_dir())
        except OSError:
            continue
        for directory in directories:
            data = _read_json(directory / "result.json")
            if data is None:
                continue
            rows.append(
                {
                    "lane": lane.number,
                    "task": str(data.get("task") or directory.name),
                    "status": str(data.get("status") or "?"),
                    "duration_seconds": data.get("duration_seconds"),
                }
            )
    return rows


def format_duration(value: object) -> str:
    """Format a duration in seconds, or '-' when unknown."""
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return f"{value:.1f}s"
    return "-"


def format_table(headers: list[str], rows: list[list[str]]) -> str:
    """Render a simple left-aligned table."""
    widths = [len(header) for header in headers]
    for row in rows:
        for index, cell in enumerate(row):
            widths[index] = max(widths[index], len(cell))
    lines = ["  ".join(header.ljust(widths[index]) for index, header in enumerate(headers))]
    for row in rows:
        lines.append(
            "  ".join(cell.ljust(widths[index]) for index, cell in enumerate(row)).rstrip()
        )
    return "\n".join(line.rstrip() for line in lines)


def _resolve(override: str | None) -> Path:
    """Return the canonical repository root for --repo or the current directory."""
    start = Path(override).expanduser() if override else Path.cwd()
    if not start.is_dir():
        raise LaneError(f"not inside a git repository: {start}")
    root = git.repo_root(start.resolve())
    if root is None:
        raise LaneError(f"not inside a git repository: {start}")
    return canonical_root(root)


def _report(exc: Exception) -> int:
    """Print one lane error and return the CLI error code."""
    print(f"orch: error: {exc}", file=sys.stderr)
    return 2


def cmd_lane_create(number: str, repo: str | None = None) -> int:
    """Create a lane and print its hydro worktree path."""
    try:
        lane = create(_resolve(repo), number)
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    print(lane.hydro)
    return 0


def cmd_lane_list(repo: str | None = None) -> int:
    """Print one line per lane with branch, dirty and lock state."""
    try:
        lanes = existing(_resolve(repo))
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    if not lanes:
        print("lanes: none")
        return 0
    rows = []
    for lane in lanes:
        info = lane_info(lane)
        rows.append(
            [info["lane"], info["branch"], info["tea_branch"], info["dirty"], info["lock"]]
        )
    print(format_table(["lane", "branch", "tea-branch", "dirty", "lock"], rows))
    return 0


def cmd_lane_remove(number: str, force: bool, repo: str | None = None) -> int:
    """Remove both worktrees of a lane."""
    try:
        result = remove(_resolve(repo), number, force)
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    for path in result["removed"]:
        print(f"removed {path}")
    for name in result["deleted"]:
        print(f"deleted branch {name}")
    for name in result["kept"]:
        print(f"kept branch {name} (not merged)")
    return 0


def cmd_lane_sync(number: str, repo: str | None = None) -> int:
    """Merge main into a lane branch."""
    try:
        output = sync(_resolve(repo), number)
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    print(output or f"lane {number} synced with {MAIN_BRANCH}")
    return 0


def cmd_lane_status(repo: str | None = None) -> int:
    """Print a combined result table for every lane."""
    try:
        rows = lane_results(_resolve(repo))
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    if not rows:
        print("lane results: none")
        return 0
    cells = [
        [row["lane"], row["task"], row["status"], format_duration(row["duration_seconds"])]
        for row in rows
    ]
    print(format_table(["lane", "task", "status", "duration"], cells))
    return 0


def cmd_merge_lane(number: str, repo: str | None = None) -> int:
    """Merge lane N into main in the canonical repository."""
    try:
        head = merge_lane(_resolve(repo), number)
    except (LaneError, git.GitError, OSError) as exc:
        return _report(exc)
    print(f"merge commit: {head}")
    return 0

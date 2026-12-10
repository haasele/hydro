"""Task file parsing for the orchestration dispatcher."""

from __future__ import annotations

import re
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_GATE = ("fmt", "clippy", "nextest")
HARNESSES = ("omp", "cmd")
KNOWN_STAGES = ("fmt", "clippy", "nextest", "build", "tea", "official", "compat")
ID_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\Z")


class TaskError(ValueError):
    """Raised when a task file is missing or malformed."""


@dataclass
class Task:
    """A parsed orchestration task file."""

    id: str
    title: str
    harness: str
    allowed_paths: list[str]
    forbidden_paths: list[str] = field(default_factory=list)
    vendored_paths: list[str] = field(default_factory=list)
    gate: list[str] = field(default_factory=lambda: list(DEFAULT_GATE))
    crates: list[str] = field(default_factory=list)
    tests: list[str] = field(default_factory=list)
    max_fix_rounds: int = 2
    max_minutes: float = 180.0
    max_cost_usd: float = 30.0
    max_files: int = 400
    max_turns: int = 200
    model: str = ""
    body: str = ""
    path: str = ""


def split_front_matter(text: str) -> tuple[str, str]:
    """Split TOML front matter and the markdown body."""
    lines = text.splitlines()
    if not lines or lines[0].strip() != "+++":
        raise TaskError("task file must start with a '+++' front matter line")
    for index in range(1, len(lines)):
        if lines[index].strip() == "+++":
            body = "\n".join(lines[index + 1 :]).strip()
            return "\n".join(lines[1:index]), body
    raise TaskError("task file is missing the closing '+++' line")


def _require_string(data: dict, key: str) -> str:
    """Return a required non-empty string value."""
    if key not in data:
        raise TaskError(f"missing required key '{key}'")
    value = data[key]
    if not isinstance(value, str) or not value.strip():
        raise TaskError(f"key '{key}' must be a non-empty string")
    return value.strip()


def _string_list(data: dict, key: str, default: list[str] | None = None) -> list[str]:
    """Return a list-of-strings value, falling back to a default."""
    if key not in data:
        if default is None:
            raise TaskError(f"missing required key '{key}'")
        return list(default)
    value = data[key]
    if not isinstance(value, list):
        raise TaskError(f"key '{key}' must be a list of non-empty strings")
    if not all(isinstance(item, str) and item.strip() for item in value):
        raise TaskError(f"key '{key}' must be a list of non-empty strings")
    return [item.strip() for item in value]


def _number(data: dict, key: str, default: float) -> float:
    """Return a positive numeric value, falling back to a default."""
    if key not in data:
        return float(default)
    value = data[key]
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value <= 0:
        raise TaskError(f"key '{key}' must be a positive number")
    return float(value)


def _integer(data: dict, key: str, default: int) -> int:
    """Return a non-negative integer value, falling back to a default."""
    if key not in data:
        return default
    value = data[key]
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise TaskError(f"key '{key}' must be a non-negative integer")
    return value


def parse_task_text(text: str, source: str = "<string>") -> Task:
    """Parse task text with TOML front matter into a Task."""
    front, body = split_front_matter(text)
    try:
        data = tomllib.loads(front)
    except tomllib.TOMLDecodeError as exc:
        raise TaskError(f"{source}: invalid TOML front matter: {exc}") from exc
    task_id = _require_string(data, "id")
    if ID_PATTERN.fullmatch(task_id) is None:
        raise TaskError(f"invalid task id '{task_id}': use letters, digits, '.', '_' or '-'")
    harness = _require_string(data, "harness")
    if harness not in HARNESSES:
        raise TaskError(f"invalid harness '{harness}': expected one of {', '.join(HARNESSES)}")
    gate = _string_list(data, "gate", list(DEFAULT_GATE))
    for stage in gate:
        if stage not in KNOWN_STAGES:
            raise TaskError(f"unknown gate stage '{stage}': expected one of {', '.join(KNOWN_STAGES)}")
    max_files = _integer(data, "max_files", 400)
    if max_files < 1:
        raise TaskError("key 'max_files' must be at least 1")
    max_turns = _integer(data, "max_turns", 200)
    if max_turns < 1:
        raise TaskError("key 'max_turns' must be at least 1")
    return Task(
        id=task_id,
        title=_require_string(data, "title"),
        harness=harness,
        allowed_paths=_string_list(data, "allowed_paths"),
        forbidden_paths=_string_list(data, "forbidden_paths", []),
        vendored_paths=_string_list(data, "vendored_paths", []),
        gate=gate,
        crates=_string_list(data, "crates", []),
        tests=_string_list(data, "tests", []),
        max_fix_rounds=_integer(data, "max_fix_rounds", 2),
        max_minutes=_number(data, "max_minutes", 180.0),
        max_cost_usd=_number(data, "max_cost_usd", 30.0),
        max_files=max_files,
        max_turns=max_turns,
        model=str(data.get("model", "") or ""),
        body=body,
        path=source,
    )


def load_task(path: str | Path) -> Task:
    """Read and parse a task file from disk."""
    file_path = Path(path)
    try:
        text = file_path.read_text(encoding="utf-8")
    except OSError as exc:
        raise TaskError(f"cannot read task file '{file_path}': {exc}") from exc
    return parse_task_text(text, source=str(file_path))

import tempfile
import time
from pathlib import Path

from filelock import FileLock, Timeout

root = Path(tempfile.mkdtemp(prefix="filelock-demo-"))
target = root / "resource.txt"
lock = FileLock(target)

with lock:
    print("locked", lock.is_locked)
    target.write_text("data")
print("released", lock.is_locked)
print("content", target.read_text())

first = FileLock(root / "exclusive.lock")
second = FileLock(root / "exclusive.lock")
with first:
    try:
        with second.acquire(timeout=0.05):
            print("unexpected")
    except Timeout as exc:
        print("timeout", type(exc).__name__)
with first.acquire(timeout=0.1):
    print("retry", first.is_locked)
print("after_release", first.is_locked)

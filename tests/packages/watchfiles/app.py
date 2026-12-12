import tempfile
import threading
import time
from pathlib import Path

from watchfiles import Change, watch

root = Path(tempfile.mkdtemp(prefix="watchfiles-demo-"))
seen = []
started = threading.Event()


def watcher():
    try:
        for changes in watch(str(root)):
            if not started.is_set():
                continue
            seen.extend((str(path.name), change.name) for change, path in changes)
            return
    except Exception:
        return


thread = threading.Thread(target=watcher, daemon=True)
thread.start()
time.sleep(0.2)
started.set()
(root / "created.txt").write_text("hi", encoding="utf-8")
thread.join(timeout=5)
print("watched", any(name in ("created.txt",) for name, _ in seen))
print("changes", sorted({change for _, change in seen}))
print("kinds", [change.name for change in Change])

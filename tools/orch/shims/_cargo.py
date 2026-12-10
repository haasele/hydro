"""Entry point behind the shims/cargo launcher."""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from orchlib.coord import shim_main  # noqa: E402

if __name__ == "__main__":
    raise SystemExit(
        shim_main(sys.argv[1:], shim_path=Path(__file__).resolve().with_name("cargo"))
    )

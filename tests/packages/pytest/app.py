import contextlib
import io
import re
import tempfile
from pathlib import Path

import pytest

root = Path(tempfile.mkdtemp(prefix="pytest-demo-"))
(root / "test_math.py").write_text(
    "import pytest\n\n"
    "def test_add():\n    assert 1 + 1 == 2\n\n"
    "@pytest.mark.parametrize('n', [0, 1, 2])\n"
    "def test_params(n):\n    assert n >= 0\n\n"
    "@pytest.fixture\n"
    "def value():\n    return 21\n\n"
    "def test_fixture(value):\n    assert value * 2 == 42\n\n"
    "def test_fail():\n    assert 2 + 2 == 5\n",
    encoding="utf-8",
)

buffer = io.StringIO()
with contextlib.redirect_stdout(buffer), contextlib.redirect_stderr(buffer):
    code = pytest.main(
        ["-q", "--no-header", "--tb=no", "-p", "no:cacheprovider", str(root / "test_math.py")]
    )
text = buffer.getvalue().replace(str(root), "<tmp>")
text = re.sub(r"in [0-9.]+s", "in <t>", text)
summary = [line for line in text.splitlines() if re.search(r"(passed|failed|error)", line)]
print("exit", code)
print("summary", summary[-1] if summary else "none")
print("version", pytest.__version__)

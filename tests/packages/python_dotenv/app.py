import os
import tempfile
from pathlib import Path

from dotenv import dotenv_values, load_dotenv

text = (
    "# comment line\n"
    "PLAIN=one\n"
    "QUOTED='two words'\n"
    "DOUBLE=\"three\"\n"
    "export EXPORTED=four\n"
    "NUMBER=42\n"
    "MULTI=\"line1\\nline2\"\n"
)
path = Path(tempfile.mkdtemp(prefix="dotenv-demo-")) / ".env"
path.write_text(text, encoding="utf-8")

values = dotenv_values(path)
print("plain", values["PLAIN"])
print("quoted", values["QUOTED"])
print("double", values["DOUBLE"])
print("exported", values["EXPORTED"])
print("multi", values["MULTI"])

os.environ.pop("NUMBER", None)
load_dotenv(path, override=True)
print("loaded", os.environ["NUMBER"])
print("keys", sorted(values))

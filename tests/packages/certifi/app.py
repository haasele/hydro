import os
from pathlib import Path

import certifi

path = Path(certifi.where())
print("exists", path.is_file())
print("name", path.name)
text = path.read_text(encoding="ascii")
print("certs", text.count("BEGIN CERTIFICATE"))
print("header", text.splitlines()[0])
contents = certifi.contents()
print("contents_match", contents == text)
print("has_fixture", (Path(certifi.__file__).parent / "cacert.pem").is_file())

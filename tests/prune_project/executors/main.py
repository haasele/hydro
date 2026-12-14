"""Entry executor: imports stdlib modules and runs a composable pipeline."""

import shlex
from models.classes.record import Record

record = Record("Hydro", 5)
payload = run formatting.describe(record.label(), record.score)
parts = shlex.split(payload.replace("[", "").replace("]", ""))
print(" ".join(parts), record.detail())

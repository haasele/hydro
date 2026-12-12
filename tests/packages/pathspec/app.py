from pathspec import PathSpec
from pathspec.patterns import GitWildMatchPattern

patterns = ["*.py", "!tests/**", "docs/**/*.md", "/root.txt"]
spec = PathSpec.from_lines(GitWildMatchPattern, patterns)
files = [
    "app.py",
    "pkg/module.py",
    "tests/test_app.py",
    "docs/guide/intro.md",
    "docs/readme.txt",
    "root.txt",
    "sub/root.txt",
]
for path in files:
    print(path, spec.match_file(path))

print("include", spec.check_file("app.py"))
print("patterns", [p.include for p in spec.patterns])

posix = PathSpec.from_lines("gitwildmatch", ["build/", "*.log"])
print("ignore", [p for p in ["build/x.o", "src/x.c", "a.log", "a.txt"] if posix.match_file(p)])

regex_spec = PathSpec.from_lines("gitwildmatch", ["*.pyc", "__pycache__/"])
print("pycache", regex_spec.match_file("__pycache__/mod.cpython-314.pyc"))

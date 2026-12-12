import shlex

print(shlex.split("a 'b c' \"d e\""))
print(shlex.split("a b # comment", comments=True))
print(shlex.split("a\\ b"))
print(shlex.split(""))
print(shlex.quote("a b'c"))
print(shlex.quote("simple"))
print(shlex.quote(""))
print(shlex.join(["a", "b c", "d'e"]))
print(list(shlex.shlex("a 'b c'")))
lex = shlex.shlex("a 'b c' # comment", posix=True)
print(list(lex))
print(shlex.escape("a b") if hasattr(shlex, "escape") else "no escape")
print(shlex.split("a=b", posix=True))
print(shlex.split('a "b c" d', posix=True))
print(shlex.split("a 'b' c", comments=False))
print(shlex.quote("a\nb"))
print(shlex.split("--flag=value"))

lex = shlex.shlex("a;b", posix=True)
lex.whitespace_split = False
print(list(lex))

try:
    shlex.split("'unclosed")
except ValueError as exc:
    print(type(exc).__name__, str(exc))
try:
    list(shlex.shlex("'unclosed"))
except ValueError as exc:
    print(type(exc).__name__)
print(shlex.shlex.__name__, shlex.quote.__name__)
print(shlex.split("/a/b", posix=False))

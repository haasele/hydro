import string

print(string.ascii_lowercase)
print(string.ascii_uppercase)
print(string.ascii_letters)
print(string.digits)
print(string.hexdigits)
print(string.octdigits)
print(string.punctuation)
print(string.whitespace == " \t\n\r\x0b\x0c")
print(string.printable[:10])
print(string.capwords("hello   world"))
print(string.capwords("hello-world", sep="-"))
print(string.Template("$who likes $what").substitute(who="Alice", what="python"))
print(string.Template("$who likes $what").safe_substitute(who="Alice"))
print(string.Template("${name}").substitute(name="x"))
t = string.Template("$a $a")
print(t.substitute(a=1))
print(t.is_valid())
print(string.Template("$").is_valid() if hasattr(string.Template("$"), "is_valid") else "no is_valid")
try:
    string.Template("$missing").substitute({})
except KeyError as exc:
    print(type(exc).__name__, str(exc))
try:
    string.Template("$").substitute({})
except ValueError as exc:
    print(type(exc).__name__, str(exc))
try:
    string.Template("$!").substitute({})
except ValueError as exc:
    print(type(exc).__name__, str(exc))


class F(string.Formatter):
    def convert_field(self, value, conversion):
        if conversion == "u":
            return str(value).upper()
        return super().convert_field(value, conversion)


print(F().format("{0:>4}", "x"))
print(F().format("{name!u}", name="abc"))
print(string.Formatter().format("{x}-{y}", x=1, y=2))
print(string.Formatter().format("{0[1]}", ["a", "b"]))
print(string.Formatter().format("{0.attr}", type("T", (), {"attr": 7})()))
print(list(string.Formatter().parse("a{0}b{name}c")))
print(string.Formatter().get_field("0", (99,), {}))
print(string.Formatter().vformat("{}-{}", (1, 2), {}))
print(string.Formatter().check_unused_args((), (), {}) is None)
print(string.Formatter().format_field(3.14159, ".2f"))
print(string.Template("$x${y}").substitute(x=1, y=2))
print(string.Template("$$x").substitute())

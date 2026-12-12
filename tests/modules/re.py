import re

text = "abc 123 def 456"
print(re.match(r"abc", text).group())
print(re.search(r"\d+", text).group())
print(re.findall(r"\d+", text))
print([m.group() for m in re.finditer(r"[a-z]+", text)])
print(re.split(r"\s+", text))
print(re.split(r"(\s+)", "a b"))
print(re.sub(r"\d+", "#", text))
print(re.sub(r"(\w)(\w+)", r"\2\1", "hello world"))
print(re.subn(r"\d+", "#", text))
print(re.escape("a.b*c"))
print(re.fullmatch(r"a+b", "aaab") is not None)
print(re.fullmatch(r"a+b", "aaabc") is None)

m = re.match(r"(?P<word>\w+)-(?P<num>\d+)", "abc-42")
print(m.group(0), m.group(1), m.group("word"), m.group("num"))
print(m.groups(), m.groupdict(), m.span(), m.start(), m.end())
print(m[0], m[1], m["num"])
print(m.re.pattern)
print(bool(m))

m2 = re.search(r"(a)(b)?", "a")
print(m2.groups(), m2.groups("x"), m2.lastindex)

print(re.findall(r"(a)(b)?", "a ab"))
print(re.sub(r"a", lambda mo: mo.group().upper(), "banana"))
print(re.count(r"(?:)", "abc") if hasattr(re, "count") else "no count")
print(re.findall(r"^\w+", "one\ntwo\nthree", re.MULTILINE))
print(re.findall(r"b", "ABC", re.IGNORECASE))
print(re.findall(r"a.c", "a\nc", re.DOTALL))
print(re.findall(r"\bab\b", "ab abc ab"))
print(re.match(r"(?i)HELLO", "hello").group())
print(re.compile(r"\d+").findall("1 22 333"))
print(re.compile(r"x").flags)
print(re.sub(r"(?P<x>a)", r"\g<x>!", "a"))
print(re.sub(r"a", r"\\", "a"))

for bad in [r"(", r"[", r"a{"]:
    try:
        re.compile(bad)
    except re.error as exc:
        print("error", type(exc).__name__)

try:
    re.match(r"a", "a").group(5)
except IndexError as exc:
    print("IndexError")
try:
    re.match(r"a", "a").group("nope")
except IndexError as exc:
    print("IndexError")
try:
    re.match(r"(a)", "a").group(2)
except IndexError:
    print("IndexError")

print(re.match(r"(?P<n>\d+)", "42").groupdict())
print(re.match(r"(?:ab)+", "abab").group())
print(re.match(r"(a|b)+", "abab").group(1))
print(re.match(r"(?=a)", "a").group())
print(re.match(r"a(?<=a)", "a"))
print(re.split(r",", "a,b,,c"))
print(re.split(r",", "a,b,,c", maxsplit=1))
print(re.findall(r"\w+", "a_1 b-2"))
print(re.sub(r"", "-", "ab"))
print(re.sub(r"^", ">", "ab\ncd", flags=re.MULTILINE))
print(re.match(r"\Aab\Z", "ab") is not None)
print(len(re.findall(r"", "ab")))
print(re.match(r"(a*)*", "aaa").group())
print(re.match(r"[^a]+", "bbbccc").group())

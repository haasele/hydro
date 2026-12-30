import re

# Named backreference: search, match, fullmatch, groups and spans.
named = r"(?P<q>a+)-(?P=q)"

m = re.search(named, "xxaaa-aaayy")
print(m.group(0), m.group(1), m.group("q"))
print(m.groups(), m.groupdict())
print(m.span(), m.start(), m.end(), m.span("q"))
print(re.match(named, "aaa-aaa") is not None, re.match(named, "xaaa-aaa") is None)
print(re.fullmatch(named, "aaa-aaa") is not None, re.fullmatch(named, "aaa-aa") is None)

# Compiled Pattern methods, including pos/endpos bounds.
p = re.compile(named)
m = p.search("xxaaa-aaayy", 2, 9)
print(m.group(0), m.span(), m.start(), m.end())
print(p.search("xxaaa-aaayy", 3, 9) is None)
print(p.match("xaaa-aaa", 1, 8).span())
print(p.fullmatch("aaa-aaa", 0, 7).group(0))
print(p.fullmatch("aaa-aaa", 0, 6) is None)

print(p.findall("aaa-aaa bbb-bbb"))
print([m.span() for m in p.finditer("aaa-aaa bbb-bbb")])
print(p.sub(r"\1!", "xaaa-aaay"))
print(p.sub(lambda m: m.group("q").upper(), "xaaa-aaay"))
print(p.subn(r"\1!", "xaaa-aaay"))
print(p.subn(lambda m: m.group("q").upper(), "aaa-aaa bbb-bbb"))
print(p.split("xaaa-aaay"))

print(re.findall(named, "aaa-aaa bbb-bbb"))
print([(m.group(0), m.span()) for m in re.finditer(named, "aaa-aaa bbb-bbb")])
print(re.sub(named, r"\1!", "xaaa-aaay"))
print(re.subn(named, r"\g<q>", "xaaa-aaay"))
print(re.subn(named, lambda m: m.group("q").upper(), "aaa-aaa bbb-bbb"))
print(re.split(named, "xaaa-aaay"))

# Non-ASCII subjects use Python character offsets, not byte offsets.
u = re.compile(r"(?P<w>\w+)=(?P=w)")
m = u.search("éé=éé")
print(m.group(0), m.group("w"), m.span(), m.span("w"))
m = u.search("éé=éé", 1)
print(m.group(0), m.span())
print(u.search("éé=éé", 1, 3) is None)

# Quote correlation with numeric backreference.
quotes = r"(['\"])(.*?)\1"
qtext = "He said \"hi\" and 'bye'"
print(re.findall(quotes, qtext))
print([(m.group(0), m.group(1), m.group(2), m.span()) for m in re.finditer(quotes, qtext)])
m = re.search(quotes, qtext)
print(m.group(0), m.group(1), m.group(2), m.span())
print(re.match(quotes, '"a"b').group(0))
print(re.fullmatch(quotes, '"a"') is not None, re.fullmatch(quotes, '"a"b') is None)
print(re.sub(quotes, lambda m: m.group(1) + m.group(2).upper() + m.group(1), qtext))
print(re.subn(quotes, r"<\2>", qtext))
print(re.split(quotes, "a\"x\"b'y'c"))
cq = re.compile(quotes)
print(cq.findall(qtext))
print(cq.split("a\"x\"b'y'c"))
wide = re.search(quotes, "é\"héllo\"")
print(wide.group(2), wide.span(), wide.start(), wide.end())

# Tag correlation with numeric backreference.
tags = r"<(\w+)>.*?</\1>"
ttext = "<b>bold</b> and <i>it</i>"
print(re.findall(tags, ttext))
print([(m.group(0), m.group(1), m.span()) for m in re.finditer(tags, ttext)])
m = re.match(tags, "<b>bold</b>")
print(m.group(0), m.group(1))
print(re.fullmatch(tags, "<b>bold</b>") is not None, re.fullmatch(tags, "<b>x</b>x") is None)
print(re.sub(tags, r"<\1/>", ttext))
print(re.subn(tags, lambda m: "[" + m.group(1) + "]", ttext))
print(re.split(tags, "a<b>x</b>c"))
t = re.compile(tags)
print(t.fullmatch("<b>bold</b>").span())
print(re.search(tags, "<b>x</i>") is None)
print(re.search(tags, "<B>x</b>", re.I).group(0), re.search(tags, "<B>x</b>") is None)

# Code spans and wikilinks: lookahead plus backreference, and alternation.
code = r"(`+)(?:(?!\1).)*\1|\[\[([^\[\]]+)\]\]"
ctext = "``code ` here`` and [[Page]]"
m = re.search(code, ctext)
print(m.group(0), m.group(1), m.group(2), m.span())
print(re.findall(code, ctext))
print([(m.group(0), m.group(1), m.group(2), m.span()) for m in re.finditer(code, ctext)])
print(re.search(code, "``a`") is None)
print(re.sub(code, lambda m: m.group(0).upper(), "``x`` [[y]]"))
cp = re.compile(code)
print([m.group(0) for m in cp.finditer("``x`` [[y]]")])

# Fenced code blocks with MULTILINE | DOTALL.
fence = r"^(`{3,})[^\n]*\n(.*?)^\1`*$"
ftext = "```\nline1\nline2\n```\ntail"
b = re.search(fence, ftext, re.M | re.S)
print(repr(b.group(1)), repr(b.group(2)), b.span())
print(re.search(fence, ftext, re.M) is None)
b2 = re.search(fence, "```\ncode\n````\ntail", re.M | re.S)
print(repr(b2.group(1)), repr(b2.group(2)), b2.span())
fb = re.compile(fence, re.M | re.S)
print(repr(fb.search(ftext).group(2)))

# Flags passed as arguments: I, A, M, S, X and combinations.
print(re.search(r"(a)\1", "aA", re.I).group(0))
print(re.search(r"(a)\1", "aA") is None)
print(re.search(r"(.)\1", "Éé", re.I).group(0))
print(re.search(r"(.)\1", "Éé", re.A | re.I) is None)
print(re.search(r"(.)\1", "Xx", re.A | re.I).group(0))
print(re.findall(r"\w+", "aé_1"))
print(re.findall(r"\w+", "aé_1", re.A))
print(re.search(r"(?P<q>a+)-(?P=q)", "AAA-aaa", re.A | re.I).group(0))
print(re.search(r"(?P<q>\w+)-(?P=q)", "é-é") is not None)
print(re.search(r"(?P<q>\w+)-(?P=q)", "é-é", re.A) is None)
ml = re.search(r"^(?P<q>\w+)-(?P=q)$", "one\nabc-abc\nx", re.M)
print(ml.group(0), ml.span(), re.search(r"^(?P<q>\w+)-(?P=q)$", "one\nabc-abc\nx") is None)
print(re.search(r"a.b", "a\nb", re.S) is not None, re.search(r"a.b", "a\nb") is None)
v = re.search(r" (?P<q>a+) - (?P=q) # backref", "xxaaa-aaayy", re.X)
print(v.group(0), v.span(), re.search(r" (?P<q>a+) - (?P=q) # backref", "xxaaa-aaayy") is None)
ci = re.compile(named, re.I)
print(ci.search("AAA-aaa").group(1))
try:
    re.compile(named, re.A | re.U)
except ValueError as exc:
    print("flags", type(exc).__name__)

# Non-participating groups make a backreference fail.
print(re.search(r"(a+)?\1", "b") is None)
print(re.match(r"(a+)?\1", "") is None)
m = re.fullmatch(r"(a+)?\1", "aa")
print(m.group(0), m.group(1), m.groups())
alt = re.search(r"(a|(b))\2", "abb")
print(alt.span(), alt.groups())
print(re.split(r"(a)?(b)?", "ab"))

# Invalid references raise PatternError; only the class name is compared.
for bad in [r"(a)\2", r"(?P=x)a"]:
    try:
        re.compile(bad)
        print("invalid ref not raised")
    except re.error as exc:
        print("invalid ref", type(exc).__name__)
try:
    re.search(r"(a)\2", "aa")
    print("invalid search not raised")
except re.error as exc:
    print("invalid search", type(exc).__name__)

# Empty matches across finditer, findall, split, sub and subn.
print([m.span() for m in re.finditer(r"", "ab")])
print(re.findall(r"", "ab"))
print(re.split(r"", "ab"))
print(re.sub(r"", "-", "ab"))
print(re.subn(r"", "-", "ab"))
print(re.compile(r"(?P<q>a+)-(?P=q)").subn(lambda m: m.group("q").upper(), "xaaa-aaay"))

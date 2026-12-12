import regex

match = regex.match(r"(\w+)\s+\1", "hello hello")
print("backref", match.group(0), match.group(1))
print("replace", regex.sub(r"(?P<x>\d+)", r"[\g<x>]", "a1 b22"))
print("unicode", regex.findall(r"\p{Lu}+", "ABC def GHI"))
print("lookbehind", bool(regex.fullmatch(r"(?<=ab)c", "abc")))
print("fuzzy", regex.match(r"(?:cat){e<=1}", "cot").group(0))
print("split", regex.split(r"\s+", "a b  c"))
print("fullmatch", regex.fullmatch(r"\d{2,3}", "123") is not None)

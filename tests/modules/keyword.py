import keyword

print(keyword.kwlist)
print(keyword.softkwlist)
print(keyword.iskeyword("if"), keyword.iskeyword("match"), keyword.iskeyword("x"))
print(keyword.issoftkeyword("match"), keyword.issoftkeyword("type"), keyword.issoftkeyword("if"))
print(len(keyword.kwlist) > 30)
print(keyword.iskeyword("True"), keyword.iskeyword("False"), keyword.iskeyword("None"))
print(keyword.iskeyword("async"), keyword.iskeyword("await"))
print(keyword.issoftkeyword("case"), keyword.issoftkeyword("_"))

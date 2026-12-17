import re
for n in range(300):
    r = re.findall(r"(a)(b?)", "ab a")
    assert r == [("a", "b"), ("a", "")], r
print("re ok")

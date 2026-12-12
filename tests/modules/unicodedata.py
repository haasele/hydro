import unicodedata as ud

print(ud.unidata_version)
print(ud.name("A"))
print(ud.name("\u00e9"))
print(ud.category("A"), ud.category("a"), ud.category("0"), ud.category(" "))
print(ud.category("\u00e9"), ud.category("\u0301"))
print(ud.combining("a"), ud.combining("\u0301"))
print(ud.bidirectional("A"), ud.bidirectional("0"), ud.bidirectional(" "))
print(ud.east_asian_width("A"), ud.east_asian_width("\u4e00"))
print(ud.decimal("7"), ud.decimal("\u0667"))
print(ud.digit("7"), ud.digit("\u00b2"))
print(ud.numeric("7"), ud.numeric("\u00bd"))
print(ud.lookup("LATIN SMALL LETTER A"))
print(ud.lookup("DIGIT SEVEN"))
print(ud.normalize("NFC", "e\u0301"))
print(ud.normalize("NFD", "\u00e9"))
print(ud.normalize("NFKC", "\ufb01"))
print(ud.normalize("NFKD", "\ufb01"))
print(ud.normalize("NFC", "A\u030a"))
print(ud.is_normalized("NFC", "\u00e9"), ud.is_normalized("NFD", "\u00e9"))
print(ud.mirrored("("), ud.mirrored("A"))
print(ud.decomposition("\u00e9"))
print(ud.decomposition("A"))
print(ud.name("\u4e00"))
print(ud.category("\u4e00"))
print(ud.east_asian_width("\uff21"))
print(ud.combining("\u20d7"))
print(ud.bidirectional("\u05d0"))
print(ud.decimal("0"))
print(ud.numeric("0"))
print(ud.digit("0"))

try:
    ud.name("\x00")
except ValueError as exc:
    print(type(exc).__name__)
try:
    ud.name("A", "default")
    print("default ok")
except ValueError:
    print("default err")
try:
    ud.lookup("NOT A REAL NAME")
except KeyError as exc:
    print(type(exc).__name__)
try:
    ud.decimal("A")
except ValueError as exc:
    print(type(exc).__name__)
try:
    ud.normalize("BAD", "a")
except ValueError as exc:
    print(type(exc).__name__)
try:
    ud.category("ab")
except TypeError as exc:
    print(type(exc).__name__)

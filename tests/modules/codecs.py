import codecs

print(codecs.encode("hé", "utf-8"))
print(codecs.decode(b"h\xc3\xa9", "utf-8"))
print(codecs.lookup("utf-8").name)
print(codecs.lookup("ascii").name)
print(codecs.BOM_UTF8.hex())
print(codecs.BOM_UTF16_LE.hex(), codecs.BOM_UTF16_BE.hex())
print(codecs.getencoder("ascii")("a"))
print(codecs.getdecoder("ascii")(b"a"))
print(codecs.decode(b"YWJj", "base64"))
print(codecs.encode(b"abc", "base64"))
print(codecs.encode(b"abc", "hex"))
print(codecs.decode(b"616263", "hex"))
print(codecs.encode("abc", "rot13"))
print(codecs.decode("nop", "rot13"))
print(codecs.encode("abc", "utf-8"))
print(codecs.decode(b"abc", "utf-8"))
print(codecs.lookup_error("strict").__name__)
print(codecs.lookup_error("ignore").__name__)
print(codecs.unicode_escape_encode("é") if hasattr(codecs, "unicode_escape_encode") else "no esc")
print(codecs.encode("a", "raw_unicode_escape"))
print(codecs.decode(b"a", "raw_unicode_escape"))
print(codecs.encode("a", "unicode_escape"))
print(codecs.decode(b"a", "unicode_escape"))
print(codecs.encode("a", "punycode"))
print(codecs.decode(b"a-", "punycode"))
print(codecs.getincrementaldecoder("utf-8")().decode(b"ab", False))
print(codecs.iterencode("ab", "utf-8").__class__.__name__)
print(b"".join(codecs.iterencode("ab", "utf-8")))
print(list(codecs.iterdecode([b"a", b"b"], "utf-8")))

try:
    codecs.decode(b"\xff", "utf-8")
except UnicodeDecodeError as exc:
    print(type(exc).__name__)
try:
    codecs.lookup("definitely-not-a-codec")
except LookupError as exc:
    print(type(exc).__name__)
try:
    codecs.decode(b"a", "base64")
    print("decoded")
except Exception as exc:
    print(type(exc).__name__)
print(codecs.decode(b"YWJj", "base64").__class__.__name__)

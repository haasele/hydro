from urllib.parse import (
    parse_qs, parse_qsl, quote, quote_plus, unquote, unquote_plus,
    urlencode, urljoin, urlparse, urlsplit, urlunparse, urlunsplit,
)

p = urlparse("https://user:pass@example.com:8080/a/b?x=1&y=2#frag")
print(p)
print(p.scheme, p.netloc, p.path, p.params, p.query, p.fragment)
print(p.username, p.password, p.hostname, p.port)
print(urlunparse(p))
print(urlsplit("https://example.com/a?b=1#c"))
print(urlunsplit(urlsplit("https://example.com/a?b=1#c")))
print(urlparse("//example.com/path"))
print(urlparse("mailto:a@b.com"))
print(urlparse("example.com/path"))
print(urlparse("http://example.com/a%20b"))

print(quote("a b/c?d=e&f"))
print(quote("a b", safe=""))
print(quote("é"))
print(quote_plus("a b+c"))
print(unquote("a%20b"))
print(unquote_plus("a+b"))
print(unquote("%C3%A9"))
print(quote(b"\xff"))
print(unquote("a%2"))
print(quote_plus("a b", safe="/"))

print(urlencode({"b": 2, "a": 1}))
print(urlencode([("a", 1), ("a", 2)]))
print(urlencode({"a": "x y"}))
print(urlencode({"a": [1, 2]}, doseq=True))
print(urlencode({"a": "é"}))

print(parse_qs("a=1&b=2&a=3"))
print(parse_qs("a=1&b=2", keep_blank_values=True))
print(parse_qs("a="))
print(parse_qs("a=", keep_blank_values=True))
print(parse_qs("a=1;b=2", separator=";"))
print(parse_qsl("a=1&b=2"))
print(parse_qsl("a=1&a=2"))
try:
    parse_qs("a=1&a=2", max_num_fields=1)
except ValueError as exc:
    print(type(exc).__name__)
print(parse_qs("x=1#y"))

print(urljoin("https://example.com/a/b", "../c"))
print(urljoin("https://example.com/a/b", "/c"))
print(urljoin("https://example.com/a/b", "//other/c"))
print(urljoin("https://example.com/a/b", "?x=1"))
print(urljoin("https://example.com/a/b", "#f"))
print(urljoin("https://example.com/a/b", "http://other/x"))
print(urljoin("https://example.com", "c"))
print(urljoin("/a/b", "c"))

try:
    urlparse("http://[::1").port
except ValueError as exc:
    print(type(exc).__name__)
try:
    parse_qs("a=1&a=2", max_num_fields=0)
except ValueError as exc:
    print(type(exc).__name__)
try:
    quote("x", encoding="not-an-encoding")
except LookupError as exc:
    print(type(exc).__name__)

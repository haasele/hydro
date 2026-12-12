import mdurl

url = "https://user@example.com:8443/a b?x=1&y=2#frag"
print("encode", mdurl.encode(url))
print("decode", mdurl.decode("https://example.com/a%20b?q=%C3%BC"))

parsed = mdurl.parse("https://user@example.com:8443/a/b?x=1#f")
print("parts", parsed.protocol, parsed.hostname, parsed.port, parsed.pathname)
print("query", parsed.search, parsed.hash)
print("format", mdurl.format(parsed))

relative = mdurl.parse("/just/a/path")
print("relative", relative.pathname, relative.protocol)

from yarl import URL

url = URL("https://user:pass@example.com:8443/a/b?x=1&x=2#frag")
print("host", url.host, url.port, url.scheme)
print("path", url.path, url.parts)
print("query", url.query, url.query_string)
print("with", url.with_query({"y": "3"}).with_fragment(None))
print("parent", url.parent)
print("join", URL("https://example.com/a/").join(URL("b/c")))
print("human", url.human_repr())
print("origin", url.origin())
print("same_host", url.with_path("/other").host == url.host)

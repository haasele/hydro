import httpx


def handler(request: httpx.Request) -> httpx.Response:
    if request.url.path == "/items":
        return httpx.Response(
            200,
            json={"method": request.method, "q": request.url.params.get("q")},
            headers={"X-Server": "mock"},
        )
    return httpx.Response(404, json={"error": "missing"})


transport = httpx.MockTransport(handler)
with httpx.Client(transport=transport, base_url="http://demo") as client:
    response = client.get("/items", params={"q": "hydro"})
    print("status", response.status_code)
    print("json", response.json())
    print("header", response.headers["x-server"])
    missing = client.get("/missing")
    print("missing", missing.status_code, missing.json())
    posted = client.post("/items", json={"a": 1})
    print("posted", posted.json())

url = httpx.URL("http://user@host:8080/a/b?c=1&c=2")
print("url", url.scheme, url.host, url.port, url.path, url.params.get_list("c"))
print("copy", url.copy_with(scheme="https", port=443).scheme)
print("headers", httpx.Headers({"A": "1"}).get("a"))

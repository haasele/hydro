import httpx2 as httpx


def handler(request: httpx.Request) -> httpx.Response:
    if request.url.path == "/items":
        return httpx.Response(
            200,
            json={"method": request.method, "q": request.url.params.get("q")},
            headers={"X-Server": "mock2"},
        )
    return httpx.Response(404, json={"error": "missing"})


transport = httpx.MockTransport(handler)
with httpx.Client(transport=transport, base_url="http://demo") as client:
    response = client.get("/items", params={"q": "hydro"})
    print("status", response.status_code)
    print("json", response.json())
    print("header", response.headers["x-server"])
    print("missing", client.get("/missing").status_code)

url = httpx.URL("http://user@host:8080/a/b?c=1&c=2")
print("url", url.scheme, url.host, url.port, url.path, url.params.get_list("c"))
print("version", httpx.__version__)

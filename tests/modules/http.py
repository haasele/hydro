import http
from http import HTTPStatus
import http.client
import http.cookies

print(HTTPStatus.OK, HTTPStatus.OK.value, HTTPStatus.OK.phrase)
print(HTTPStatus.NOT_FOUND.value, HTTPStatus.NOT_FOUND.phrase)
print(HTTPStatus(404).name, HTTPStatus(404).phrase)
print(HTTPStatus.NOT_FOUND == 404)
print(HTTPStatus.NOT_FOUND.__class__.__name__)
print(int(HTTPStatus.CREATED))
print(HTTPStatus.OK.name)
print(http.client.responses[200], http.client.responses[404])
print(http.client.OK, http.client.NOT_FOUND)
print(http.client.HTTPConnection.__name__, http.client.HTTPSConnection.__name__)
print(http.client.HTTPException.__name__, http.client.BadStatusLine.__name__)
print(http.client.HTTPResponse.__name__)
print(http.client.CONTINUE, http.client.SWITCHING_PROTOCOLS)
print(http.server is not None if hasattr(http, "server") else "no server")

cookie = http.cookies.SimpleCookie()
cookie["a"] = "1"
cookie["b"] = "two"
print(cookie.output())
print(cookie.output(header="X: "))
print(cookie["a"].value, cookie["b"].value)
print(len(cookie))
text = cookie.output(header="")
parsed = http.cookies.SimpleCookie(text)
print(parsed["a"].value, sorted(parsed.keys()))
print(http.cookies.Morsel.__name__)
try:
    cookie["bad key"] = "x"
except http.cookies.CookieError as exc:
    print(type(exc).__name__)
print(http.cookies.CookieError.__name__)
print(HTTPStatus.OK.__class__.__mro__[1].__name__)
print(HTTPStatus.OK.phrase == "OK")

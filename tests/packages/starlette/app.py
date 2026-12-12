from starlette.applications import Starlette
from starlette.responses import JSONResponse, PlainTextResponse
from starlette.routing import Route
from starlette.testclient import TestClient


async def hello(request):
    name = request.path_params["name"]
    return JSONResponse({"hello": name, "query": request.query_params.get("q")})


async def ping(request):
    return PlainTextResponse("pong")


app = Starlette(routes=[Route("/hello/{name}", hello), Route("/ping", ping)])

with TestClient(app) as client:
    response = client.get("/hello/hydro", params={"q": "1"})
    print("status", response.status_code)
    print("json", response.json())
    pinged = client.get("/ping")
    print("ping", pinged.status_code, pinged.text)
    missing = client.get("/missing")
    print("missing", missing.status_code)

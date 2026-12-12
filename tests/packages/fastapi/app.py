from typing import Literal

from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import BaseModel, Field


class Item(BaseModel):
    name: str = Field(min_length=1)
    price: float
    tags: list[str] = []
    kind: Literal["book", "tool"] = "book"


app = FastAPI()


@app.get("/items/{item_id}")
def read_item(item_id: int, q: str | None = None):
    return {"id": item_id, "q": q}


@app.post("/items")
def create_item(item: Item):
    return {"name": item.name, "total": round(item.price * 2, 2), "tags": item.tags}


@app.get("/health")
def health():
    return {"ok": True}


client = TestClient(app)
print(client.get("/items/3", params={"q": "x"}).json())
print(client.post("/items", json={"name": "pen", "price": 1.5, "tags": ["a"]}).json())
print(client.get("/health").json())
invalid = client.post("/items", json={"name": "", "price": 1})
print("invalid", invalid.status_code)
print("missing", client.get("/items/not-an-int").status_code)
print("openapi", sorted(client.get("/openapi.json").json()["paths"]))

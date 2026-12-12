import json

import httpx
from openai import OpenAI


def handler(request: httpx.Request) -> httpx.Response:
    body = json.loads(request.content) if request.content else {}
    if request.url.path.endswith("/chat/completions"):
        return httpx.Response(
            200,
            json={
                "id": "chatcmpl-1",
                "object": "chat.completion",
                "created": 0,
                "model": body.get("model", "gpt-test"),
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": "hello from mock"},
                        "finish_reason": "stop",
                    }
                ],
                "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5},
            },
        )
    return httpx.Response(
        200,
        json={"object": "list", "data": [{"id": "gpt-test", "object": "model", "created": 0, "owned_by": "hydro"}]},
    )


client = OpenAI(
    api_key="test",
    base_url="http://mock",
    http_client=httpx.Client(transport=httpx.MockTransport(handler)),
)
completion = client.chat.completions.create(
    model="gpt-test", messages=[{"role": "user", "content": "hi"}]
)
print("content", completion.choices[0].message.content)
print("usage", completion.usage.total_tokens)
models = client.models.list()
print("models", [model.id for model in models.data])
print("version", client.__class__.__name__)

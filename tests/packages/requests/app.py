import json
import threading
import warnings
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import requests

warnings.simplefilter("ignore")


class Handler(BaseHTTPRequestHandler):
    def _reply(self, payload):
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self._reply({"method": "GET", "path": self.path})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        data = json.loads(self.rfile.read(length) or b"{}")
        self._reply({"method": "POST", "echo": data})

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
base = f"http://127.0.0.1:{server.server_port}"

with requests.Session() as session:
    session.headers["X-Demo"] = "hydro"
    got = session.get(base + "/items", params={"q": "a b"}, timeout=5)
    print("get", got.status_code, got.json())
    posted = session.post(base + "/items", json={"n": 3}, timeout=5)
    print("post", posted.status_code, posted.json())
    print("encoding", got.encoding, got.headers["Content-Type"])

prepared = requests.Request("GET", base + "/prepared", params={"z": "1"}).prepare()
print("prepared", prepared.method, prepared.url.replace(base, "<base>"))
print("exceptions", issubclass(requests.Timeout, requests.RequestException))

server.shutdown()
thread.join()

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import urllib3


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"path": self.path, "agent": self.headers.get("User-Agent")}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
url = f"http://127.0.0.1:{server.server_port}/hello?x=1"

pool = urllib3.PoolManager(retries=urllib3.util.Retry(total=2))
response = pool.request("GET", url)
print("status", response.status)
payload = json.loads(response.data)
print("path", payload["path"])
print("json", payload["agent"])
print("parsed", urllib3.util.parse_url(url).path, urllib3.util.parse_url(url).query)

urlencode = urllib3.request  # re-exported helper exists
print("helpers", callable(urlencode), urllib3.__version__)

server.shutdown()
thread.join()

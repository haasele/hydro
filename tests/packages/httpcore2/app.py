import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httpcore2 as httpcore


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = f"hello {self.path}".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
url = f"http://127.0.0.1:{server.server_port}/demo"

with httpcore.ConnectionPool() as pool:
    response = pool.request("GET", url)
    print("status", response.status)
    print("body", response.read().decode())
    print("header", dict(response.headers).get(b"content-type"))

print("module", httpcore.__name__)
server.shutdown()
thread.join()

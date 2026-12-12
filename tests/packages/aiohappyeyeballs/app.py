import socket
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from aiohappyeyeballs import start_connection
from aiohappyeyeballs import addr_to_addr_infos, pop_addr_infos_interleave


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"eyeballs"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
port = server.server_port

addr_infos = socket.getaddrinfo("127.0.0.1", port, type=socket.SOCK_STREAM)
print("infos", len(addr_infos) > 0, addr_infos[0][0])
interleaved = list(addr_infos)
pop_addr_infos_interleave(interleaved, interleave=1)
print("interleave", len(interleaved))

converted = addr_to_addr_infos(addr_infos[0])
print("converted", converted[0][0])

sock = start_connection(addr_infos)
sock.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
data = sock.recv(1024)
sock.close()
print("status", b"200" in data, b"eyeballs" in data)

server.shutdown()
thread.join()

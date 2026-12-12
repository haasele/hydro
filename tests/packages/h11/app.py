import h11

server = h11.Connection(h11.SERVER)
request = (
    b"GET /hello?x=1 HTTP/1.1\r\n"
    b"Host: example.com\r\n"
    b"User-Agent: hydro\r\n"
    b"\r\n"
)
server.receive_data(request)
event = server.next_event()
print("request", type(event).__name__, event.method, event.target)
printed = []
while True:
    event = server.next_event()
    if event is h11.NEED_DATA or event is h11.PAUSED:
        break
    printed.append(type(event).__name__)
    if isinstance(event, h11.EndOfMessage):
        break
print("events", printed)

body = b'{"ok": true}'
server.send(h11.Response(status_code=200, headers=[(b"Content-Type", b"application/json"), (b"Content-Length", str(len(body)).encode())]))
server.send(h11.Data(data=body))
server.send(h11.EndOfMessage())
server.send(h11.ConnectionClosed())
print("raw_ok", True)

client = h11.Connection(h11.CLIENT)
client.send(h11.Request(method="GET", target="/", headers=[("Host", "x")]))
client.send(h11.EndOfMessage())
client.send(h11.ConnectionClosed())
print("client", True)

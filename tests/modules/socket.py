import socket

print(socket.inet_aton("127.0.0.1").hex())
print(socket.inet_ntoa(b"\x7f\x00\x00\x01"))
print(socket.htons(1), socket.ntohs(socket.htons(258)))
print(socket.htonl(1), socket.ntohl(socket.htonl(1)))
print(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP)
print(int(socket.AF_INET), int(socket.SOCK_STREAM))
print(socket.AF_INET == 2, socket.SOCK_STREAM == 1)
print(socket.SOL_SOCKET, socket.SO_REUSEADDR)
print(socket.has_ipv6 in (True, False))

a, b = socket.socketpair()
a.sendall(b"ping")
print(b.recv(4))
b.sendall(b"pong")
print(a.recv(4))
print(a.family == socket.AF_UNIX)
a.close()
b.close()
print(a.fileno())

s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
print(s.family, s.type)
s.close()

s = socket.socket()
print(s.gettimeout())
s.settimeout(1.5)
print(s.gettimeout())
s.settimeout(None)
print(s.gettimeout())
s.close()

print(socket.getdefaulttimeout())
socket.setdefaulttimeout(2.0)
print(socket.getdefaulttimeout())
socket.setdefaulttimeout(None)
print(socket.getdefaulttimeout())

try:
    socket.inet_aton("not-an-ip")
except OSError as exc:
    print(type(exc).__name__)
try:
    socket.inet_ntoa(b"abc")
except OSError as exc:
    print(type(exc).__name__)
try:
    socket.socket(socket.AF_INET, socket.SOCK_STREAM).connect(("256.0.0.1", 1))
except (OSError, OverflowError, TypeError) as exc:
    print(type(exc).__name__)

pair = socket.socketpair()
pair[0].setblocking(False)
pair[1].setblocking(False)
try:
    print(pair[1].recv(1))
except BlockingIOError as exc:
    print(type(exc).__name__)
pair[0].close()
pair[1].close()

print(socket.timeout.__name__)
print(socket.gaierror.__name__, socket.herror.__name__)
print(socket.AF_INET6, socket.SOCK_DGRAM)
print(socket.SHUT_RD, socket.SHUT_WR, socket.SHUT_RDWR)

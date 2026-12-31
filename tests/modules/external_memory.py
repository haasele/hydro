"""Memory outside the heap also makes the collector run."""


def rss():
    return int(open("/proc/self/statm").read().split()[1]) // 256


hi = 0
for i in range(100):
    b = bytearray(4_000_000)
    b[0] = 1
    for k in range(0, 4_000_000, 4096):
        b[k] = 1
    if i % 5 == 0:
        hi = max(hi, rss())
print("bytearray bounded", hi < 300)
hi = 0
for i in range(100):
    b = [None] * 500_000
    if i % 5 == 0:
        hi = max(hi, rss())
print("list bounded", hi < 300)
hi = 0
for i in range(100):
    b = b"x" * 4_000_000
    if i % 5 == 0:
        hi = max(hi, rss())
print("bytes bounded", hi < 300)

hi = 0
import zlib

for i in range(1500):
    zlib.compressobj()
    if i % 25 == 0:
        hi = max(hi, rss())
print("compressobj bounded", hi < 300)

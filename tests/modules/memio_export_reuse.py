# A BytesIO whose getbuffer() view is never released must not poison a later
# BytesIO that reuses the address (multiprocessing.connection pattern).
import gc, io

def one(i):
    b = io.BytesIO()
    b.write(b"x" * (i % 7 + 1))
    return b.getbuffer()      # view kept alive only briefly, never released

kept = []
for i in range(2000):
    v = one(i)
    kept.append(len(v))
    if i % 50 == 0:
        gc.collect()
    c = io.BytesIO()
    c.write(b"abc")           # must not raise BufferError
    c.write(b"def")
    assert c.getvalue() == b"abcdef"
print("ok", sum(kept))

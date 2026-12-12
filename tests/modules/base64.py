import base64
import binascii

data = b"hello world"
print(base64.b64encode(data))
print(base64.b64decode(base64.b64encode(data)))
print(base64.b64encode(b"\x00\xff"))
print(base64.urlsafe_b64encode(b"\xfb\xff"))
print(base64.urlsafe_b64decode(base64.urlsafe_b64encode(b"\xfb\xff")))
print(base64.b32encode(b"abc"))
print(base64.b32decode(base64.b32encode(b"abc")))
print(base64.b16encode(b"abc"))
print(base64.b16decode(base64.b16encode(b"abc")))
print(base64.b85encode(b"abc"))
print(base64.b85decode(base64.b85encode(b"abc")))
print(base64.a85encode(b"abc"))
print(base64.a85decode(base64.a85encode(b"abc")))
print(base64.encodebytes(b"abc\nxyz"))
print(base64.decodebytes(base64.encodebytes(b"abc\nxyz")))
print(base64.standard_b64encode(data))
print(base64.standard_b64decode(base64.standard_b64encode(data)))
print(base64.b64decode("aGVsbG8="))
print(base64.b64decode(b"aGVs\nbG8="))
try:
    base64.b64decode("aGVsbG8", validate=True)
except binascii.Error as exc:
    print(type(exc).__name__, str(exc))
try:
    base64.b64decode("!!!")
except binascii.Error as exc:
    print(type(exc).__name__)
try:
    base64.b32decode("!!!!")
except binascii.Error as exc:
    print(type(exc).__name__)
try:
    base64.b16decode("zz")
except binascii.Error as exc:
    print(type(exc).__name__)

for value in [b"", b"a", b"ab", b"abc", bytes(range(20))]:
    encoded = base64.b64encode(value)
    assert base64.b64decode(encoded) == value
    assert base64.b32decode(base64.b32encode(value)) == value
    assert base64.b16decode(base64.b16encode(value)) == value
    assert base64.b85decode(base64.b85encode(value)) == value
print("roundtrip ok")

import io

buf = io.BytesIO()
base64.encode(io.BytesIO(b"chunk"), buf)
print(buf.getvalue())
out = io.BytesIO()
base64.decode(io.BytesIO(base64.encodebytes(b"abc")), out)
print(out.getvalue())

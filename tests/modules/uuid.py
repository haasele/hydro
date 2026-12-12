import uuid

u5 = uuid.uuid5(uuid.NAMESPACE_DNS, "python.org")
u3 = uuid.uuid3(uuid.NAMESPACE_DNS, "python.org")
print(u5)
print(u3)
print(u5 == uuid.UUID("886313e1-3b8a-5372-9b90-0c9aee199e5d"))
print(u5.hex)
print(u5.urn)
print(u5.bytes.hex())
print(u5.int)
print(u5.fields)
print(u5.version, u5.variant)
print(uuid.NAMESPACE_DNS)
print(uuid.NAMESPACE_URL)
print(uuid.NAMESPACE_OID)
print(uuid.NAMESPACE_X500)
print(uuid.uuid4().version)
print(uuid.uuid1().version)
print(uuid.UUID(int=0))
print(uuid.UUID(bytes=bytes(range(16))))
print(uuid.UUID(hex="0123456789abcdef0123456789abcdef"))
print(uuid.UUID(fields=(1, 2, 3, 4, 5, 6)))
print(str(u5), repr(u5))
print(uuid.UUID("urn:uuid:" + str(u5)) == u5)
print(uuid.UUID(str(u5).upper()) == u5)
print(uuid.UUID(str(u5)).time if False else "skip time")
print(uuid.UUID(int=0).is_safe if hasattr(uuid.UUID(int=0), "is_safe") else "no is_safe")
print(uuid.MAX, uuid.MAX.hex if hasattr(uuid, "MAX") else "no max")

try:
    uuid.UUID("not-a-uuid")
except ValueError as exc:
    print(type(exc).__name__)
try:
    uuid.UUID(bytes=b"short")
except ValueError as exc:
    print(type(exc).__name__)
try:
    uuid.UUID(int=-1)
except ValueError as exc:
    print(type(exc).__name__)
try:
    uuid.UUID(hex="zz")
except ValueError as exc:
    print(type(exc).__name__)
print(uuid.uuid5(uuid.NAMESPACE_URL, "https://example.com"))
print(uuid.uuid3(uuid.NAMESPACE_DNS, "example.com"))
print(uuid.uuid5(uuid.NAMESPACE_OID, "1.3.6.1"))
print(uuid.UUID(str(u3)).version)
print(u5 != u3)
print(sorted([u3, u5])[0] == u3)
print(u5.__class__.__name__)
print(uuid.UUID(int=u5.int) == u5)

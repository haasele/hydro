import hashlib

for name in ["md5", "sha1", "sha224", "sha256", "sha384", "sha512", "blake2b", "blake2s"]:
    h = hashlib.new(name)
    h.update(b"abc")
    print(name, h.hexdigest(), len(h.digest()), h.digest_size, h.block_size)

print(set(hashlib.algorithms_guaranteed) <= set(hashlib.algorithms_available))
print(all(name in hashlib.algorithms_available for name in ["md5", "sha1", "sha256", "blake2b"]))

h = hashlib.sha256()
h.update(b"a")
h.update(b"bc")
print(h.hexdigest())
print(h.digest().hex())
print(h.copy().hexdigest())
print(hashlib.sha256(b"abc").hexdigest() == hashlib.sha256(b"abc").hexdigest())
print(hashlib.sha256(b"").hexdigest())
print(hashlib.sha256(b"abc").name)
print(hashlib.sha256(b"abc").digest_size)
print(hashlib.sha256(b"abc").block_size)

print(hashlib.pbkdf2_hmac("sha256", b"password", b"salt", 1, 16).hex())
print(hashlib.pbkdf2_hmac("sha1", b"pw", b"na", 2, 8).hex())

print(hashlib.file_digest(__import__("io").BytesIO(b"abc"), "sha256").hexdigest())

try:
    hashlib.new("definitely-not-a-hash")
except ValueError as exc:
    print(type(exc).__name__, str(exc))
try:
    hashlib.sha256(b"abc").update("text")
except TypeError as exc:
    print(type(exc).__name__)
try:
    hashlib.pbkdf2_hmac("nope", b"p", b"s", 1)
except ValueError as exc:
    print(type(exc).__name__)

print(hashlib.md5(usedforsecurity=False).hexdigest())
print(hashlib.sha256(b"abc").hexdigest().upper()[:8])
print(hashlib.shake_128(b"abc").hexdigest(8))
print(hashlib.shake_256(b"abc").hexdigest(4))
print(hashlib.blake2b(b"abc", digest_size=16).hexdigest())
print(hashlib.blake2b(b"abc", key=b"key").hexdigest())

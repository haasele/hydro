from cryptography.fernet import Fernet
from cryptography.hazmat.primitives import hashes, hmac
from cryptography.hazmat.primitives.ciphers.aead import AESGCM, ChaCha20Poly1305
from cryptography.hazmat.primitives.kdf.pbkdf2 import PBKDF2HMAC

key = b"k" * 32
nonce = b"n" * 12
gcm = AESGCM(key)
ciphertext = gcm.encrypt(nonce, b"secret message", b"associated")
print("aes", gcm.decrypt(nonce, ciphertext, b"associated"))
chacha = ChaCha20Poly1305(key)
print("chacha", chacha.decrypt(nonce, chacha.encrypt(nonce, b"data", None), None))

digest = hashes.Hash(hashes.SHA256())
digest.update(b"abc")
print("sha256", digest.finalize().hex())
mac = hmac.HMAC(key, hashes.SHA256())
mac.update(b"payload")
print("hmac", mac.finalize().hex())

fernet = Fernet(Fernet.generate_key())
print("fernet", fernet.decrypt(fernet.encrypt(b"token data")))

kdf = PBKDF2HMAC(algorithm=hashes.SHA256(), length=16, salt=b"salt", iterations=10)
print("pbkdf2", kdf.derive(b"password").hex())

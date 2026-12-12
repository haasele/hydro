import jwt

secret = "hydro-secret"
token = jwt.encode({"sub": "42", "role": "admin", "scopes": ["read", "write"]}, secret, algorithm="HS256")
parts = token.split(".")
print("segments", len(parts))
print("header", jwt.get_unverified_header(token))
print("decoded", jwt.decode(token, secret, algorithms=["HS256"]))
print("aud_ok", jwt.decode(token, secret, algorithms=["HS256"], options={"verify_exp": False})["sub"])

try:
    jwt.decode(token, "wrong", algorithms=["HS256"])
except jwt.InvalidSignatureError as exc:
    print("bad_signature", type(exc).__name__)

try:
    jwt.decode(token, secret, algorithms=["HS512"])
except jwt.InvalidAlgorithmError as exc:
    print("bad_algorithm", type(exc).__name__)

complete = jwt.api_jws.PyJWS().decode_complete(token, "hydro-secret", algorithms=["HS256"])
print("signed", complete["signature"] == parts[2])

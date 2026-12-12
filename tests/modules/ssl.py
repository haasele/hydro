import ssl

print(ssl.CERT_NONE, ssl.CERT_OPTIONAL, ssl.CERT_REQUIRED)
print(ssl.PROTOCOL_TLS_CLIENT, ssl.PROTOCOL_TLS_SERVER)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
print(ctx.verify_mode, ctx.check_hostname)
print(ctx.minimum_version, ctx.maximum_version)
print(ssl.TLSVersion.TLSv1_2.value, ssl.TLSVersion.TLSv1_3.value)
print(ssl.TLSVersion.MINIMUM_SUPPORTED.value, ssl.TLSVersion.MAXIMUM_SUPPORTED.value)
print(issubclass(ssl.SSLError, OSError))
print(issubclass(ssl.SSLCertVerificationError, ssl.SSLError))
print(ssl.SSLObject.__name__)
print(ssl.OPENSSL_VERSION_NUMBER > 0)
print(ssl.HAS_TLSv1_2 if hasattr(ssl, "HAS_TLSv1_2") else "no HAS_TLSv1_2")
print(ssl.HAS_TLSv1_3 if hasattr(ssl, "HAS_TLSv1_3") else "no HAS_TLSv1_3")
print(ssl.OP_NO_SSLv2 if hasattr(ssl, "OP_NO_SSLv2") else "no OP_NO_SSLv2")
print(ssl.OP_NO_TLSv1 if hasattr(ssl, "OP_NO_TLSv1") else "no OP_NO_TLSv1")
print(sorted(ssl.get_default_verify_paths()._fields) if hasattr(ssl.get_default_verify_paths(), "_fields") else "no fields")
print(ssl.create_default_context is not None)
print(ssl.SSLContext.load_cert_chain is not None)
print(ssl.SSLContext.wrap_socket is not None)
print(ssl.SSLError.__name__, ssl.SSLZeroReturnError.__name__)
print(ssl.SSLWantReadError.__name__, ssl.SSLWantWriteError.__name__)
print(ssl.ALERT_DESCRIPTION_HANDSHAKE_FAILURE if hasattr(ssl, "ALERT_DESCRIPTION_HANDSHAKE_FAILURE") else "no alert")
print(ctx.options >= 0)
ctx.check_hostname = False
ctx.verify_mode = ssl.CERT_NONE
print(ctx.verify_mode, ctx.check_hostname)
try:
    ctx.verify_mode = ssl.CERT_OPTIONAL
    print("set verify ok")
except Exception as exc:
    print(type(exc).__name__)
try:
    ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).set_ciphers("not-a-cipher")
except ssl.SSLError as exc:
    print(type(exc).__name__)
print(len(ssl.RAND_bytes(4)) if hasattr(ssl, "RAND_bytes") else "no rand")

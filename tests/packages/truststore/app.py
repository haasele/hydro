import ssl

import truststore

context = truststore.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
print("type", type(context).__name__)
print("check_hostname", context.check_hostname)
print("verify_mode", context.verify_mode == ssl.CERT_REQUIRED)
context.set_ciphers("DEFAULT")
print("ciphers", callable(context.get_ciphers))
print("is_sslcontext", isinstance(context, ssl.SSLContext))

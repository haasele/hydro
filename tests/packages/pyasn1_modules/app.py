from pyasn1.codec.der.encoder import encode
from pyasn1_modules import rfc5280, rfc5652

name = rfc5280.Name()
print("name", name.__class__.__name__)
print("version", rfc5280.Version().__class__.__name__)
print("common_name", rfc5280.id_at_commonName)

algorithm = rfc5280.AlgorithmIdentifier()
algorithm["algorithm"] = rfc5280.id_sha256
encoded = encode(algorithm)
print("algorithm_der", encoded.hex())
print("extension", rfc5280.Extension().getName())
print("signed_data", rfc5652.SignedData().getName())

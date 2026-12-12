from pyasn1.codec.der.decoder import decode
from pyasn1.codec.der.encoder import encode
from pyasn1.type import namedtype, univ

message = univ.Sequence(
    componentType=namedtype.NamedTypes(
        namedtype.NamedType("id", univ.Integer()),
        namedtype.NamedType("name", univ.OctetString()),
        namedtype.NamedType("active", univ.Boolean()),
    )
)
message["id"] = 42
message["name"] = b"hydro"
message["active"] = True

payload = encode(message)
print("der", payload.hex())
decoded, rest = decode(payload, asn1Spec=message)
print("decoded", int(decoded["id"]), decoded["name"].prettyPrint(), bool(decoded["active"]))
print("rest", len(rest))

choice = univ.Choice(componentType=namedtype.NamedTypes(
    namedtype.NamedType("number", univ.Integer()),
    namedtype.NamedType("text", univ.OctetString()),
))
choice["text"] = b"x"
print("choice", choice.getName(), encode(choice).hex())

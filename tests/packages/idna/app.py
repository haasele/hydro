import idna
import idna.uts46data

sample = "münchen.example"
encoded = idna.encode(sample)
print("encode", encoded)
print("decode", idna.decode(encoded))
print("alabel", idna.alabel("münchen"))
print("ulabel", idna.ulabel("xn--mnchen-3ya"))

try:
    idna.encode("a" * 64 + ".com")
except idna.IDNAError as exc:
    print("toolong", type(exc).__name__, bool(str(exc)))

print("uts46", idna.uts46_remap("Bücher.DE", std3_rules=False, transitional=True))
print("uts46_off", idna.uts46_remap("Bücher.DE", std3_rules=False, transitional=False))
print("check_label", idna.check_label("example-1"))
print("label_length", idna.valid_label_length("example-1"))
print("idnadata", idna.idnadata.__name__)
print("idna_max", idna.IDNA_MAX_LENGTH if hasattr(idna, "IDNA_MAX_LENGTH") else "-")

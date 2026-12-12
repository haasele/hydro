from charset_normalizer import detect, from_bytes

text = "héllo wörld – ünïcode"
data = text.encode("utf-8")
result = from_bytes(data)
best = result.best()
print("encoding", best.encoding)
print("text", str(best))
print("language", best.language)
print("chaos", best.chaos < 1.0)

guess = detect(data)
print("detected", guess["encoding"])
print("confidence", guess["confidence"] > 0.5)

latin = "café".encode("latin-1")
print("latin", from_bytes(latin).best().encoding)
print("empty", from_bytes(b"").best() is None)

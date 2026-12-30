data = b"hi\xff"


class Holder:
    pass


holder = Holder()
holder.data = data
holder.text = "\udc80ä"
print(ascii(data.decode(errors="replace")), ascii(holder.data.decode(errors="ignore")))
print(ascii(bytearray(data).decode(errors="replace")), holder.text.encode(errors="replace"))
for call in [lambda: holder.data.decode(None), lambda: holder.data.decode(encoding=None, errors="replace")]:
    try:
        call()
    except TypeError:
        print("TypeError")


import io

from tqdm import tqdm

buffer = io.StringIO()
for _ in tqdm(range(5), file=buffer, disable=False, ncols=40, ascii=True):
    pass
text = buffer.getvalue()
print("completed", "5/5" in text or "100%" in text)
print("has_bar", any(char in text for char in "|#"))

messages = io.StringIO()
tqdm.write("progress message", file=messages)
print("message", messages.getvalue().strip())

manual = tqdm(total=2, file=io.StringIO(), disable=False, ascii=True)
manual.update(1)
manual.close()
print("manual", manual.n, manual.total)

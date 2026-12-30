import locale
import subprocess

print(locale.getencoding())
result = subprocess.run(["printf", "\\303\\244"], capture_output=True, text=True)
print(ascii(result.stdout))

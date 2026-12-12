import subprocess

result = subprocess.run(["/bin/echo", "hello"], capture_output=True, text=True)
print(result.returncode, repr(result.stdout), repr(result.stderr))
print(result.args)
result = subprocess.run(["/bin/sh", "-c", "printf out; printf err >&2"], capture_output=True, text=True)
print(result.returncode, repr(result.stdout), repr(result.stderr))
result = subprocess.run(["/bin/sh", "-c", "exit 3"])
print(result.returncode)
result = subprocess.run(["/bin/sh", "-c", "printf abc"], capture_output=True)
print(result.returncode, result.stdout)
print(subprocess.check_output(["/bin/echo", "data"], text=True))
print(subprocess.call(["/bin/true"]))
print(subprocess.call(["/bin/false"]))

try:
    subprocess.run(["/bin/sh", "-c", "exit 2"], check=True)
except subprocess.CalledProcessError as exc:
    print(type(exc).__name__, exc.returncode)
try:
    subprocess.check_output(["/bin/false"])
except subprocess.CalledProcessError as exc:
    print(type(exc).__name__, exc.returncode)
try:
    subprocess.run(["/definitely/not/a/binary"])
except FileNotFoundError as exc:
    print(type(exc).__name__)

proc = subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
out, err = proc.communicate("abc")
print(proc.returncode, repr(out), repr(err))

proc = subprocess.Popen(["/bin/sh", "-c", "printf hi"], stdout=subprocess.PIPE)
print(proc.wait(), proc.stdout.read())
proc.stdout.close()

print(subprocess.PIPE, subprocess.DEVNULL, subprocess.STDOUT)
print(subprocess.CompletedProcess(["x"], 0).returncode)
print(subprocess.CompletedProcess(["x"], 0, stdout="o").stdout)
print(subprocess.SubprocessError.__name__, subprocess.TimeoutExpired.__name__)
print(subprocess.Popen.__name__)
try:
    subprocess.run(["/bin/sleep", "5"], timeout=0.01)
except subprocess.TimeoutExpired as exc:
    print(type(exc).__name__)

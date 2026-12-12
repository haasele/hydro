import argparse
import contextlib
import io

parser = argparse.ArgumentParser(prog="prog", add_help=False)
parser.add_argument("name")
parser.add_argument("-n", "--number", type=int, default=1)
parser.add_argument("--flag", action="store_true")
parser.add_argument("--choice", choices=["a", "b"], default="a")
parser.add_argument("--many", nargs="*", default=[])
parser.add_argument("--append", action="append", default=[])
ns = parser.parse_args(["bob", "-n", "3", "--flag", "--choice", "b", "--many", "x", "y", "--append", "z"])
print(ns.name, ns.number, ns.flag, ns.choice, ns.many, ns.append)
print(ns)

known, unknown = parser.parse_known_args(["x", "--unknown", "v"])
print(known.name, unknown)

print(parser.format_usage())
print(parser.format_help())

sub = argparse.ArgumentParser(prog="sub", add_help=False)
sub.add_argument("--x", type=int, required=True)
print(sub.parse_args(["--x", "5"]).x)

err = io.StringIO()
with contextlib.redirect_stderr(err):
    try:
        parser.parse_args([])
    except SystemExit as exc:
        code = exc.code
print(code, repr(err.getvalue()))

err = io.StringIO()
with contextlib.redirect_stderr(err):
    try:
        parser.parse_args(["x", "--choice", "z"])
    except SystemExit as exc:
        code = exc.code
print(code, "invalid choice" in err.getvalue())

err = io.StringIO()
with contextlib.redirect_stderr(err):
    try:
        parser.parse_args(["x", "-n", "notint"])
    except SystemExit as exc:
        code = exc.code
print(code, "invalid int value" in err.getvalue())

simple = argparse.ArgumentParser(prog="p", add_help=False)
simple.add_argument("--value", dest="value", default="d")
print(simple.parse_args([]).value)
print(simple.parse_args(["--value=set"]).value)
print(simple.parse_args(["--value", "two"]).value)

counter = argparse.ArgumentParser(prog="c", add_help=False)
counter.add_argument("-v", action="count", default=0)
print(counter.parse_args(["-v", "-v"]).v)
print(counter.parse_args([]).v)

store = argparse.ArgumentParser(prog="s", add_help=False)
store.add_argument("--x", action="store_const", const=42)
store.add_argument("--yes", action="store_true")
store.add_argument("--no", action="store_false")
print(store.parse_args(["--x", "--yes"]).x, store.parse_args([]).yes, store.parse_args(["--no"]).yes)

nargs = argparse.ArgumentParser(prog="n", add_help=False)
nargs.add_argument("items", nargs="+")
nargs.add_argument("--opt", nargs="?")
print(nargs.parse_args(["a", "b", "--opt", "c"]))
print(nargs.parse_args(["a"]).items)

print(argparse.ArgumentParser.__name__, argparse.Namespace.__name__)
print(argparse.ArgumentTypeError.__name__, argparse.ArgumentError.__name__)
print(argparse.SUPPRESS)
namespace = argparse.Namespace(a=1, b=2)
print(namespace, vars(namespace), namespace.a)
print(argparse.ONE_OR_MORE, argparse.ZERO_OR_MORE)
try:
    parser.parse_args  # noqa
    print("parser ok")
except Exception:
    print("parser missing")
